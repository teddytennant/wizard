//! The terminal UI's half of the one slash-command dispatcher.
//!
//! [`CommandContext`] borrows the main loop's stack for the duration of one
//! command and implements [`CommandSurface`]: the verbs a command needs, and
//! nothing about what a command *means*. That lives in
//! [`crate::commands::surface`], which every surface runs the same command
//! through, so the terminal and the window cannot answer `/goal` differently
//! again.

use futures_util::StreamExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use async_trait::async_trait;
use tokio::sync::{Mutex, mpsc};

use crate::agent::session::Session;
use crate::agent::skills::Skill;
use crate::agent::{Agent, RewindCandidate, RewindWhat};
use crate::claude::import::{self, ImportSelection};
use crate::commands::surface::{
    Chooser, CommandSurface, Panel, PlanState, SessionSnapshot, Surface, dispatch,
};
use crate::commands::{PluginsAction, ProviderAction, ServerAction, SlashCommand};
use crate::config::providers::{self, Check};
use crate::config::{Config, ProviderConfig, ProviderKind, ReasoningEffort, UltraConfig};
use crate::ext::evolve::{EvolveRequest, EvolveTier, Evolver};
use crate::ext::mcp::{McpConfig, McpManager};
use crate::llm::provider::LlmProvider;
use crate::llm::server;
use crate::tools::tasks::Task;
use crate::tui::event::{Event, EventLoop};
use crate::tui::skin;
use crate::tui::skin::handoff::Setting;
use crate::tui::theme;

use super::session::{
    SessionTarget, build_agent, load_skill_roots, restore_ultra, switch_model_task,
};
use crate::agent::{subagent, ultra};

use super::{App, Picker, PickerItem, PickerKind, SetupSection};

/// Run `git <args>` in `root` and return stdout.
async fn git_output(root: &Path, args: &[&str]) -> Result<String> {
    let output = tokio::process::Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .await
        .context("running git")?;
    if !output.status.success() {
        anyhow::bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Compose the `/diff` sidebar contents: unstaged, then staged, then
/// untracked changes. Untracked (new) files are invisible to plain `git
/// diff`, so without the third section a tree whose only changes are new
/// files reads as "clean", the diff sidebar looks broken.
///
/// `wizard acp` answers `/diff` with the same text, since its client has no
/// sidebar to open.
pub(crate) async fn git_diff_text(root: &Path) -> Result<String> {
    // Three independent reads of the same tree, so they run as one round of
    // three processes rather than three rounds of one. `/diff` is a keypress
    // with a person waiting on the pane it opens.
    let (unstaged, staged, untracked) = tokio::try_join!(
        git_output(root, &["diff"]),
        git_output(root, &["diff", "--staged"]),
        git_output(root, &["ls-files", "--others", "--exclude-standard"]),
    )?;
    let mut text = String::new();
    if !unstaged.trim().is_empty() {
        text.push_str(&unstaged);
    }
    if !staged.trim().is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str("# --- staged ---\n");
        text.push_str(&staged);
    }
    // One `git diff --no-index` per untracked file. Run one after another, a
    // tree with a hundred new files in it would be a hundred sequential process
    // spawns before the pane could paint. They are independent, so they go out
    // together and the results are concatenated in the order git listed them.
    let new_files: Vec<&str> = untracked
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        // Skip Wizard's own session state (.wizard/checkpoints, snapshots,
        // etc.), it's an implementation detail, not the user's work, and
        // dumping it here makes the diff sidebar look broken.
        .filter(|file| !is_wizard_state_path(file))
        .collect();
    // Bounded: a tree can hold thousands of untracked files, and answering a
    // keypress by forking one git per file all at once is a worse failure than
    // a slow pane.
    const DIFF_CONCURRENCY: usize = 16;
    let pending: Vec<_> = new_files
        .iter()
        .map(|file| git_diff_untracked(root, file))
        .collect();
    let untracked_text: String = futures_util::stream::iter(pending)
        .buffered(DIFF_CONCURRENCY)
        .collect::<Vec<String>>()
        .await
        .concat();
    if !untracked_text.trim().is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str("# --- untracked ---\n");
        text.push_str(&untracked_text);
    }
    if text.is_empty() {
        text = "(working tree clean)".to_string();
    }
    Ok(text)
}

/// Is this repo-relative path inside Wizard's own state dir (`.wizard/`)?
/// Such files (checkpoints, snapshots) are Wizard internals, not the user's
/// changes, so `/diff` omits them. Matches the dir at the repo root or in
/// any subdir, tolerating either path separator.
pub(super) fn is_wizard_state_path(path: &str) -> bool {
    let path = path.replace('\\', "/");
    path == ".wizard" || path.starts_with(".wizard/") || path.contains("/.wizard/")
}

/// Render a single untracked file as a full addition by diffing it against
/// `/dev/null`. `git diff --no-index` exits 1 when the inputs differ (the
/// normal case here) and reads nothing from the index, so it stays
/// read-only; we take its stdout regardless of exit status and drop the
/// file silently if git can't read it.
async fn git_diff_untracked(root: &Path, file: &str) -> String {
    match tokio::process::Command::new("git")
        .args(["diff", "--no-index", "--no-color", "--", "/dev/null", file])
        .current_dir(root)
        .output()
        .await
    {
        Ok(output) => String::from_utf8_lossy(&output.stdout).into_owned(),
        Err(_) => String::new(),
    }
}

/// `/ui [name]`: wear another agent's terminal chrome, or list what is
/// available.
///
/// Unlike `/theme` this one *persists*: `[ui] skin` exists, so a
/// switch that only lasted until the next launch would be a worse answer than
/// writing the file. A failed write is reported and the switch still stands
/// for this session, the user asked to see it, and they can see it.
///
/// Every look is a different process (`wizard-ui-*`). The binary is found
/// before the config is written, then the TUI quits the way `/quit` does and
/// the look starts once the terminal is restored. Wizard without its binary is
/// drawn here instead; any other missing binary is an error.
///
/// Switching brings the new skin's palette with it, unconditionally: a skin
/// owns its colors outright, so there is no setting to defer to.
pub(super) fn ui_command(app: &mut App, name: Option<&str>) -> String {
    let Some(name) = name else {
        return skin::listing(skin::Skin::Wizard);
    };

    let Some(switched) = skin::Skin::from_key(name) else {
        return format!("error: unknown look '{name}'. /ui lists them.");
    };

    if let Some(gone) = skin::retired(name) {
        return format!("error: the {gone} look is gone. /ui lists the rest.");
    }
    // A full look with no in-process frame has to leave. Wizard leaves only
    // when its binary is installed; otherwise it stays drawn here.
    let bin = switched.companion_bin();
    if !switched.in_process() || skin::launch::companion_installed(bin) {
        let wizard = match std::env::current_exe() {
            Ok(path) => path,
            Err(err) => return format!("error: finding this wizard binary: {err}"),
        };
        if let Err(err) = skin::launch::find_companion(&wizard, bin) {
            return format!("error: {err:#}");
        }
        // Leaving ends the turn and what runs in the background: ask once first.
        if app.ui_asked.take() != Some(switched)
            && let Some(warning) = skin::switch_warning(
                switched,
                app.status.busy,
                app.status.background_tasks,
                app.status.background_subagents,
            )
        {
            app.ui_asked = Some(switched);
            return warning;
        }
        if let Err(err) = save_skin(app, switched) {
            return format!("error: could not save config: {err:#}");
        }
        app.look = Some(switched);
        app.should_quit = true;
        return format!("starting {bin}");
    }

    wear(app, switched)
}

/// Persist `switched`, which this process draws itself. Never starts another UI,
/// so the settings menu can cycle through it without leaving.
pub(super) fn wear(app: &mut App, switched: skin::Skin) -> String {
    if !switched.in_process() {
        return format!(
            "error: {} is its own UI. /ui {} starts it.",
            switched.key(),
            switched.key()
        );
    }

    let mut text = format!("ui: {} — {}", switched.key(), switched.description());
    if let Ok(theme) = theme::set_active_by_name(skin::PALETTE) {
        text.push_str(&format!("\npalette: {} (came with the skin)", theme.name));
    }

    if let Err(err) = save_skin(app, switched) {
        text.push_str(&format!("\ncould not save config: {err:#}"));
    }
    text
}

/// Write `[ui] skin` and nothing else: what this session runs on, which a
/// look may have handed over, stays out of the file.
fn save_skin(app: &mut App, skin: skin::Skin) -> Result<()> {
    app.config.ui.skin = Some(skin.key().to_string());
    let mut saved = Config::load()?;
    saved.ui.skin = app.config.ui.skin.clone();
    saved.save()
}

/// Everything a slash command may touch, borrowed from the main loop for
/// the duration of one dispatch.
pub(super) struct CommandContext<'a> {
    pub(super) app: &'a mut App,
    pub(super) client: &'a mut Arc<dyn LlmProvider>,
    pub(super) agent_slot: &'a mut Option<Agent>,
    pub(super) manager: &'a Arc<Mutex<McpManager>>,
    pub(super) skills: &'a mut Vec<Skill>,
    pub(super) project_root: &'a Path,
    pub(super) mcp_path: &'a Path,
    pub(super) events: &'a EventLoop,
    /// A current-provider picker row is a literal model ID, not `/model provider/id`.
    pub(super) picked_current_model: bool,
}

impl CommandContext<'_> {
    /// Execute one slash command against the running stack.
    ///
    /// Straight through the one dispatcher, so what a command means here is
    /// what it means everywhere. This surface supplies the verbs below.
    pub(super) async fn run(mut self, command: SlashCommand) {
        dispatch(command, &mut self).await;
    }

    /// Keep the shared model overrides and allowlist checks, without re-parsing
    /// a slash in the selected model ID as a provider switch.
    pub(super) async fn pick_current_model(mut self, model: String) {
        self.picked_current_model = true;
        self.run(SlashCommand::Model(Some(model))).await;
    }

    /// True (with a notice) when the agent cannot be touched right now,
    /// a turn is running or a background rebuild is in flight.
    fn agent_unavailable(&mut self, action: &str) -> bool {
        if self.app.status.busy {
            self.app
                .notice(format!("cannot {action} while a turn is running"));
            true
        } else if self.app.rebuilding.is_some() {
            self.app
                .notice(format!("cannot {action} while the agent is rebuilding"));
            true
        } else {
            false
        }
    }

    async fn toggle_diff(&mut self) {
        if self.app.diff.take().is_some() {
            return;
        }
        self.app.diff = Some(crate::tui::app::DiffPane {
            text: match git_diff_text(self.project_root).await {
                Ok(text) => text,
                Err(err) => format!("could not read git diff: {err:#}"),
            },
            scroll: 0,
        });
    }

    /// `/todos`: toggle the compact todo band above the composer.
    fn toggle_todos(&mut self) {
        self.app.show_todos = !self.app.show_todos;
        if self.app.show_todos && self.app.todos.is_empty() {
            self.app
                .notice("todo list is empty — the agent fills it via the `todo` tool");
        }
    }

    /// `/dashboard`: toggle the machine-wide session manager. On open, refresh
    /// the live-session list from the registry; the event loop keeps it current
    /// while it's up.
    fn toggle_dashboard(&mut self) {
        self.app.show_dashboard = !self.app.show_dashboard;
        if self.app.show_dashboard {
            self.app.refresh_sessions();
            self.app.refresh_peek();
        }
    }

    /// Hand this TUI's identity to the session the agent is on now: drop the
    /// old heartbeat, take the new id, and register again. A rebuild reopens
    /// `app.session_id`, so it has to name the session the agent writes to.
    fn adopt_session(&mut self, id: String) {
        crate::agent::session_registry::remove(&self.app.session_id);
        self.app.session_id = id;
        crate::agent::session_registry::write(&self.app.session_record());
        self.forget_verdicts();
    }

    /// A critic or review still running judges the conversation that was just
    /// replaced; its rework must not land in this one.
    fn forget_verdicts(&mut self) {
        self.app.stop_goal_loop("the conversation changed");
        self.app.review_request = None;
    }

    /// `/clear`: rotate the session and empty the transcript view.
    fn clear_conversation(&mut self) {
        if self.agent_unavailable("clear") {
            return;
        }
        if let Some(agent) = self.agent_slot.as_mut() {
            if let Err(err) = agent.clear() {
                self.app
                    .notice(format!("failed to rotate session: {err:#}"));
                return;
            }
            let id = agent.session().id.clone();
            self.adopt_session(id);
        }
        self.app.transcript.clear();
        // Drop any prompts queued behind a previous turn, a cleared
        // conversation shouldn't auto-fire messages the user typed mid-turn.
        self.app.message_queue.clear();
        self.app.scroll_to_bottom();
        // Mirror the agent's counter reset so the status bar drops the previous
        // conversation's totals immediately (not after the next Usage event).
        self.app.status.prompt_tokens = 0;
        self.app.status.completion_tokens = 0;
        self.app.status.context_tokens = self
            .agent_slot
            .as_ref()
            .map(|agent| agent.context_tokens())
            .unwrap_or(0);
        self.app.notice("conversation cleared");
    }

    /// Open the interactive model picker. It paints at once on the current
    /// model; the rest of the provider's list follows when it answers, then
    /// each other ready provider's. Qualify *every* row as `name/model`:
    /// `router/openai/m` must stay distinct from `openai/m`, even when the
    /// former is the initial row refreshed by `take_rows`.
    async fn open_model_picker(&mut self) {
        if self.agent_unavailable("switch models") {
            return;
        }
        let current = self.app.status.model.clone();
        let claude = self.app.config.active().kind == crate::config::ProviderKind::CLAUDE_CODE;
        let id = self.app.start_feed(PickerKind::Model);
        let client = Arc::clone(self.client);
        let tx = self.events.sender();
        let active = self.app.config.active().name;
        let initial = format!("{active}/{current}");
        let others: Vec<ProviderConfig> = self
            .app
            .config
            .providers
            .iter()
            .filter(|p| p.name != active && providers::state(p) == providers::State::Ready)
            .cloned()
            .collect();
        let task = tokio::spawn(async move {
            // The others are asked meanwhile; their rows go in after the
            // active provider's, each provider's together.
            let mut rest = tokio::task::JoinSet::new();
            for provider in others {
                rest.spawn(async move {
                    let models = crate::tui::app::session::models_of(&provider).await;
                    (provider.name, models)
                });
            }
            let (rows, notice) = match client.list_models().await {
                Ok(models) => {
                    let notice = models
                        .is_empty()
                        .then(|| "no models installed — try `ollama pull <model>`".to_string());
                    let rows = models
                        .iter()
                        // The open row is the current model; a tagged copy of
                        // it (`name:latest`) would be the same pick twice.
                        .filter(|model| {
                            model.split(':').next() != Some(current.as_str()) || **model == current
                        })
                        .map(|model| PickerItem {
                            current: *model == current,
                            detail: claude
                                .then(|| crate::llm::claude_names::title(model, &models))
                                .flatten()
                                .unwrap_or_default(),
                            value: format!("{active}/{model}"),
                        })
                        .collect();
                    (rows, notice)
                }
                Err(err) => (Vec::new(), Some(format!("could not list models: {err:#}"))),
            };
            let _ = tx
                .send(Event::PickerRows {
                    feed: id,
                    rows,
                    done: rest.is_empty(),
                    notice,
                })
                .await;
            while let Some(joined) = rest.join_next().await {
                let Ok((name, models)) = joined else {
                    continue;
                };
                let rows = models
                    .iter()
                    .map(|model| PickerItem {
                        value: format!("{name}/{model}"),
                        detail: String::new(),
                        current: false,
                    })
                    .collect();
                let _ = tx
                    .send(crate::tui::app::feed::rows(id, rows, rest.is_empty()))
                    .await;
            }
        });
        if let Some(feed) = self.app.feed.as_mut() {
            feed.abort_with(task.abort_handle());
        }
        self.app.picker = Some(Picker {
            kind: PickerKind::Model,
            title: format!(" select model{} ", crate::tui::app::feed::LOADING),
            items: vec![PickerItem {
                detail: String::new(),
                current: true,
                value: initial,
            }],
            selected: 0,
            filter: String::new(),
        });
    }

    /// Switch models off the event loop: the validation probe and any agent
    /// rebuild run in a background task and come back as
    /// [`Event::AgentRebuilt`], so the TUI never freezes.
    fn switch_model(&mut self, tag: String) {
        if self.agent_unavailable("switch models") {
            return;
        }
        let agent = self.agent_slot.take();
        self.app.rebuilding = Some(format!("switching to {tag}"));
        let client = self.client.clone();
        let config = self.app.config.clone();
        let skills = self.skills.clone();
        let project_root = self.project_root.to_path_buf();
        let manager = Arc::clone(self.manager);
        let notify = self.events.sender();
        // The agent has left its slot for the duration. A panic in the switch
        // (a provider's `list_models`, the native-tool probe) would strand it
        // there with `rebuilding` lit and the session unable to run another
        // turn; the fallback lets the main loop rebuild from the session file
        // instead. See [`crate::tui::app::recover::spawn_answering`].
        crate::tui::app::recover::spawn_answering(
            notify,
            Event::AgentRebuilt(Box::new(crate::tui::app::AgentRebuild {
                agent: None,
                model: None,
                pin_model: false,
                notice: "the model switch crashed — restarting the agent".to_string(),
            })),
            async move {
                // Bounded like every other task that holds the agent: a
                // `list_models` or tool-support probe against an endpoint that
                // accepts the connection and then says nothing would otherwise
                // end the session without ending the process.
                let rebuild = match crate::tui::app::recover::within(
                    "switching model",
                    crate::tui::app::recover::AGENT_REBUILD_DEADLINE,
                    switch_model_task(agent, tag, &client, config, skills, project_root, manager),
                )
                .await
                {
                    Ok(rebuild) => rebuild,
                    Err(timed_out) => crate::tui::app::AgentRebuild {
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

    /// `/agents`: open the subagent roster picker. Lists the built-in and
    /// user-defined subagents with their purpose, tool scope, and step budget.
    /// Selecting one pre-fills a delegation request (subagents are spawned by
    /// the model, so this isn't a direct command).
    fn open_agents_picker(&mut self) {
        let dir = Config::subagents_dir().unwrap_or_default();
        let configs = subagent::available_configs_with_claude(&dir);
        if configs.is_empty() {
            self.app.notice("no subagents available");
            return;
        }
        let items: Vec<PickerItem> = configs
            .into_iter()
            .map(|config| {
                let scope = match &config.tool_scope {
                    None => "all tools".to_string(),
                    Some(names) => names.join(", "),
                };
                PickerItem {
                    detail: format!("{} · {scope} · {}", config.description, config.max_steps),
                    value: config.name,
                    current: false,
                }
            })
            .collect();
        self.app.picker = Some(Picker {
            kind: PickerKind::Subagent,
            title: " delegate to subagent ".to_string(),
            items,
            selected: 0,
            filter: String::new(),
        });
    }

    /// `/plan` (and Shift+Tab) and `/omakase`, which are one state: omakase is
    /// plan mode with the review gate removed, so the two flags move together
    /// and [`PlanState`] is what decides how. Mirrored onto the live agent and
    /// onto the badge, which must not disagree.
    fn apply_plan(&mut self, plan: PlanState) -> bool {
        if self.agent_unavailable("change plan mode") {
            return false;
        }
        if let Some(agent) = self.agent_slot.as_mut() {
            agent.set_plan_mode(plan.plan);
            agent.set_omakase(plan.omakase);
        }
        self.app.plan_mode = plan.plan;
        self.app.omakase = plan.omakase;
        true
    }

    /// Shift+Tab. Genie walks genie → ask → plan → omakase → genie. The ask
    /// stop is skipped when the session's own permission mode already asks.
    pub(crate) fn cycle_mode(&mut self) {
        let plan = PlanState {
            plan: self.app.plan_mode,
            omakase: self.app.omakase,
        };
        if plan == PlanState::default() && !self.app.asking {
            self.set_ask_first(true);
        } else if self.apply_plan(plan.cycled()) {
            self.set_ask_first(false);
        }
    }

    /// The ask stop: edits and commands ask first, as in Claude Code's
    /// `default` mode. Off puts back the mode it replaced.
    fn set_ask_first(&mut self, on: bool) {
        if self.agent_unavailable("change mode") {
            return;
        }
        let Some(agent) = self.agent_slot.as_ref() else {
            return;
        };
        if on {
            self.app.ask_restore = Some(agent.hooks().ask_first());
        } else if let Some(was) = self.app.ask_restore.take() {
            agent.hooks().restore_mode(was);
        } else {
            return;
        }
        self.app.asking = on;
    }

    /// `/rewind`: open the turn picker (newest first). Each row shows the
    /// turn number, the files its edits snapshotted, and the first line of
    /// the prompt that started it. Esc cancels.
    fn open_rewind_picker(&mut self) {
        if self.agent_unavailable("rewind") {
            return;
        }
        let Some(agent) = self.agent_slot.as_ref() else {
            self.app.notice("the agent is busy — try again in a moment");
            return;
        };
        let candidates = agent.rewind_candidates(20);
        if candidates.is_empty() {
            self.app.notice("nothing to rewind yet");
            return;
        }
        let items: Vec<PickerItem> = candidates
            .iter()
            .map(|candidate| {
                let files = candidate
                    .files
                    .iter()
                    .map(|path| {
                        path.file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_else(|| path.display().to_string())
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                let detail = match (candidate.prompt.is_empty(), files.is_empty()) {
                    (false, false) => format!("{} · {files}", candidate.prompt),
                    (false, true) => candidate.prompt.clone(),
                    (true, false) => files,
                    (true, true) => String::new(),
                };
                PickerItem {
                    value: candidate.turn.to_string(),
                    detail,
                    current: false,
                }
            })
            .collect();
        self.app.picker = Some(Picker {
            kind: PickerKind::Rewind,
            title: " rewind to before turn ".to_string(),
            items,
            selected: 0,
            filter: String::new(),
        });
    }

    /// `/rewind <turn> [what]` (or a picker selection): put back the files, the
    /// conversation, both, or a summary, and show the conversation as it now is.
    async fn rewind_to_turn(&mut self, turn: u64, what: RewindWhat) {
        if self.agent_unavailable("rewind") {
            return;
        }
        let Some(agent) = self.agent_slot.as_mut() else {
            self.app.notice("the agent is busy — try again in a moment");
            return;
        };
        match agent.rewind(turn, what).await {
            Ok(said) => {
                if what != RewindWhat::Code {
                    // The rewound turns no longer exist: replay the truncated
                    // conversation into the transcript view (same as `/resume`).
                    let entries = agent.session().entries().unwrap_or_default();
                    self.app.load_transcript(&entries);
                    self.forget_verdicts();
                }
                self.app.notice(said);
            }
            Err(err) => self.app.notice(format!("rewind failed: {err:#}")),
        }
    }

    /// `/resume <id>` (or a picker selection): swap the live agent for one
    /// reopened on session `id` and replay its transcript. The agent must be
    /// idle (the slot is taken during a turn).
    async fn resume_session(&mut self, id: String) {
        if id == self.app.session_id {
            self.app.notice("already in this session");
            return;
        }
        if self.agent_unavailable("resume a session") {
            return;
        }
        if self.agent_slot.is_none() {
            self.app.notice("the agent is busy — try again in a moment");
            return;
        }
        // `build_agent` falls back to the latest session when an id has
        // vanished, which is right for crash recovery and wrong here: the user
        // asked for this one, and would be told they resumed it.
        match Config::sessions_dir().and_then(|dir| Session::open_by_id(&dir, &id)) {
            Ok(Some(_)) => {}
            Ok(None) => {
                self.app.notice(format!("no session {id}"));
                return;
            }
            Err(err) => {
                self.app
                    .notice(format!("could not resume session: {err:#}"));
                return;
            }
        }
        let manager = self.manager.lock().await;
        let agent = build_agent(
            self.client,
            &self.app.config,
            self.skills,
            self.project_root,
            &manager,
            SessionTarget::Id(id.clone()),
        )
        .await;
        drop(manager);
        let mut agent = match agent {
            Ok(agent) => agent,
            Err(err) => {
                self.app
                    .notice(format!("could not resume session: {err:#}"));
                return;
            }
        };
        if self.app.plan_mode {
            agent.set_plan_mode(true);
        }
        self.app.keep_asking(&agent);
        restore_ultra(self.app, &mut agent);
        // Replay the reopened conversation into the transcript view.
        let entries = agent.session().entries().unwrap_or_default();
        let resumed_id = agent.session().id.clone();
        self.app.load_transcript(&entries);
        // Named and counted off the replayed conversation rather than off the
        // raw messages: the model already knows which user-role records were
        // things a person said and which were an agent carrying a tool's
        // images back, and only the first kind is a prompt.
        let prompts: Vec<&str> = self
            .app
            .transcript
            .iter()
            .filter_map(|item| match item {
                crate::agent::transcript::TranscriptItem::User { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let turns = prompts.len();
        let name = prompts
            .first()
            .and_then(|text| text.lines().next())
            .map(|line| line.trim().chars().take(48).collect::<String>())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| resumed_id.clone());
        *self.agent_slot = Some(agent);

        self.app.session_name = name;
        self.adopt_session(resumed_id.clone());
        self.app
            .notice(format!("resumed session {resumed_id} · {turns} turns"));
    }

    /// `/resume-claude <id>`: copy a Claude Code conversation into a new
    /// Wizard session and continue it, where `id` is a Claude Code session id
    /// or a unique prefix of one.
    ///
    /// The import is the only new part; everything after it is
    /// [`Self::resume_session`] on the session it produced, so a conversation
    /// that came from Claude Code behaves from here on exactly like one that
    /// did not.
    ///
    /// `~/.claude` is read and never written, the guard that keeps that true
    /// is a source-level one in [`crate::claude::session`].
    pub(crate) async fn resume_claude(&mut self, id: String) {
        // Refused before the import rather than after, because importing
        // writes a session file: failing afterwards would leave one behind for
        // a resume that was never going to happen.
        if self.agent_unavailable("resume a Claude Code session") {
            return;
        }
        if self.agent_slot.is_none() {
            self.app.notice("the agent is busy — try again in a moment");
            return;
        }
        let cwd = self.app.project_root.display().to_string();
        let path = match crate::agent::session_registry::claude_transcript(&cwd, &id) {
            Ok(path) => path,
            Err(why) => {
                self.app.notice(why);
                return;
            }
        };

        // Off the UI thread: this parses a whole transcript, and a large one
        // is thousands of lines with base64 images in it. On the reactor it
        // freezes the frame loop, which reads as the TUI having hung at
        // exactly the moment the user is waiting to see a conversation.
        let root = self.app.project_root.clone();
        let imported =
            tokio::task::spawn_blocking(move || crate::claude::resume::import(&path, None, &root))
                .await;
        let imported = match imported {
            Ok(Ok(imported)) => imported,
            Ok(Err(err)) => {
                self.app.notice(format!("could not import: {err:#}"));
                return;
            }
            Err(err) => {
                self.app.notice(format!("the import task failed: {err}"));
                return;
            }
        };

        // Said before the resume, so a truncated chain is explained *above*
        // the conversation it truncated rather than under it.
        self.app.notice(imported.summary());
        self.resume_session(imported.id).await;
    }

    /// `/compact`: ask the main loop to run compaction in the background (it
    /// owns the agent slot). Guarded so it can't stack on a busy/rebuilding
    /// agent or a compaction already in flight.
    fn request_compact(&mut self) {
        if self.agent_unavailable("compact") {
            return;
        }
        if self.app.compacting {
            self.app.notice("already compacting");
            return;
        }
        if self.agent_slot.is_none() {
            self.app.notice("the agent is busy — try again in a moment");
            return;
        }
        self.app.pending_compact = true;
    }

    /// `/btw <question>`: one-shot side question. Unlike most commands this is
    /// allowed *while a turn is running*, that is the point, so it does not
    /// go through [`Self::agent_unavailable`]. The main loop owns the client
    /// and either the live agent or a mid-turn snapshot of its history.
    fn ask_aside(&mut self, question: String) {
        if self.app.rebuilding.is_some() {
            self.app
                .notice("cannot ask a side question while the agent is rebuilding");
            return;
        }
        if self.app.pending_btw.is_some() || self.app.btw_inflight {
            self.app
                .notice("already answering a /btw — wait for it to finish");
            return;
        }
        // A light "working on it" marker; the answer arrives as its own notice.
        self.app.notice("answering /btw…");
        self.app.pending_btw = Some(question);
    }

    /// `/fork <task>`: background side quest that inherits the full conversation.
    /// Allowed mid-turn (same as `/btw`); the main loop snapshots a
    /// [`crate::agent::ForkContext`] and detaches the run into the parent's
    /// background-subagent registry so the report lands in history when done.
    fn start_side_quest(&mut self, task: String) {
        if self.app.rebuilding.is_some() {
            self.app.notice("cannot fork while the agent is rebuilding");
            return;
        }
        if self.app.pending_fork.is_some() {
            self.app.notice("already starting a /fork — wait a moment");
            return;
        }
        self.app.notice(format!("forking: {task}"));
        self.app.pending_fork = Some(task);
    }

    /// Open the interactive reasoning-effort picker (`/effort`).
    fn open_effort_picker(&mut self) {
        if self.agent_unavailable("change effort") {
            return;
        }
        let current = self.app.config.reasoning_effort;
        let rows = [
            (
                "xhigh",
                "maximum depth — Grok 4.6 and later only",
                Some(ReasoningEffort::Xhigh),
            ),
            (
                "high",
                "most reasoning — slowest, best on hard tasks",
                Some(ReasoningEffort::High),
            ),
            (
                "medium",
                "balanced reasoning",
                Some(ReasoningEffort::Medium),
            ),
            (
                "low",
                "least reasoning — fastest, cheapest",
                Some(ReasoningEffort::Low),
            ),
            (
                "default",
                "leave the provider default (e.g. Grok 4.6 → high)",
                None,
            ),
        ];
        let items: Vec<PickerItem> = rows
            .iter()
            .map(|(value, detail, effort)| PickerItem {
                value: (*value).to_string(),
                detail: (*detail).to_string(),
                current: *effort == current,
            })
            .collect();
        let selected = items.iter().position(|item| item.current).unwrap_or(0);
        self.app.picker = Some(Picker {
            kind: PickerKind::Effort,
            title: " reasoning effort ".to_string(),
            items,
            selected,
            filter: String::new(),
        });
    }

    /// Set the reasoning effort (`/effort <level>`): applies to the live agent
    /// and persists so it survives a restart. Only reaches providers whose
    /// models accept a `reasoning_effort` field; others ignore it.
    fn apply_effort(&mut self, effort: Option<ReasoningEffort>) -> bool {
        if self.agent_unavailable("change effort") {
            return false;
        }
        if let Some(agent) = self.agent_slot.as_mut() {
            agent.set_reasoning_effort(effort);
        }
        self.app.config.reasoning_effort = effort;
        self.app.keep(Setting::Effort);
        self.persist_config();
        true
    }

    async fn reload_extensions(&mut self) {
        if self.agent_unavailable("reload") {
            return;
        }
        *self.skills = load_skill_roots();
        self.app.custom_commands = crate::commands::load(self.project_root);
        for why in crate::ext::pi::ext::reload().await {
            self.app.notice(format!("error: {why}"));
        }
        let mut manager = self.manager.lock().await;
        match McpConfig::load(self.mcp_path) {
            Ok(mcp_config) => {
                let mcp_config = crate::claude::dir::mcp::overlay(mcp_config, self.project_root);
                if let Err(err) = manager.reload(&mcp_config).await {
                    self.app.notice(format!("MCP reload warning: {err:#}"));
                }
            }
            Err(err) => self
                .app
                .notice(format!("could not reload MCP config: {err:#}")),
        }
        // The rebuilt registry's subagent spawner keeps the session's hooks.
        let Some(hooks) = self
            .agent_slot
            .as_ref()
            .map(|agent| Arc::clone(agent.hooks()))
        else {
            return;
        };
        // `wizard computer setup` in another terminal writes `[computer]`;
        // this is where a running session picks it up.
        if let Some(computer) = crate::config::Config::computer_on_disk() {
            self.app.config.computer = computer;
        }
        match crate::agent::build_tool_registry(&self.app.config, self.client, &hooks, &manager)
            .await
        {
            Ok((registry, subagent_model)) => {
                let tool_count = registry.len();
                if let Some(agent) = self.agent_slot.as_mut() {
                    agent.set_registry(registry);
                    agent.bind_subagent_model(subagent_model);
                    agent.set_skills(self.skills.clone());
                }
                self.app.notice(format!(
                    "reloaded: {tool_count} tools, {} skills",
                    self.skills.len()
                ));
            }
            Err(err) => self.app.notice(format!("reload failed: {err:#}")),
        }
    }

    /// Merge the already-connected MCP servers' tools into the live agent's
    /// registry. Called after the startup background connect finishes, the
    /// slow part (spawning servers, `initialize`) is already done, so this just
    /// re-enumerates tools and swaps the registry. No-op if the agent is not in
    /// its slot (a turn is running); the main loop defers via `mcp_merge_pending`.
    pub(super) async fn merge_mcp_registry(&mut self) {
        let Some(hooks) = self
            .agent_slot
            .as_ref()
            .map(|agent| Arc::clone(agent.hooks()))
        else {
            return;
        };
        let manager = self.manager.lock().await;
        match crate::agent::build_tool_registry(&self.app.config, self.client, &hooks, &manager)
            .await
        {
            Ok((registry, subagent_model)) => {
                // Success is silent: tools simply start working and the
                // "connecting tools…" indicator disappears. A success notice
                // here is tool-flex narration and, emitted ~2s in, would float
                // above the user's first message as if it were a reply to it.
                if let Some(agent) = self.agent_slot.as_mut() {
                    agent.set_registry(registry);
                    agent.bind_subagent_model(subagent_model);
                }
            }
            Err(err) => self.app.notice(format!(
                "MCP connected but registry rebuild failed: {err:#}"
            )),
        }
    }

    /// Run a Claude Code import (dispatched from the `/settings` import
    /// picker), then reload custom commands + MCP servers live so the imported
    /// artifacts take effect without a restart.
    async fn run_claude_import(&mut self, selection: ImportSelection) {
        if self.agent_unavailable("import from Claude Code") {
            return;
        }
        let outcome = match import::run_import(&selection) {
            Ok(outcome) => outcome,
            Err(err) => {
                self.app
                    .notice(format!("Claude Code import failed: {err:#}"));
                return;
            }
        };

        // Adopt the imported spinner verbs (replacing the active list).
        if !outcome.spinner_verbs.is_empty() {
            self.app.config.ui.spinner_verbs = outcome.spinner_verbs.clone();
            self.persist_config();
        }

        // Reload custom commands + MCP servers and rebuild the live tool
        // registry (mirrors `reload`) so imports are usable immediately.
        self.app.custom_commands = crate::commands::load(self.project_root);
        let mut manager = self.manager.lock().await;
        match McpConfig::load(self.mcp_path) {
            Ok(mcp_config) => {
                if let Err(err) = manager.reload(&mcp_config).await {
                    self.app.notice(format!("MCP reload warning: {err:#}"));
                }
            }
            Err(err) => self
                .app
                .notice(format!("could not reload MCP config: {err:#}")),
        }
        if let Some(hooks) = self
            .agent_slot
            .as_ref()
            .map(|agent| Arc::clone(agent.hooks()))
            && let Ok((registry, subagent_model)) =
                crate::agent::build_tool_registry(&self.app.config, self.client, &hooks, &manager)
                    .await
            && let Some(agent) = self.agent_slot.as_mut()
        {
            agent.set_registry(registry);
            agent.bind_subagent_model(subagent_model);
            agent.set_skills(self.skills.clone());
        }
        drop(manager);

        let summary = outcome.summary();
        self.app.notice(if summary.is_empty() {
            "nothing to import from Claude Code".to_string()
        } else {
            format!("imported from Claude Code:\n{summary}")
        });
    }

    fn start_evolve(&mut self, deep: bool, description: String) {
        let tier = if deep {
            EvolveTier::Deep
        } else {
            EvolveTier::Runtime
        };
        // The explicit `/evolve` command is the user's consent; the outcome
        // notice reports exactly what was added.
        let request = EvolveRequest { description, tier };
        let env = self
            .agent_slot
            .as_ref()
            .map(|agent| agent.tool_context().env.to_vec())
            .unwrap_or_default();
        let mut evolver = Evolver::new(self.app.config.clone()).with_env(&env);
        let notify = self.events.sender();
        tokio::spawn(async move {
            let message = match evolver.run(request).await {
                Ok(outcome) => crate::ext::evolve::describe_outcome(&outcome),
                Err(err) => format!("evolve failed: {err:#}"),
            };
            let _ = notify.send(Event::Notice(message)).await;
        });
    }

    /// Fork Wizard to the user's GitHub and surface the one-liner install
    /// command. Runs in a background task so the TUI stays responsive.
    ///
    /// The body is a plugin, so this is a lookup and a notice: both arms of
    /// the `Result` are already worded and the plugin writes its own failures.
    fn start_publish(&mut self, branch: Option<String>) {
        let notify = self.events.sender();
        tokio::spawn(async move {
            let args = serde_json::json!({ "branch": branch });
            let message = match crate::ext::plugins::run_tool("publish", args).await {
                Ok(summary) => summary,
                Err(message) => message,
            };
            let _ = notify.send(Event::Notice(message)).await;
        });
    }

    /// Persist `App.config` to disk, surfacing any error as a notice.
    fn persist_config(&mut self) {
        if let Err(err) = self.app.save_config() {
            self.app.notice(format!("could not save config: {err:#}"));
        }
    }

    /// Rebuild the live client + agent from the current active provider (after
    /// a `/provider use`/`add`). Runs synchronously; reports `summary` on
    /// success. Mirrors how the model picker probes the backend inline.
    pub(super) async fn rebuild_active_provider(&mut self, summary: String) {
        let provider = self.app.config.active();
        let client = match provider.build() {
            Ok(client) => client,
            Err(err) => {
                self.app.notice(format!(
                    "could not build provider '{}': {err:#}",
                    provider.name
                ));
                return;
            }
        };
        *self.client = client;
        // The warning was about the provider being left.
        self.app.provider_health_error = None;
        // A switch to a backend that brings its own process may target one
        // that is not up yet: kick off the auto-start in the background (the
        // rebuild below proceeds regardless; probes fall back until the model
        // loads). Silent here rather than announced, the plugin's own
        // "starting…" line arrives a moment later through the progress sink,
        // and saying it twice in two wordings is worse than saying it once in
        // the words of whatever is actually starting.
        if provider
            .descriptor()
            .is_some_and(|descriptor| descriptor.manages_local_server())
            && server::local_server().is_down(&provider).await
        {
            self.start_server_task(provider.clone());
        }
        let model = self.app.config.active().model;
        self.rebuild_agent_with(model, summary, "switched provider")
            .await;
    }

    /// Rebuild the live agent against the current `client` (which the caller has
    /// already set), set the status-bar model label, and report `summary`.
    /// Shared by [`rebuild_active_provider`](Self::rebuild_active_provider) and
    /// the `/fusion` toggle. `context` names the action in the failure notice.
    async fn rebuild_agent_with(&mut self, model_label: String, summary: String, context: &str) {
        let session = match self.agent_slot.as_ref() {
            Some(agent) => SessionTarget::Id(agent.session().id.clone()),
            None => SessionTarget::Fresh,
        };
        let manager = self.manager.lock().await;
        match build_agent(
            self.client,
            &self.app.config,
            self.skills,
            self.project_root,
            &manager,
            session,
        )
        .await
        {
            Ok(mut agent) => {
                // A rebuilt agent starts with plan mode off; restore the
                // session's setting.
                if self.app.plan_mode {
                    agent.set_plan_mode(true);
                }
                self.app.keep_asking(&agent);
                if let Some(old) = self.agent_slot.as_ref() {
                    agent.usage().carry_session(old.usage());
                }
                restore_ultra(self.app, &mut agent);
                *self.agent_slot = Some(agent);
                self.app.status.model = model_label;
                self.app.status.served_by = None;
                self.app.notice(summary);
            }
            Err(err) => {
                *self.agent_slot = None;
                self.app.notice(format!(
                    "{context} but could not start the agent: {err:#} — /quit and relaunch"
                ));
            }
        }
    }

    /// Toggle `/fusion`: swap the active client to a
    /// [`FusionProvider`](crate::agent::fusion) (panel debate → synthesizer) when
    /// off, or back to the underlying single provider when on. Like a provider
    /// switch, this rebuilds the agent over the same session.
    ///
    /// It stacks with `/ultra`. Nesting one fan-out inside the other would
    /// make every ultra candidate re-run the whole panel: candidates × panel ×
    /// rounds before the first token. Both are the one council instead, and
    /// turning fusion on *deals* the ultra roster across the panel's providers.
    /// That is [`Self::reseat_ultra`]'s job, and it happens on both edges of
    /// this toggle.
    async fn switch_fusion(&mut self) {
        if self.agent_unavailable("toggle fusion") {
            return;
        }
        if self.app.fusion_active {
            self.app.fusion_active = false;
            // The seats went with the panel; a roster still holding them would
            // keep answering from providers that are no longer active.
            self.reseat_ultra();
            self.rebuild_active_provider("fusion off — back to the single model".to_string())
                .await;
            return;
        }

        let fusion = match self.app.config.effective_fusion() {
            Some(fusion) => fusion,
            None => {
                self.app.notice(
                    "fusion needs at least one configured provider — add one with /provider, \
                     then /fusion config",
                );
                return;
            }
        };
        let provider = match self.app.config.build_fusion_from(&fusion) {
            Ok(provider) => provider,
            Err(err) => {
                self.app.notice(format!("could not start fusion: {err:#}"));
                return;
            }
        };
        let label = provider.label();
        *self.client = Arc::new(provider);
        self.app.fusion_active = true;
        // Deal any live `/ultra` roster across the panel *before* the rebuild,
        // because the rebuild re-arms the new agent from `app.ultra` and an
        // unseated roster under a fused client runs the whole panel debate once
        // per candidate.
        self.reseat_ultra();
        let stacked = match self.app.ultra.as_ref() {
            Some(engine) => format!(" \u{00b7} {}", engine.label()),
            None => String::new(),
        };
        self.rebuild_agent_with(
            label.clone(),
            format!("{label}{stacked}. Every turn now fuses the panel; /fusion to turn off"),
            "started fusion",
        )
        .await;
    }

    /// The seats an `/ultra` roster is dealt across, given what is active now.
    ///
    /// Empty unless `/fusion` is on, which is the whole of what "the two modes
    /// compose" means here: `[ultra]` names no provider and never will, because
    /// which providers exist is a question about the session and the answer
    /// changes when `/fusion` is toggled without a line of `[ultra]` changing.
    fn ultra_seats(&self) -> Result<Vec<ultra::Seat>, String> {
        if !self.app.fusion_active {
            return Ok(Vec::new());
        }
        let Some(fusion) = self.app.config.effective_fusion() else {
            return Ok(Vec::new());
        };
        crate::agent::fusion::panel_seats(&fusion, &self.app.config.providers)
            .map_err(|err| format!("{err:#}"))
    }

    /// Build an engine from `cfg` and seat it for the current session.
    fn build_seated_ultra(&self, cfg: &UltraConfig) -> Result<Arc<ultra::UltraEngine>, String> {
        let engine = self
            .app
            .config
            .build_ultra_from(cfg)
            .map_err(|err| format!("{err:#}"))?;
        Ok(Arc::new(engine.with_seats(self.ultra_seats()?)))
    }

    /// Re-deal the live `/ultra` roster across the seats the session now
    /// offers, on both edges of the `/fusion` toggle. The roster does not
    /// change; where each candidate runs does, and an engine left holding the
    /// wrong seats is either a panel debate per candidate or a draft from a
    /// provider the user just switched away from.
    fn reseat_ultra(&mut self) {
        if self.app.ultra.is_none() {
            return;
        }
        let built = self.build_seated_ultra(&self.app.config.effective_ultra());
        match built {
            Ok(engine) => {
                if let Some(agent) = self.agent_slot.as_mut() {
                    agent.set_ultra(Some(engine.clone()));
                }
                self.app.ultra = Some(engine);
            }
            // The roster stays as it was rather than being silently dropped:
            // ultra is still on, and saying so is more useful than turning it
            // off behind the user's back.
            Err(err) => self
                .app
                .notice(format!("ultra roster could not be re-seated: {err}")),
        }
    }

    /// Toggle `/ultra`: a council of lens subagents. Where `/fusion` swaps the
    /// client and therefore has to rebuild the agent from scratch, ultra swaps
    /// nothing: the candidates fan out over the client and model that are
    /// already active, or over the fusion panel's providers when that is also
    /// on. So this is a plain flag on the live agent: no rebuild, no session
    /// reset, and the conversation in front of the user survives the toggle,
    /// which is what makes it usable mid-task ("that answer was thin, /ultra,
    /// try again").
    fn switch_ultra(&mut self) {
        if self.agent_unavailable("toggle ultra") {
            return;
        }
        if self.app.ultra.is_some() {
            self.app.ultra = None;
            if let Some(agent) = self.agent_slot.as_mut() {
                agent.set_ultra(None);
            }
            self.app
                .notice("ultra off — one agent per turn again, no pre-phase");
            return;
        }
        // `build_ultra_from` is the sole validation gate for `[ultra]`, so a
        // roster the user hand-edited into an unusable state surfaces here, at
        // the toggle, instead of at the top of their next turn. Seating is part
        // of the same step: with `/fusion` on, a roster that failed to seat
        // would bill the turn at candidates × panel × rounds, so it is refused
        // rather than run.
        let engine = match self.build_seated_ultra(&self.app.config.effective_ultra()) {
            Ok(engine) => engine,
            Err(err) => {
                self.app.notice(format!("could not start ultra: {err}"));
                return;
            }
        };
        let label = engine.label();
        if let Some(agent) = self.agent_slot.as_mut() {
            agent.set_ultra(Some(engine.clone()));
        }
        self.app.ultra = Some(engine);
        self.app.notice(format!(
            "{label}: each turn now drafts, compares, then acts; /ultra to turn off"
        ));
    }

    /// Save the roster chosen at that editor. Building it first is not a
    /// formality: [`UltraEngine::build`](ultra::UltraEngine::build) is the only
    /// thing that rejects an unknown lens or an out-of-range count, so a roster
    /// that would not run is reported and never written. When ultra is already
    /// on, the live agent moves to the new roster in the same breath as the
    /// badge, the two must not disagree about how many candidates the next turn
    /// is about to spend.
    fn save_ultra_roster(&mut self, ultra: UltraConfig) {
        let engine = match self.build_seated_ultra(&ultra) {
            Ok(engine) => engine,
            Err(err) => {
                self.app.notice(format!("ultra roster rejected: {err}"));
                return;
            }
        };
        let label = engine.label();
        self.app.config.ultra = Some(ultra);
        if let Err(err) = self.app.save_config() {
            self.app
                .notice(format!("could not save ultra config: {err:#}"));
            return;
        }
        if self.app.ultra.is_none() {
            self.app.notice(format!("{label} — /ultra to turn on"));
            return;
        }
        match self.agent_slot.as_mut() {
            Some(agent) => {
                agent.set_ultra(Some(engine.clone()));
                self.app.ultra = Some(engine);
                self.app.notice(format!("{label} — applied"));
            }
            // Mid-turn the agent is inside the turn and holds the old engine.
            // Swapping only the badge would misreport a fan-out the user is
            // watching run, so leave both alone and say which one they have.
            None => self.app.notice(format!(
                "{label} — saved; the running turn keeps the old roster, /ultra off then on to \
                 pick this one up"
            )),
        }
    }

    /// Handle `/provider` subcommands: list, switch, add, or remove providers.
    async fn provider_command(&mut self, action: ProviderAction) {
        self.run_provider_command(action).await;
        // What the picker started ends back in the picker, on the provider
        // that is now active.
        if std::mem::take(&mut self.app.back_to_providers) && self.app.pending_setup.is_none() {
            self.app.open_provider_picker();
        }
    }

    async fn run_provider_command(&mut self, action: ProviderAction) {
        match action {
            // The bare `/provider` menu is a chooser, opened by the dispatcher.
            ProviderAction::Menu => self.app.open_provider_picker(),
            ProviderAction::List => {
                let listing = providers::listing(
                    &self.app.config,
                    &self.app.config.active().name,
                    &providers::process_env,
                );
                self.app.notice(providers::in_place(listing));
            }
            ProviderAction::Use(name) => self.provider_use(name).await,
            ProviderAction::Connect { what, .. } if what.is_empty() => {
                self.app.open_provider_type_picker();
            }
            ProviderAction::Connect { what, args } => self.provider_connect(what, args).await,
            ProviderAction::Add {
                name,
                kind,
                base_url,
                model,
                api_key_env,
            } => {
                self.provider_add(name, kind, base_url, model, api_key_env)
                    .await
            }
            ProviderAction::Remove(name) => self.provider_remove(name).await,
        }
    }

    async fn provider_use(&mut self, name: String) {
        if self.agent_unavailable("switch providers") {
            return;
        }
        if !self.app.config.providers.iter().any(|p| p.name == name) {
            self.app
                .notice(format!("no provider named '{name}' — try /provider list"));
            return;
        }
        self.app.config.active_provider = Some(name.clone());
        self.app.keep(Setting::Provider);
        self.persist_config();
        self.rebuild_active_provider(format!("switched to provider '{name}'"))
            .await;
    }

    /// A model on another provider, from the model picker: that provider
    /// becomes the active one, on that model.
    async fn switch_provider_model(&mut self, name: String, model: String) {
        if self.agent_unavailable("switch models") {
            return;
        }
        self.app.config.active_provider = Some(name.clone());
        self.app.config.pin_active_model(&model);
        self.app.keep(Setting::Provider);
        self.persist_config();
        self.rebuild_active_provider(format!("switched to {name}/{model}"))
            .await;
    }

    /// `/provider add <what> [key] [model]`, typed or from the add menu: one
    /// request to the provider first, so a refused key is never stored and a
    /// server that does not answer is said to be so.
    async fn provider_connect(&mut self, what: String, args: Vec<String>) {
        if self.agent_unavailable("add a provider") {
            return;
        }
        // These two sign in with their own program, on the plain terminal.
        let setup = match what.as_str() {
            "claude-code" => Some(SetupSection::ClaudeCode),
            "cursor" => Some(SetupSection::Cursor),
            _ => None,
        };
        if setup.is_some() {
            self.app.pending_setup = setup;
            return;
        }
        // The ChatGPT subscription signs in through the browser; once that
        // lands, the provider is added and switched to.
        if what == "chatgpt" && !providers::chatgpt_signed_in() {
            return self.start_login(what, false);
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let planned = providers::plan_add(&what, &args, &self.app.config, &providers::process_env);
        let mut add = match planned {
            Ok(add) => add,
            Err(message) => return self.app.notice(message),
        };
        let unchecked = match providers::check(&mut add).await {
            Check::Ok => None,
            Check::Rejected(reason) => {
                let kept = if add.rekeys { "changed" } else { "added" };
                return self.app.notice(format!("{reason}. Nothing was {kept}."));
            }
            Check::Unreachable(reason) => Some(reason),
        };
        let name = add.provider.name.clone();
        if let Some(key) = &add.key
            && let Err(err) = crate::platform::credentials::store(&name, key)
        {
            return self.app.notice(format!("could not store the key: {err:#}"));
        }
        let did = if add.rekeys { "new key for" } else { "added" };
        let summary = match unchecked {
            Some(reason) => format!("{did} {name}, unchecked: {reason}"),
            None => format!("{did} {name} · {}", add.provider.model),
        };
        self.add_provider_config(add.provider, summary).await;
    }

    async fn provider_add(
        &mut self,
        name: String,
        kind: ProviderKind,
        base_url: String,
        model: String,
        api_key_env: Option<String>,
    ) {
        if self.agent_unavailable("add a provider") {
            return;
        }
        let provider = ProviderConfig {
            name: name.clone(),
            kind,
            base_url,
            model,
            api_key_env: api_key_env.clone(),
            ..ProviderConfig::default()
        };
        let reminder = api_key_env
            .map(|env| format!(" — remember to `export {env}=<key>` for this provider"))
            .unwrap_or_default();
        self.add_provider_config(
            provider,
            format!("added and switched to provider '{name}'{reminder}"),
        )
        .await;
    }

    /// Add (or replace) `provider`, switch to it, persist config, and rebuild
    /// the live agent. Shared by both forms of `/provider add` and the xAI
    /// OAuth auto-add.
    pub(super) async fn add_provider_config(&mut self, provider: ProviderConfig, summary: String) {
        self.app.config.adopt(provider);
        self.app.keep(Setting::Provider);
        self.persist_config();
        self.rebuild_active_provider(summary).await;
    }

    /// `/provider remove <name>`: the provider and its stored key. Removing
    /// the active one moves to the first that is left.
    async fn provider_remove(&mut self, name: String) {
        let was_active = self.app.config.active().name == name;
        if was_active && self.agent_unavailable("remove the active provider") {
            return;
        }
        let said = match providers::remove(&mut self.app.config, &name) {
            Ok(said) => said,
            Err(message) => return self.app.notice(message),
        };
        self.persist_config();
        if was_active && !self.app.config.providers.is_empty() {
            self.app.keep(Setting::Provider);
            let next = self.app.config.active().name;
            self.rebuild_active_provider(format!("{said}; now on {next}"))
                .await;
        } else {
            self.app.notice(said);
        }
    }

    /// Handle `/server` subcommands: status, start, or stop the local
    /// llama-server.
    async fn server_command(&mut self, action: ServerAction) {
        match action {
            ServerAction::Status => self.server_status().await,
            ServerAction::Start => self.server_start(),
            ServerAction::Stop => self.server_stop(),
        }
    }

    /// The active provider and the thing that manages its process, when it has
    /// one; otherwise a notice saying why `/server` has nothing to act on.
    fn local_server(&mut self) -> Option<(ProviderConfig, Arc<server::LocalServerHandle>)> {
        let provider = self.app.config.active();
        if !provider
            .descriptor()
            .is_some_and(|descriptor| descriptor.manages_local_server())
        {
            self.app
                .notice(server::not_managed(&provider.name, provider.kind.as_str()));
            return None;
        }
        Some((provider, server::local_server()))
    }

    async fn server_status(&mut self) {
        let Some((provider, managed)) = self.local_server() else {
            return;
        };
        let line = managed.status(&provider).await;
        self.app.notice(line);
    }

    /// `/server start`: hand it to the background and get out of the way.
    ///
    /// The already-running check, the "starting…" line and the readiness
    /// wording are the plugin's, including the short-circuit: an
    /// already-running server answers `Ok` with a line saying so, which is the
    /// same shape as having started one. The composer
    /// stays live throughout, which matters because the slow path here can be
    /// a multi-gigabyte download.
    fn server_start(&mut self) {
        let Some((provider, _)) = self.local_server() else {
            return;
        };
        self.start_server_task(provider);
    }

    fn server_stop(&mut self) {
        let Some((_, managed)) = self.local_server() else {
            return;
        };
        let message = managed.stop();
        self.app.notice(message);
    }

    /// `/login xai|chatgpt [force]`: run an OAuth sign-in in the background,
    /// streaming progress (including the URL to open) into the transcript as
    /// notices. A live xAI session is left alone unless `force` is set.
    fn start_login(&mut self, provider: String, force: bool) {
        let notify = self.events.sender();
        let chatgpt = provider == "chatgpt";
        if chatgpt {
            self.app.notice(
                "starting the ChatGPT sign-in; your browser should open shortly (esc cancels)",
            );
        } else if !force && crate::llm::xai_oauth::signed_in() {
            self.app
                .notice("already signed in to xAI; run `/login xai force` to replace the session");
        } else {
            self.app
                .notice("starting the xAI sign-in; your browser should open shortly (esc cancels)");
        }
        let task = tokio::spawn(async move {
            let progress = {
                let notify = notify.clone();
                move |line: &str| {
                    // The progress callback is sync; relay each line through
                    // its own send task.
                    let notify = notify.clone();
                    let line = line.to_string();
                    tokio::spawn(async move {
                        let _ = notify.send(Event::Notice(line)).await;
                    });
                }
            };
            // The TUI is reading stdin for keystrokes, so the paste fallback
            // has no channel here; `login` still reports how to forward the
            // callback port, which is the way through from a remote session.
            let paste = crate::llm::oauth_callback::PasteChannel::Disabled;
            let (signed_in, provider, who) = if chatgpt {
                use crate::llm::providers::chatgpt::oauth;
                (
                    oauth::login(progress, paste).await,
                    oauth::provider_config(),
                    "ChatGPT",
                )
            } else {
                (
                    crate::llm::xai_oauth::login(progress, paste, force).await,
                    crate::llm::xai_oauth::provider_config(),
                    "xAI",
                )
            };
            match signed_in {
                Ok(()) => {
                    // Auto-add the OAuth provider and switch to it; the main
                    // loop owns the config + agent slot.
                    let _ = notify
                        .send(Event::ProviderActivated(Box::new(provider)))
                        .await;
                }
                Err(err) => {
                    let _ = notify
                        .send(Event::Notice(format!("{who} sign-in failed: {err:#}")))
                        .await;
                }
            }
        });
        self.app.sign_in = Some(task.abort_handle());
    }

    /// `/plugins`: the gallery and the installed list are pickers; install
    /// and remove run in the background (a Pi install can take minutes of
    /// `npm install`) and report through [`Event::PluginsChanged`].
    async fn plugins_command(&mut self, action: PluginsAction) {
        use crate::ext::pi;
        match action {
            PluginsAction::Browse(query) => {
                let hits = match pi::search(&query, 25).await {
                    Ok(hits) => hits,
                    Err(err) => {
                        self.app
                            .notice(format!("couldn't search the Pi gallery: {err:#}"));
                        return;
                    }
                };
                if hits.is_empty() {
                    self.app.notice(format!("no Pi packages match {query:?}"));
                    return;
                }
                let installed: Vec<String> = pi::list_wizard()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|p| p.name)
                    .collect();
                let items = hits
                    .into_iter()
                    .map(|hit| {
                        let mut detail = hit.version.clone();
                        if let Some(description) = &hit.description {
                            detail.push_str(" \u{b7} ");
                            detail.push_str(description);
                        }
                        PickerItem {
                            current: installed.contains(&hit.name),
                            value: hit.source,
                            detail,
                        }
                    })
                    .collect();
                self.app.picker = Some(Picker {
                    kind: PickerKind::PiGallery,
                    title: " Pi plugins \u{b7} beta ".to_string(),
                    items,
                    selected: 0,
                    filter: String::new(),
                });
            }
            PluginsAction::List => {
                let plugins = match pi::list_wizard() {
                    Ok(plugins) => plugins,
                    Err(err) => {
                        self.app
                            .notice(format!("couldn't read the Pi plugins: {err:#}"));
                        return;
                    }
                };
                if plugins.is_empty() {
                    self.app
                        .notice("no Pi plugins installed for Wizard; /plugins <search> finds some");
                    return;
                }
                let items = plugins
                    .into_iter()
                    .map(|plugin| {
                        let (works, _) = plugin.summary();
                        PickerItem {
                            detail: format!("{} \u{b7} {}", works, plugin.source),
                            value: plugin.name,
                            current: false,
                        }
                    })
                    .collect();
                self.app.picker = Some(Picker {
                    kind: PickerKind::PiInstalled,
                    title: " Pi plugins installed for Wizard \u{b7} enter to remove ".to_string(),
                    items,
                    selected: 0,
                    filter: String::new(),
                });
            }
            PluginsAction::Install { spec, target } => {
                self.app
                    .notice(format!("installing {spec} for {}\u{2026}", target.label()));
                let notify = self.events.sender();
                tokio::spawn(async move {
                    let report = pi::install(&spec, target).await;
                    let text = pi::describe_report(&report, "installed");
                    let _ = notify.send(Event::PluginsChanged(text)).await;
                });
            }
            PluginsAction::Remove { name, target } => {
                let notify = self.events.sender();
                tokio::spawn(async move {
                    let report = pi::remove(&name, target).await;
                    let text = pi::describe_report(&report, "removed");
                    let _ = notify.send(Event::PluginsChanged(text)).await;
                });
            }
        }
    }

    /// The main loop's half of [`Event::PluginsChanged`]: the report, then
    /// skills and custom commands reloaded from disk.
    pub(super) fn plugins_changed(&mut self, report: String) {
        self.app.notice(report.trim_end().to_string());
        *self.skills = load_skill_roots();
        self.app.custom_commands = crate::commands::load(self.project_root);
        match self.agent_slot.as_mut() {
            Some(agent) => agent.set_skills(self.skills.clone()),
            None => self
                .app
                .notice("the agent is busy: /reload after this turn to hand it the new skills"),
        }
    }

    /// Background half of `/server start` (and the post-switch auto-start):
    /// bring the local server up for `provider`, streaming progress into the
    /// transcript as notices.
    ///
    /// The handle is taken inside the task rather than passed in, so the two
    /// callers do not each have to carry one for something that might take
    /// minutes.
    fn start_server_task(&self, provider: ProviderConfig) {
        let notify = self.events.sender();
        tokio::spawn(async move {
            let managed = server::local_server();
            let progress = NoticeProgress {
                notify: notify.clone(),
            };
            let message = match managed.start(provider, Box::new(progress)).await {
                Ok(line) | Err(line) => line,
            };
            let _ = notify.send(Event::Notice(message)).await;
        });
    }
}

/// The terminal's half of the one dispatcher.
///
/// Every method here is a verb: what to change, what can be seen. None of them
/// decides what a command *means* or what it says about itself. That is
/// [`crate::commands::surface::dispatch`]'s, once, for every surface.
#[async_trait]
impl CommandSurface for CommandContext<'_> {
    fn surface(&self) -> Surface {
        Surface::Tui
    }

    fn project_root(&self) -> PathBuf {
        self.project_root.to_path_buf()
    }

    /// One channel: a refusal reads like any other line of the transcript.
    fn notice(&mut self, text: String) {
        let text = crate::tui::mux::rewrite(&text);
        self.app.notice(text);
    }

    fn error(&mut self, message: String) {
        self.app.notice(message);
    }

    /// Mid-turn the agent is out of its slot, so the session id and the task
    /// count are unknown and the status bar's mirror is the best source for the
    /// token counts. Reported as `None` rather than as zero.
    fn snapshot(&self) -> SessionSnapshot {
        let provider = self.app.config.active();
        let agent = self.agent_slot.as_ref();
        let (prompt_tokens, completion_tokens) = match agent {
            Some(agent) => agent.usage().session_totals(),
            None => (
                self.app.status.prompt_tokens,
                self.app.status.completion_tokens,
            ),
        };
        SessionSnapshot {
            model: self.app.status.model.clone(),
            provider_name: provider.name.clone(),
            provider_kind: provider.kind,
            provider_base_url: provider.base_url.clone(),
            effort: self.app.config.reasoning_effort,
            max_steps: None,
            session: agent.map(|agent| agent.session().id.clone()),
            prompt_tokens,
            completion_tokens,
            // Only when the agent is in its slot. The status bar mirrors the
            // two flat totals and nothing else, so mid-turn there is no cache
            // split to report and `/cost` says so by pricing as all-fresh.
            cache_tokens: agent.map(|agent| agent.usage().session_cache_totals()),
            apart: agent
                .map(|agent| agent.usage().session_apart())
                .unwrap_or_default(),
            resumed: agent.is_some_and(|agent| agent.usage().resumed()),
            reasoning_tokens: agent.map(|agent| agent.usage().session_reasoning_tokens()),
            context_tokens: agent.map(|agent| agent.context_tokens()),
            background_tasks: agent.map(|agent| agent.running_tasks()),
            todos: crate::tools::todo::progress(&self.app.todos),
            plan: self.plan(),
            ultra: self.app.ultra.as_ref().map(|ultra| ultra.label()),
            usd_per_mtok_in: provider.usd_per_mtok_in,
            usd_per_mtok_out: provider.usd_per_mtok_out,
        }
    }

    fn policy(&self) -> Option<crate::agent::permissions::Policy> {
        self.agent_slot.as_ref().map(|agent| agent.hooks().policy())
    }

    fn plan(&self) -> PlanState {
        PlanState {
            plan: self.app.plan_mode,
            omakase: self.app.omakase,
        }
    }

    fn background_tasks(&self) -> Result<Vec<Task>, String> {
        // The registry, not the agent. Mid-turn the agent is out of its slot,
        // and asking it would answer "unavailable while a turn is running", the
        // one moment anybody types `/bashes`, since a background task is
        // something a *running* turn put there. `App::tasks` is a clone of the
        // same `Arc` the agent holds, so it stays reachable either way.
        match (self.agent_slot.as_ref(), self.app.tasks.as_ref()) {
            (Some(agent), _) => Ok(agent.tasks()),
            (None, Some(registry)) => Ok(registry.list()),
            (None, None) => Err("background tasks: no agent has been built yet".to_string()),
        }
    }

    fn rewind_candidates(&self) -> Vec<RewindCandidate> {
        self.agent_slot
            .as_ref()
            .map(|agent| agent.rewind_candidates(20))
            .unwrap_or_default()
    }

    async fn set_model(&mut self, tag: String) {
        if self.picked_current_model {
            return self.switch_model(tag);
        }
        let other = super::session::on_another_provider(&tag, &self.app.config)
            .map(|(name, model)| (name.to_string(), model.to_string()));
        match other {
            Some((name, model)) => self.switch_provider_model(name, model).await,
            None => self.switch_model(tag),
        }
    }

    async fn set_effort(&mut self, effort: Option<ReasoningEffort>) -> bool {
        self.apply_effort(effort)
    }

    async fn set_plan(&mut self, plan: PlanState) -> bool {
        self.apply_plan(plan)
    }

    async fn compact(&mut self) {
        self.request_compact();
    }

    async fn reload(&mut self) {
        self.reload_extensions().await;
    }

    async fn rewind(&mut self, turn: u64, what: RewindWhat) {
        self.rewind_to_turn(turn, what).await;
    }

    async fn btw(&mut self, question: String) {
        self.ask_aside(question);
    }

    async fn fork(&mut self, task: String) {
        self.start_side_quest(task);
    }

    /// A goal set here starts a turn toward it immediately, queued behind any
    /// running one, so the dispatcher does not add the "send a message" line
    /// that the surfaces without a queue need.
    async fn start_goal(&mut self, goal: String) -> bool {
        self.app.queue_goal_kickoff(&goal);
        true
    }

    async fn clear_goal(&mut self) {
        self.app.clear_goal_loop();
    }

    async fn evolve(&mut self, deep: bool, description: String) {
        self.start_evolve(deep, description);
    }

    async fn publish(&mut self, branch: Option<String>) {
        self.start_publish(branch);
    }

    async fn toggle_fusion(&mut self) {
        self.switch_fusion().await;
    }

    async fn toggle_ultra(&mut self) {
        self.switch_ultra();
    }

    async fn server(&mut self, action: ServerAction) {
        self.server_command(action).await;
    }

    /// Every chooser this surface has, which is all of them: the terminal is
    /// where the pickers live.
    async fn open(&mut self, chooser: Chooser) -> bool {
        match chooser {
            Chooser::Model => self.open_model_picker().await,
            Chooser::Effort => self.open_effort_picker(),
            Chooser::Rewind => self.open_rewind_picker(),
            Chooser::Resume => self.app.open_resume_picker(self.events.sender(), false),
            Chooser::ResumeClaude => self.app.open_resume_picker(self.events.sender(), true),
            Chooser::Agents => self.open_agents_picker(),
            Chooser::Provider => self.app.open_provider_picker(),
            Chooser::Settings => self.app.open_settings_picker(),
            Chooser::FusionPanel => self.app.open_fusion_picker(),
            Chooser::UltraRoster => self.app.open_ultra_picker(),
            Chooser::Workflows => {
                self.app.workflow_panel =
                    Some(crate::tui::ui::workflow_panel::WorkflowPanel::open());
            }
        }
        true
    }

    async fn clear(&mut self) {
        self.clear_conversation();
    }

    async fn resume(&mut self, id: String) {
        self.resume_session(id).await;
    }

    async fn resume_claude(&mut self, id: String) {
        CommandContext::resume_claude(self, id).await;
    }

    async fn toggle_panel(&mut self, panel: Panel) {
        match panel {
            Panel::Diff => self.toggle_diff().await,
            Panel::Todos => self.toggle_todos(),
            Panel::Dashboard => self.toggle_dashboard(),
        }
    }

    async fn toggle_vim(&mut self) {
        self.app.toggle_vim();
    }

    async fn set_ui(&mut self, name: Option<String>) {
        let text = ui_command(self.app, name.as_deref());
        self.app.notice(text);
    }

    async fn set_view(&mut self, compact: Option<bool>) {
        self.app.set_compact_view(compact);
    }

    async fn quit(&mut self) {
        self.app.should_quit = true;
    }

    async fn apply_ultra(&mut self, config: UltraConfig) {
        self.save_ultra_roster(config);
    }

    async fn provider(&mut self, action: ProviderAction) {
        self.provider_command(action).await;
    }

    async fn login(&mut self, provider: String, force: bool) {
        self.start_login(provider, force);
    }

    async fn import_claude(&mut self, selection: ImportSelection) {
        self.run_claude_import(selection).await;
    }

    async fn plugins(&mut self, action: PluginsAction) {
        self.plugins_command(action).await;
    }

    fn transcript(&self) -> Option<Vec<(String, String)>> {
        use crate::llm::Role;
        let agent = self.agent_slot.as_ref()?;
        Some(
            agent
                .history()
                .iter()
                .filter_map(|message| {
                    let who = match message.role {
                        Role::User => "user",
                        Role::Assistant => "assistant",
                        Role::System | Role::Tool => return None,
                    };
                    let text = message.text();
                    (!text.trim().is_empty()).then(|| (who.to_string(), text))
                })
                .collect(),
        )
    }

    fn copy_to_clipboard(&mut self, text: &str) -> bool {
        super::term::copy_to_clipboard(text).is_ok()
    }

    fn composer(&self) -> Option<mpsc::Sender<Event>> {
        Some(self.events.sender())
    }
}

/// [`crate::platform::progress::Progress`] adapter for the TUI's `/server start`: relays
/// status lines and download milestones into the transcript as notices (the
/// callback is sync, so each line is sent from its own task). Byte progress
/// is throttled to whole-percent steps, the way the plain-terminal download
/// bar fills, so a multi-GB pull does not flood the transcript.
struct NoticeProgress {
    notify: mpsc::Sender<Event>,
}

impl NoticeProgress {
    fn notice(notify: &mpsc::Sender<Event>, line: String) {
        let notify = notify.clone();
        tokio::spawn(async move {
            let _ = notify.send(Event::Notice(line)).await;
        });
    }
}

impl crate::platform::progress::Progress for NoticeProgress {
    fn status(&self, line: &str) {
        Self::notice(&self.notify, line.to_string());
    }

    fn bytes(
        &self,
        label: &str,
        total: Option<u64>,
    ) -> Box<dyn crate::platform::progress::ByteProgress> {
        Box::new(NoticeBytes {
            notify: self.notify.clone(),
            label: label.to_string(),
            total: total.filter(|total| *total > 0),
            written: std::sync::atomic::AtomicU64::new(0),
            last_percent: std::sync::atomic::AtomicU64::new(0),
        })
    }
}

/// Byte-progress guard for [`NoticeProgress`]: emits a transcript notice on
/// each whole-percent advance and a closing milestone on finish.
struct NoticeBytes {
    notify: mpsc::Sender<Event>,
    label: String,
    total: Option<u64>,
    written: std::sync::atomic::AtomicU64,
    last_percent: std::sync::atomic::AtomicU64,
}

impl crate::platform::progress::ByteProgress for NoticeBytes {
    fn inc(&self, n: u64) {
        use std::sync::atomic::Ordering;
        let written = self.written.fetch_add(n, Ordering::Relaxed) + n;
        if let Some(total) = self.total {
            let percent = written * 100 / total;
            if percent > self.last_percent.swap(percent, Ordering::Relaxed) {
                NoticeProgress::notice(
                    &self.notify,
                    format!(
                        "{} — {percent}% of {:.1} GB",
                        self.label,
                        total as f64 / 1e9
                    ),
                );
            }
        }
    }

    fn finish(self: Box<Self>, msg: &str) {
        if !msg.is_empty() {
            NoticeProgress::notice(&self.notify, msg.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::session::idle::IdleProvider;
    use super::*;
    use crate::agent::transcript::TranscriptItem;
    use crate::llm::ChatMessage;

    /// What a slash command runs against, with a provider that is never called.
    struct Rig {
        app: App,
        client: Arc<dyn LlmProvider>,
        agent_slot: Option<Agent>,
        manager: Arc<Mutex<McpManager>>,
        skills: Vec<Skill>,
        root: tempfile::TempDir,
        events: EventLoop,
    }

    impl Rig {
        /// A TUI on a fresh session, the way startup leaves it.
        async fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let client: Arc<dyn LlmProvider> = Arc::new(IdleProvider);
            let config = Config::default();
            let agent = build_agent(
                &client,
                &config,
                &[],
                root.path(),
                &McpManager::empty(),
                SessionTarget::Fresh,
            )
            .await
            .expect("agent builds");
            let mut app = App::new(config);
            app.session_id = agent.session().id.clone();
            Rig {
                app,
                client,
                agent_slot: Some(agent),
                manager: Arc::new(Mutex::new(McpManager::empty())),
                skills: Vec::new(),
                root,
                events: EventLoop::new(std::time::Duration::from_secs(60)),
            }
        }

        fn ctx(&mut self) -> CommandContext<'_> {
            CommandContext {
                app: &mut self.app,
                client: &mut self.client,
                agent_slot: &mut self.agent_slot,
                manager: &self.manager,
                skills: &mut self.skills,
                project_root: self.root.path(),
                mcp_path: self.root.path(),
                events: &self.events,
                picked_current_model: false,
            }
        }

        fn agent_session(&self) -> String {
            self.agent_slot.as_ref().unwrap().session().id.clone()
        }

        fn last_notice(&self) -> String {
            self.app
                .transcript
                .iter()
                .rev()
                .find_map(|item| match item {
                    TranscriptItem::Notice(text) => Some(text.clone()),
                    _ => None,
                })
                .unwrap_or_default()
        }
    }

    #[tokio::test]
    async fn picker_keeps_a_router_model_distinct_from_a_provider_switch() {
        use crate::tui::app::AppAction;
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let mut rig = Rig::new().await;
        let mut router = rig.app.config.active();
        router.name = "trustedrouter".into();
        router.model = "openai/gpt-5.4".into();
        rig.app.status.model = router.model.clone();
        rig.app.config.providers = vec![router];
        rig.ctx().open_model_picker().await;

        // Supply the second provider's rows ourselves, without a network request.
        let mut direct = rig.app.config.active();
        direct.name = "openai".into();
        rig.app.config.providers.push(direct);
        let id = rig.app.feed.as_ref().unwrap().id;
        let row = |value: &str| PickerItem {
            value: value.into(),
            detail: String::new(),
            current: false,
        };
        rig.app.take_rows(
            id,
            vec![row("trustedrouter/openai/gpt-5.4"), row("openai/gpt-5.4")],
            true,
            None,
        );
        let picker = rig.app.picker.as_ref().unwrap();
        assert_eq!(picker.items.len(), 2);
        assert_eq!(picker.items[1].value, "openai/gpt-5.4");
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        let Some(AppAction::PickCurrentModel(model)) = rig.app.handle_key(enter).unwrap() else {
            panic!("expected a literal model ID");
        };
        assert_eq!(model, "openai/gpt-5.4");
        rig.ctx().pick_current_model(model).await;
        assert_eq!(rig.app.config.active().name, "trustedrouter");
        assert_eq!(
            rig.app.rebuilding.as_deref(),
            Some("switching to openai/gpt-5.4")
        );
    }

    #[tokio::test]
    async fn picker_still_checks_available_models() {
        let mut rig = Rig::new().await;
        let dir = rig.root.path().join(".wizard");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("settings.json"),
            r#"{"availableModels":["allowed"]}"#,
        )
        .unwrap();
        rig.ctx()
            .pick_current_model("openai/nested/model".into())
            .await;
        assert!(rig.last_notice().contains("not in availableModels"));
        assert!(rig.app.rebuilding.is_none());
    }

    /// `/resume` with an id nobody has used must not fall back to the latest
    /// session: the agent would be swapped, and the notice would say "resumed".
    #[tokio::test]
    async fn resuming_a_missing_id_changes_nothing() {
        let mut rig = Rig::new().await;
        // Something for "the latest session" to be.
        let other = Session::create(&Config::sessions_dir().unwrap()).unwrap();
        other.append(&ChatMessage::user("hello")).unwrap();
        let before = rig.agent_session();

        rig.ctx().resume_session("no-such-session".into()).await;

        assert_eq!(rig.agent_session(), before);
        assert_eq!(rig.app.session_id, before);
        assert!(
            rig.last_notice().contains("no-such-session"),
            "{}",
            rig.last_notice()
        );
    }

    /// `/clear` swaps the agent onto a new session file, so the TUI must take
    /// the new id too: otherwise a rebuild after a crash reopens the cleared
    /// conversation, and `/resume` of the new session says "already in this
    /// session" about the wrong one.
    #[tokio::test]
    async fn clearing_moves_the_tui_to_the_new_session() {
        let mut rig = Rig::new().await;
        let old = rig.agent_session();

        rig.ctx().clear_conversation();

        let new = rig.agent_session();
        assert_ne!(new, old);
        assert_eq!(rig.app.session_id, new);
        assert_eq!(rig.app.session_record().id, new);
    }

    #[tokio::test]
    async fn clearing_drops_the_review_in_flight() {
        let mut rig = Rig::new().await;
        rig.app.review_request = Some("do it".to_string());
        rig.ctx().clear_conversation();
        assert_eq!(rig.app.review_request, None);
    }
}

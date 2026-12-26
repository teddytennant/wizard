//! Genie-mode entry point: the terminal event loop that drives [`App`],
//! starts agent turns, and drains queued messages and agent commands.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use futures_util::FutureExt;
use tokio::sync::{Mutex, mpsc};
use tokio::task::JoinHandle;

use crate::agent::session_registry;
use crate::agent::skills::Skill;
use crate::agent::{
    Agent, AgentEvent, CancelHandle, DoneReason, FinishedNotification, ForkContext,
    SideQuestionContext,
};
use crate::commands::SlashCommand;
use crate::config::{Config, Credentials, StepBudget};
use crate::ext::mcp::{McpConfig, McpManager};
use crate::llm::provider::LlmProvider;
use crate::tui::event::{Event, EventLoop};
use crate::tui::skin::handoff::Handoff;

use crate::cli::Cli;

use std::io::IsTerminal;

use crate::tui::image_view::{Detection, ImageCache};

use super::command::CommandContext;
use super::recover::{
    COMPACTION_DEADLINE, DrawFaults, RebuildRecovery, TerminalWatchdog, rebuild_recovery,
    spawn_answering, turn_failure, within,
};
use super::session::{
    SessionTarget, build_agent, is_local_kind, load_skill_roots, restore_ultra,
    spawn_session_rebuild, startup_client,
};
use super::term::{
    TerminalGuard, Tui, copy_to_clipboard, edit_config_file, edit_prompt_in_editor,
    is_terminal_armed, present, present_resized, resize_rect, restore_terminal_best_effort,
    run_setup_suspended, setup_terminal,
};
use super::{AgentRebuild, App, AppAction, INTERRUPT_GRACE};
use crate::tui::skin::handoff::Overlay;

/// Genie-mode entry point: set up the terminal (raw mode + alternate
/// screen), build the agent stack (LLM provider, registry with scripted +
/// MCP tools, skills, session), pre-fill `cli.prompt` if given, and drive
/// the [`EventLoop`](crate::tui::event::EventLoop) until quit. Restores the
/// terminal on exit and on panic. Returns how it ended: an exit code (0 from
/// the TUI itself; the headless fallback propagates its outcome code), or the
/// full look `/ui` asked for.
pub async fn run_tui(
    mut config: Config,
    cli: Cli,
    first_run: Option<crate::tui::onboarding::FirstRun>,
    handoff: Option<Handoff>,
) -> Result<TuiExit> {
    // No usable terminal: run headless when a task was given, otherwise we
    // cannot do anything sensible.
    if !std::io::stdout().is_terminal() || !std::io::stdin().is_terminal() {
        if cli.prompt.is_some() {
            return crate::headless::run(config, cli).await.map(TuiExit::Quit);
        }
        anyhow::bail!("wizard needs a terminal for the TUI; pass -p \"task\" to run headless");
    }

    // Back from a full look: its model and mode, plan mode, and its conversation below.
    let file = crate::config::Config::load().ok();
    if let Some(handoff) = &handoff {
        handoff.apply(&mut config);
    }
    // neither the handed values nor this run's flags belong in config.toml
    let handed_over = file.map(|file| Overlay::between(file, config.clone()));
    let handed_plan = handoff.as_ref().is_some_and(|handoff| handoff.plan);
    let handed_omakase = handoff.as_ref().is_some_and(|handoff| handoff.omakase);
    let resume = match handoff.and_then(|handoff| handoff.session) {
        Some(id) => SessionTarget::Id(id),
        None if cli.claude.resume_id.is_some() => {
            SessionTarget::Id(cli.claude.resume_id.clone().unwrap_or_default())
        }
        None if cli.resume => SessionTarget::Latest,
        None => SessionTarget::Fresh,
    };
    // `-c` and a bare `--resume` reopen the latest session; it is drawn like
    // one named by id. A fresh session has nothing to draw.
    let resumed = !matches!(resume, SessionTarget::Fresh);
    let client = startup_client(&mut config).await?;
    // A cloud provider's health probe was skipped at startup (it would block the
    // first paint); run_tui runs it in the background below. Local providers
    // already proved themselves in startup_client (and loaded the model).
    let active_is_cloud = !is_local_kind(&config.active().kind);

    let project_root = std::env::current_dir().context("resolving project root")?;

    // Settle the per-project trust question here, and only here: the terminal is still
    // ours (no raw mode, and the event loop that drains stdin has not started), so a
    // blocking `read_line` is safe, which `trust` takes as a declaration from the caller
    // (see `crate::claude::trust::Console`). Every later rebuild (`/model`, a provider
    // switch, crash recovery) goes through `hooks::load_specs`, which refuses rather than
    // asks, and finds this answer recorded. The refusal is not printed, since the
    // alternate screen would wipe it; it becomes a notice once `App` exists.
    let trust_refusal = crate::claude::trust::preflight(&project_root);
    crate::ext::pi::found::preflight(&project_root);

    let skills = load_skill_roots();

    let mcp_path = Config::mcp_config_path()?;
    // Start with no MCP servers connected. Connecting them means spawning stdio
    // servers and running the `initialize` handshake (e.g. `npx @playwright/mcp`,
    // ~2s), far too slow to block the first paint. The connect runs on a
    // background task once the TUI is up (see below); its tools merge into the
    // registry via `Event::McpConnected`. Built-in tools work immediately.
    // Shared with background rebuild tasks (model switch, crash recovery).
    let manager = Arc::new(Mutex::new(McpManager::empty()));

    // pi extensions start with the MCP servers, after the first frame.
    crate::ext::pi::ext::defer();
    let mut agent_slot: Option<Agent> = Some(
        build_agent(
            &client,
            &config,
            &skills,
            &project_root,
            &*manager.lock().await,
            resume,
        )
        .await?,
    );
    // Seed so `/btw` and `/fork` work before any turn has run (system prompt
    // alone is enough context for a factual aside or a first side quest).
    let side_question_snapshot: Option<SideQuestionContext> = agent_slot
        .as_ref()
        .map(|agent| agent.side_question_context());
    let fork_snapshot: Option<ForkContext> = agent_slot.as_ref().map(|agent| agent.fork_context());
    // `--plan` / `plan_first = true`: the session starts in plan mode (the
    // App mirror is set from the same config in App::new below).
    if (config.plan_first || handed_plan)
        && let Some(agent) = agent_slot.as_mut()
    {
        agent.set_plan_mode(true);
    }
    // `--omakase` / `omakase = true`: chef's choice. The badge in the status
    // line is lit from `config.omakase` alone (see `App::new`), so without
    // this the TUI claimed omakase while the agent ran plain plan mode, no
    // `OMAKASE_PROMPT`, `interview` still asking, `exit_plan` still opening the
    // human review modal. `set_omakase(true)` turns plan mode on by itself,
    // which is what makes `omakase = true` in config.toml — with no `--plan`
    // and no `plan_first`, land the agent in the mode the badge advertises.
    if (config.omakase || handed_omakase)
        && let Some(agent) = agent_slot.as_mut()
    {
        agent.set_omakase(true);
    }

    // Genie-mode max_steps as configured, used when switching back from
    // sovereign in-session.
    let genie_max_steps = config.max_steps;

    // Identity for this session's dashboard heartbeat.
    let session_id = agent_slot
        .as_ref()
        .map(|agent| agent.session().id.clone())
        .unwrap_or_default();
    let session_name = cli
        .prompt
        .as_deref()
        .and_then(|prompt| prompt.lines().next())
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .map(|line| line.chars().take(48).collect::<String>())
        .unwrap_or_else(|| {
            // No prompt: name the session after its working directory.
            project_root
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "session".to_string())
        });

    let mut app = App::new(config);
    app.plan_mode |= handed_plan || handed_omakase;
    app.omakase |= handed_omakase;
    app.handed_over = handed_over;
    if let Some(line) = crate::cli::terminal::ignored_notice(std::env::args_os()) {
        app.notice(format!("wizard: {line}"));
    }
    app.project_root = project_root.clone();
    if let Some(home) = crate::platform::paths::home_dir() {
        app.load_claude_input(&home, &project_root);
    }
    app.announce_interrupted_goal();
    if let Ok(dir) = crate::config::Config::sessions_dir() {
        app.recent_sessions = crate::agent::session::recent_summaries(&dir, 3, &session_id)
            .into_iter()
            .map(|session| {
                let summary = session
                    .summary
                    .lines()
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_string();
                (session.id, summary)
            })
            .collect();
    }
    app.asking = agent_slot
        .as_ref()
        .is_some_and(|agent| agent.hooks().policy().asks_first());
    app.custom_commands = crate::commands::load(&project_root);
    app.session_id = session_id.clone();
    app.session_name = session_name;
    // The rail kills background subagents through this, so it must be reachable
    // while a turn holds the agent, hence a cloned Arc, not the agent itself.
    app.subagents = agent_slot.as_ref().map(|agent| agent.subagent_registry());
    app.context_window = agent_slot.as_ref().map(|agent| agent.context_window());
    if resumed && let Some(agent) = agent_slot.as_ref() {
        app.load_transcript(&agent.session().entries().unwrap_or_default());
    }
    app.tasks = agent_slot.as_ref().map(|agent| agent.task_registry());
    app.session_started_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Register this session so other sessions' /dashboard can see it.
    crate::agent::session_registry::write(&app.session_record());

    // `wizard agents` opens straight into the dashboard.
    if matches!(cli.command, Some(crate::cli::Command::Agents { .. })) {
        app.show_dashboard = true;
        app.refresh_sessions();
        app.refresh_peek();
    }
    if let Some(prompt) = cli.prompt.clone() {
        app.set_input(prompt);
    }
    // The one-line first-run summary. On the card only: the
    // model is already two lines up, and a notice would repeat it. With it,
    // whatever the credential check could not settle.
    if let Some(first_run) = first_run {
        app.first_run_summary = Some(first_run_line());
        app.first_run_notice = first_run.notice;
    }
    // No startup notice: the welcome screen already shows the model, mode,
    // and help pointers until the first message arrives.

    // ...except this one. The project ships hooks that are not going to run,
    // and the user has to be told where they went: silently dropping them is
    // what makes "my hooks stopped firing" unanswerable. It reads as
    // conversation, so it survives the first draw and scrolls with history.
    if let Some(why) = trust_refusal {
        app.notice(format!("wizard: {why}"));
    }
    if let Some(warning) = app.config.active_provider_warning() {
        app.notice(format!("wizard: {warning}"));
    }
    for problem in crate::agent::permissions::problems(&app.config, &project_root) {
        app.notice(format!("wizard: {problem}"));
    }
    if let Some(dormant) =
        crate::agent::permissions::dormant_rules_once(&app.config, &project_root, "session")
    {
        app.notice(format!("wizard: {dormant}"));
    }
    for key in crate::config::Config::unknown_keys() {
        app.notice(format!("wizard: config.toml: {key}"));
    }

    // session_start hooks fire before the first draw; their activity (and
    // any failures) lands in the transcript as notices.
    {
        let (hook_tx, mut hook_rx) = mpsc::channel::<AgentEvent>(256);
        if let Some(agent) = agent_slot.as_mut() {
            agent.fire_session_start(&hook_tx).await;
        }
        drop(hook_tx);
        while let Some(event) = hook_rx.recv().await {
            app.handle_agent_event(event);
        }
    }

    // Terminal setup (raw mode, alternate screen, keyboard-enhancement probe)
    // must finish *before* EventLoop starts. EventLoop spawns a task that
    // immediately owns crossterm's EventStream; if that stream is already
    // draining stdin, `supports_keyboard_enhancement` can miss its CSI reply
    // and loop forever on poll errors, blank alternate screen, only Ctrl-C
    // gets you out. First paint also wants the terminal fully configured.
    //
    // Raw mode goes on before the image query and the alternate screen after
    // it: the reply must not be echoed or held for a newline, and whatever a
    // terminal prints for a query it does not understand has to land on the
    // screen the alternate screen is about to cover. The first frame is
    // painted while the reply is in flight and the reply is read before the
    // EventLoop takes stdin, so the frame is never held for a terminal that
    // does not answer: `app.images` starts as half-blocks, which every
    // terminal can draw.
    super::term::catch_signals();
    crossterm::terminal::enable_raw_mode().context("enabling raw mode")?;
    let asked = match ImageCache::detect() {
        Detection::Done(images) => {
            *app.images.borrow_mut() = images;
            None
        }
        Detection::Asked(query) => Some(query),
    };
    crate::tui::mux::install(&app.config.ui);
    let mut terminal = match setup_terminal() {
        Ok(terminal) => terminal,
        Err(err) => {
            // Raw mode went on before the image query; the guard that
            // would undo it does not exist yet.
            let _ = crossterm::terminal::disable_raw_mode();
            return Err(err);
        }
    };
    let _guard = TerminalGuard;
    if let Err(err) = present(&mut terminal, |frame| crate::tui::ui::draw(frame, &app)) {
        tracing::warn!("first frame not drawn: {err}");
    }
    tracing::debug!("first frame painted");
    if let Some(query) = asked {
        *app.images.borrow_mut() = query.answer();
    }
    tracing::debug!("terminal images: {:?}", app.images.borrow());

    let events = EventLoop::new(Duration::from_millis(100));
    super::term::send_signals_to(events.sender());
    // A pi extension's `pi.sendUserMessage` becomes the next queued message.
    {
        let (inbox, mut messages) = tokio::sync::mpsc::unbounded_channel();
        crate::ext::pi::ext::set_inbox(inbox);
        let notify = events.sender();
        tokio::spawn(async move {
            while let Some(message) = messages.recv().await {
                if notify.send(Event::Pi(message)).await.is_err() {
                    break;
                }
            }
        });
    }

    // Probe the cloud provider's health off the draw path so the network
    // round-trip doesn't delay launch. Only a failure is surfaced; success is
    // silent. The failure goes to `Event::ProviderHealthFailed` (not a plain
    // notice) so the main loop can show it where it's visible pre-conversation
    // otherwise the welcome screen hides it until the first message fails.
    // A keyed backend with no key and a variable to name gets the remedy
    // straight away instead of a 401 dressed up as a rejected key.
    let active = app.config.active();
    let missing_key = matches!(active.credentials(), Credentials::ApiKey { .. })
        && active.api_key().is_empty()
        && active.key_env_name().is_some();
    if missing_key {
        let var = active.key_env_name().unwrap_or_default();
        app.provider_health_error = Some(format!(
            "no API key for {}: export ${var}, or paste one in `wizard setup`",
            active.name
        ));
    } else if active_is_cloud {
        let probe = client.clone();
        let notify = events.sender();
        tokio::spawn(async move {
            if let Err(err) = probe.health().await {
                let _ = notify
                    .send(Event::ProviderHealthFailed(format!("{err:#}")))
                    .await;
            }
        });
    }

    // The starter prompts read the cwd (two git calls at most). They arrive
    // as an event, so a slow `git status` on a big tree lands on the card
    // after the first frame instead of holding it.
    {
        let notify = events.sender();
        let cwd = project_root.clone();
        tokio::spawn(async move {
            let prompts = tokio::task::spawn_blocking(move || {
                crate::tui::starter::starter_prompts(&crate::tui::starter::CwdFacts::gather(&cwd))
            })
            .await
            .unwrap_or_default();
            if !prompts.is_empty() {
                let _ = notify.send(Event::StarterPrompts(prompts)).await;
            }
        });
    }

    // Connect MCP servers off the draw path so a slow stdio server (npx, etc.)
    // can't delay launch. When the connect finishes, the main loop rebuilds the
    // registry from the now-populated manager (`Event::McpConnected`). The
    // indicator goes up unconditionally and comes down on every exit path
    // (no-servers early return, success, failure) so a message sent before the
    // tools arrive isn't a silent surprise.
    app.mcp_connecting = true;
    {
        let manager = Arc::clone(&manager);
        let mcp_path = mcp_path.clone();
        let notify = events.sender();
        // A panic while connecting (a malformed `initialize` reply, a server
        // that closes its pipe mid-handshake) would otherwise leave the
        // "connecting MCP…" indicator up for the rest of the session.
        spawn_answering(
            events.sender(),
            Event::McpConnected {
                connected: 0,
                configured: 0,
                extensions: 0,
            },
            async move {
                let (extensions, failed) = crate::ext::pi::ext::start_deferred().await;
                for why in failed {
                    let _ = notify.send(Event::Notice(format!("error: {why}"))).await;
                }
                let mcp_config = match McpConfig::load(&mcp_path) {
                    Ok(config) => config,
                    Err(err) => {
                        tracing::warn!("loading {}: {err:#}", mcp_path.display());
                        // Tell the loop to clear the indicator (no servers will
                        // connect): nothing configured, nothing missing.
                        return Some(Event::McpConnected {
                            connected: 0,
                            configured: 0,
                            extensions,
                        });
                    }
                };
                let mcp_config = match std::env::current_dir() {
                    Ok(project) => crate::claude::dir::mcp::overlay(mcp_config, &project),
                    Err(_) => mcp_config,
                };
                // A server whose command is not on PATH is not dialed. That
                // is a quiet line, not the error banner a server that was
                // reached and refused gets: nothing failed, something is
                // not installed.
                let (mcp_config, missing) =
                    mcp_config.split_missing(std::env::var_os("PATH").as_deref());
                for (name, command) in missing {
                    let _ = notify
                        .send(Event::Notice(format!(
                            "{name} MCP server skipped: {command} is not on PATH"
                        )))
                        .await;
                }
                if mcp_config.servers.is_empty() {
                    // Nothing to connect: keep the empty manager and skip the
                    // registry rebuild entirely (the agent already has every
                    // tool).
                    return Some(Event::McpConnected {
                        connected: 0,
                        configured: 0,
                        extensions,
                    });
                }
                let configured = mcp_config.servers.len();
                {
                    let mut manager = manager.lock().await;
                    if let Err(err) = manager.reload(&mcp_config).await {
                        tracing::warn!("connecting MCP servers: {err:#}");
                    }
                }
                let connected = manager.lock().await.connection_count();
                Some(Event::McpConnected {
                    connected,
                    configured,
                    extensions,
                })
            },
        );
    }

    let mut last_heartbeat = Instant::now();
    // See `recover::DrawFaults` and `recover::TerminalWatchdog`: the loop
    // rides out a bad frame instead of exiting, and takes the terminal back if
    // something restored it while the TUI was still using it.
    let mut draw_faults = DrawFaults::new();
    let mut watchdog = TerminalWatchdog::new();
    let mut program_status = super::program_status::Reporter::new();
    // SIGTERM or SIGHUP, which ends the session and sets the exit code.
    let mut signalled: Option<i32> = None;

    let mut session = Session {
        app,
        events,
        client,
        agent_slot,
        agent_task: None,
        agent_cancel: None,
        interrupt_at: None,
        side_question_snapshot,
        fork_snapshot,
        idle_fork_tx: None,
        manager,
        skills,
        project_root,
        mcp_path,
        genie_max_steps,
        failed_rebuilds: 0,
    };
    let s = &mut session;
    loop {
        // A panic on a spawned task runs the process-wide hook in `main`,
        // which restores the terminal, correctly, because it cannot know the
        // process is going to survive. It does, tokio having caught the panic,
        // and the TUI is now painting into the user's scrollback with raw mode
        // off. Take the terminal back before drawing anything into it.
        if watchdog.should_rearm(is_terminal_armed(), Instant::now()) {
            match setup_terminal() {
                Ok(fresh) => {
                    terminal = fresh;
                    let _ = terminal.clear();
                    s.app.notice(
                        "the terminal was reset by a background failure: display restored \
                         (see the session log for the panic)",
                    );
                }
                Err(err) => tracing::warn!("could not re-arm the terminal: {err:#}"),
            }
        }

        // Draw only when the screen would change. An idle tick draws nothing.
        if std::mem::take(&mut s.app.stale) || s.app.animating() {
            if let Err(err) = present(&mut terminal, |frame| crate::tui::ui::draw(frame, &s.app)) {
                if draw_faults.failed() {
                    return Err(
                        anyhow::Error::new(err).context("the terminal stopped accepting frames")
                    );
                }
                // One failed write is routinely an `EINTR` or a full pty
                // buffer, not a dead terminal. Say so once, then keep drawing.
                if draw_faults.consecutive() == 1 {
                    tracing::warn!("frame not drawn: {err}");
                }
                s.app.stale = true;
            } else {
                draw_faults.succeeded();
            }
            program_status.sync(&s.app, &mut std::io::stdout());
        }

        // Refresh this session's heartbeat so other dashboards see it live.
        if last_heartbeat.elapsed() >= Duration::from_secs(3) {
            session_registry::write(&s.app.session_record());
            last_heartbeat = Instant::now();
        }

        let Some(event) = s.events.next().await else {
            break;
        };
        if let Event::Signal(signo) = event {
            signalled = Some(signo);
            break;
        }
        s.app.stale |= !matches!(event, Event::Tick);
        match event {
            // Resize before anything else, and paint the new size in the same
            // update that clears the old one. Waiting for the next tick would
            // leave a torn frame in tmux for as long as nothing else arrived.
            Event::Resize(cols, rows) => {
                if let Some(area) = resize_rect(cols, rows) {
                    let _ = present_resized(&mut terminal, area, |frame| {
                        crate::tui::ui::draw(frame, &s.app)
                    });
                }
            }
            Event::AgentRebuilt(rebuild) => s.agent_rebuilt(*rebuild).await,
            Event::BtwFinished => s.app.btw_inflight = false,
            // A background `/plugins` install or remove finished: say what it
            // did, and reload skills and commands so they are usable at once.
            Event::PluginsChanged(report) => s.commands().plugins_changed(report),
            Event::GoalCritiqued {
                epoch,
                ran,
                verdict,
            } => s.goal_critiqued(epoch, ran, verdict),
            Event::CompletionReviewed(verdict) => s.completion_reviewed(verdict),
            Event::McpConnected {
                connected,
                configured,
                extensions,
            } => s.mcp_connected(connected, configured, extensions).await,
            // The deferred cloud-provider health probe failed: keep the error
            // so it shows at launch rather than only on the first message.
            Event::ProviderHealthFailed(err) => s.app.provider_health_error = Some(err),
            Event::Pi(item) => s.pi(item),
            Event::StarterPrompts(prompts) => s.app.starter_prompts = prompts,
            // A background sign-in succeeded: add and switch to the provider.
            Event::ProviderActivated(cfg) => {
                let who = if cfg.kind == crate::config::ProviderKind::CHATGPT_OAUTH {
                    "ChatGPT"
                } else {
                    "xAI"
                };
                s.commands()
                    .add_provider_config(
                        *cfg,
                        format!("signed in to {who}: provider added and active"),
                    )
                    .await;
            }
            event => s.input(event, &mut terminal).await,
        }
        if s.app.should_quit {
            break;
        }
    }

    // session_end hooks: best-effort, skipped when quitting mid-turn took
    // the agent, with no event surfacing (the TUI is going away).
    if let Some(agent) = session.agent_slot.as_ref() {
        agent.fire_session_end(None).await;
    }
    // A turn still running holds the agent, and `main` exits without
    // dropping the task it is in. Dropped here, it ends its background work
    // and says so in the session.
    if let Some(turn) = session.agent_task.take() {
        turn.abort();
        let _ = tokio::time::timeout(Duration::from_secs(2), turn).await;
    }

    // Drop this session's heartbeat so it leaves the dashboard immediately.
    session_registry::remove(&session.app.session_id);

    drop(_guard);
    restore_terminal_best_effort();
    if let Some(signo) = signalled {
        // After SIGHUP there is no terminal to print the hint on.
        return Ok(TuiExit::Quit(128 + signo));
    }
    // The alternate screen took the conversation with it. Leave the one line
    // that says how to get it back, unless a look is about to take over.
    let talked = session
        .app
        .transcript
        .iter()
        .any(|item| matches!(item, crate::agent::transcript::TranscriptItem::User { .. }));
    if talked && session.app.look.is_none() {
        println!("wizard --resume continues this conversation");
    }
    let handoff = session.agent_slot.as_ref().map(|agent| Handoff {
        session: Some(agent.session().id.clone()),
        provider: session.app.config.active().name,
        model: agent.model().to_string(),
        mode: agent.mode(),
        effort: session.app.config.reasoning_effort,
        plan: agent.plan_mode(),
        omakase: agent.omakase(),
    });
    Ok(session
        .app
        .look
        .map_or(TuiExit::Quit(0), |look| TuiExit::Look(look, handoff)))
}

/// What the main loop owns besides the screen: the app, the agent and the
/// turn that has it, and what a slash command needs to rebuild them.
struct Session {
    app: App,
    events: EventLoop,
    client: Arc<dyn LlmProvider>,
    agent_slot: Option<Agent>,
    agent_task: Option<JoinHandle<Agent>>,
    /// The running turn's cooperative cancel handle, cloned off the agent
    /// before it moved into `agent_task`.
    agent_cancel: Option<CancelHandle>,
    /// When the cooperative interrupt gives up and the task is aborted
    /// instead. `Some` only between a Ctrl-C and the turn actually stopping.
    interrupt_at: Option<Instant>,
    /// Taken when a turn starts, so `/btw` and `/fork` work mid-turn.
    side_question_snapshot: Option<SideQuestionContext>,
    fork_snapshot: Option<ForkContext>,
    /// Forwards fork progress into the loop while no turn is running.
    idle_fork_tx: Option<mpsc::Sender<AgentEvent>>,
    manager: Arc<Mutex<McpManager>>,
    skills: Vec<Skill>,
    project_root: std::path::PathBuf,
    mcp_path: std::path::PathBuf,
    /// Genie-mode `max_steps` as configured, for switching back from
    /// sovereign in-session.
    genie_max_steps: StepBudget,
    /// Consecutive background rebuilds that came back empty-handed. Reset on
    /// the first one that produces an agent.
    failed_rebuilds: u32,
}

impl Session {
    /// What a slash command runs against.
    fn commands(&mut self) -> CommandContext<'_> {
        CommandContext {
            app: &mut self.app,
            client: &mut self.client,
            agent_slot: &mut self.agent_slot,
            manager: &self.manager,
            skills: &mut self.skills,
            project_root: &self.project_root,
            mcp_path: &self.mcp_path,
            genie_max_steps: self.genie_max_steps,
            events: &self.events,
        }
    }

    /// Everything else: the person's input and the agent's own events, then
    /// whatever they left to do before the next frame.
    async fn input(&mut self, event: Event, terminal: &mut Tui) {
        let done_reason = match &event {
            Event::Agent(AgentEvent::Done { reason }) => Some(*reason),
            _ => None,
        };
        // An event handler that fails is a failure to react to one keystroke.
        // Propagating it would end the process, taking the conversation with
        // it, for a keypress the user could simply have pressed again. It goes
        // in the transcript instead.
        let action = match self.app.handle_event(event) {
            Ok(action) => action,
            Err(err) => {
                self.app
                    .notice(format!("error: could not handle that input: {err:#}"));
                None
            }
        };
        if let Some(action) = action {
            self.act(action, terminal).await;
        }
        self.run_suspended(terminal).await;
        if std::mem::take(&mut self.app.pending_compact) {
            self.start_compact();
        }
        if let Some(question) = self.app.pending_btw.take() {
            self.start_btw(question);
        }
        if let Some(task) = self.app.pending_fork.take() {
            self.start_fork(task);
        }
        self.collect_finished();
        if done_reason.is_some() {
            self.finish_turn(done_reason).await;
        }
        self.enforce_interrupt();
        // Slash commands the agent queued via `run_command`, now that it is
        // back in its slot. A crashed turn leaves the slot empty; the queue
        // then waits for the rebuild.
        self.drain_agent_commands().await;
        // Then the next prompt typed mid-turn. One per event: the turn's Done
        // comes back around and drains the rest.
        self.drain_message_queue();
        // Last, background work that finished while nothing was running.
        self.drain_wake();
    }

    /// Start one agent turn from a preprocessed prompt: take the agent out of its
    /// slot, mark the UI busy, and spawn the turn task. Returns `true` when the
    /// turn was started. On a missing agent the prepared prompt is re-queued so a
    /// later idle cycle can retry.
    fn start_turn(&mut self, prepared: crate::commands::Preprocessed) -> bool {
        let Some(mut agent) = self.agent_slot.take() else {
            self.app.message_queue.push_front(prepared);
            return false;
        };
        // The agent core knows no theme; hand it the one on screen.
        agent.set_ui_theme(&crate::tui::theme::active().name);
        // Capture conversation context *before* the agent leaves its slot so a
        // mid-turn `/btw` or `/fork` still has something to ground against.
        self.side_question_snapshot = Some(agent.side_question_context());
        self.fork_snapshot = Some(agent.fork_context());
        // A turn brings its own event forwarder; drop any idle collector so we
        // don't keep two pumps alive for the same surface.
        self.idle_fork_tx = None;
        // Any turn sees the finished notes already sitting in history, so a
        // wake that was waiting has nothing left to say.
        self.app.wake_pending = false;
        self.app.status.busy = true;
        self.app.status.step = 0;
        self.app.transcript.commit();
        self.app.turn_started = Some(Instant::now());
        self.app.roll_spinner_verb();

        let (agent_tx, mut agent_rx) = mpsc::channel::<AgentEvent>(256);
        // Keep a clone so mid-turn `/fork` can stream into the same forwarder
        // the turn uses (panes open while the main turn is still running).
        let turn_events = agent_tx.clone();
        let forward = self.events.sender();
        tokio::spawn(async move {
            while let Some(agent_event) = agent_rx.recv().await {
                if forward.send(Event::Agent(agent_event)).await.is_err() {
                    break;
                }
            }
        });
        // Stash the turn's event sender as the idle_fork_tx so a mid-turn /fork
        // finds it. (When the turn ends, the next `start_turn` or the idle
        // drain path replaces it.)
        self.idle_fork_tx = Some(turn_events);

        // Cloned before the agent moves into the task: Ctrl-C stops the turn
        // through this, and only falls back to aborting the task (which loses
        // the agent) when the turn does not take the hint.
        self.agent_cancel = Some(agent.cancel_handle());
        self.interrupt_at = None;
        self.app.steer = Some(agent.inbox());

        let crate::commands::Preprocessed {
            text: prompt,
            images,
            shell,
        } = prepared;
        // A goal loop arms `expected_goal_prompt` with the exact text of its next
        // turn (kickoff or rework). When that turn is the one starting, flag it so
        // its completion triggers the independent critic, and clear the arm, so a
        // user's own message queued behind it is never mistaken for a goal turn.
        if self.app.expected_goal_prompt.as_deref() == Some(prompt.as_str()) {
            self.app.goal_turn_running = true;
            self.app.expected_goal_prompt = None;
            self.app.count_goal_round();
        }
        // What the completion review will judge this turn against, and what it
        // counts as work. A turn starting on the review's own rework continues the
        // claim already open; anything else is a new request, so the round count
        // starts over.
        self.app.review_effects_mark = agent.effects();
        if shell {
            // The user's own command: nothing for the completion review to judge.
            self.app.review_request = None;
        } else if self.app.expected_review_rework.as_deref() == Some(prompt.as_str()) {
            self.app.expected_review_rework = None;
        } else {
            self.app.review_request = Some(prompt.clone());
            self.app.review_rounds = 0;
        }
        self.agent_task = Some(tokio::spawn(async move {
            let fallback = agent_tx.clone();
            // The turn runs inside `catch_unwind` because the alternative is the
            // session ending on its feet. `Done` is what clears `App::status.busy`,
            // returns the agent to its slot, and drains the queued messages; a
            // turn task that unwinds sends no `Done`, so the spinner spins
            // forever, every subsequent Enter queues a message that will never be
            // sent, and the only way out is Ctrl-C twice. Nothing on screen says
            // any of that happened. Catching it here turns the same crash into an
            // error line, a stopped turn, and a working prompt.
            //
            // The agent is handed back afterwards rather than rebuilt. It is an
            // owned value whose future was dropped mid-poll, so its conversation
            // may be a message short of tidy, but the history it holds is the
            // session's, the tool registry and MCP connections behind it are live,
            // and throwing all of that away to re-read the session file is a
            // strictly worse answer to "the renderer for one tool result had a
            // bug".
            let turn = async {
                if shell {
                    agent.run_shell(&prompt, agent_tx).await
                } else {
                    agent.run_turn_with_images(&prompt, images, agent_tx).await
                }
            };
            let outcome = std::panic::AssertUnwindSafe(turn).catch_unwind().await;
            // run_turn ends with its own Done, failed or not. A panic sends
            // nothing, so make sure the UI unblocks.
            if let Some(message) = turn_failure(outcome) {
                let _ = fallback.send(AgentEvent::Error(message)).await;
                let _ = fallback
                    .send(AgentEvent::Done {
                        reason: DoneReason::Stopped,
                    })
                    .await;
            }
            agent
        }));
        true
    }

    /// If the agent is idle and a user prompt is waiting, start it. One message
    /// per call so the turn's Done comes back around and drains the rest.
    fn drain_message_queue(&mut self) {
        if self.app.status.busy || self.app.rebuilding.is_some() || self.agent_slot.is_none() {
            return;
        }
        let Some(prepared) = self.app.pop_queued_message() else {
            return;
        };
        let remaining = self.app.message_queue.len();
        if self.start_turn(prepared) && remaining > 0 {
            self.app.notice(format!(
                "sending queued message ({remaining} still waiting)"
            ));
        }
    }

    /// Background work finished while the agent sat idle: its notes are in
    /// history, but nothing reads them until a turn runs. Start one, the way a
    /// finished task in Claude Code comes back to the model on its own. A
    /// prompt the user queued goes first and sees the same notes.
    fn drain_wake(&mut self) {
        if self.app.status.busy
            || self.app.rebuilding.is_some()
            || self.agent_slot.is_none()
            || !self.app.message_queue.is_empty()
            || !self.app.can_wake()
        {
            return;
        }
        self.app.wake_pending = false;
        self.start_turn(crate::commands::Preprocessed::text_only(super::WAKE_PROMPT));
    }

    /// Ensure a collector is pumping `AgentEvent`s into the main event loop while
    /// no turn is running (or as a sibling of a running turn's forwarder). Returns
    /// a sender the fork can stream into.
    fn ensure_idle_fork_tx(&mut self) -> mpsc::Sender<AgentEvent> {
        if let Some(tx) = self.idle_fork_tx.as_ref()
            && !tx.is_closed()
        {
            return tx.clone();
        }
        let (tx, mut rx) = mpsc::channel::<AgentEvent>(256);
        let forward = self.events.sender();
        tokio::spawn(async move {
            while let Some(agent_event) = rx.recv().await {
                if forward.send(Event::Agent(agent_event)).await.is_err() {
                    break;
                }
            }
        });
        self.idle_fork_tx = Some(tx.clone());
        tx
    }

    /// Dispatch the slash commands the agent queued via `run_command`, in order,
    /// now that the turn has ended and the agent is back in its slot. A command
    /// that starts a background rebuild (e.g. `/model`) empties the slot; draining
    /// stops there and leaves the rest queued, so the `AgentRebuilt` handler drains
    /// them once the agent returns. Called both after a turn completes and after a
    /// rebuild restores the slot, so no queued command is silently dropped.
    async fn drain_agent_commands(&mut self) {
        while self.agent_slot.is_some() && !self.app.pending_agent_commands.is_empty() {
            let line = self.app.pending_agent_commands.remove(0);
            let Some(Ok(command)) = SlashCommand::parse(&line) else {
                continue;
            };
            // The critic judges the goal the user set. A builder that could swap
            // it mid-loop could pass by asking for less.
            if self.app.active_goal.is_some() && matches!(command, SlashCommand::Goal(Some(_))) {
                self.app.notice(
                    "refused the agent's `/goal`: a goal loop is running on the user's goal",
                );
                continue;
            }
            self.commands().run(command).await;
        }
    }

    /// A background rebuild finished: put the agent back in its slot.
    async fn agent_rebuilt(&mut self, rebuild: AgentRebuild) {
        self.app.rebuilding = None;
        let was_compacting = self.app.compacting;
        let restored_agent = rebuild.agent.is_some();
        self.app.compacting = false;
        if let Some(model) = rebuild.model.clone() {
            if rebuild.pin_model {
                // `/model` and the picker are a choice, so the provider
                // stops following the newest flagship until the next one.
                self.app.config.pin_active_model(&model);
                if let Err(err) = self.app.save_config() {
                    self.app
                        .notice(format!("could not save the model choice: {err:#}"));
                }
            } else {
                self.app.config.model = model.clone();
            }
            self.app.status.model = model;
            self.app.status.served_by = None;
        }
        if let Some(mut agent) = rebuild.agent {
            // A rebuilt agent starts with plan mode off; restore the
            // session's setting.
            if self.app.plan_mode {
                agent.set_plan_mode(true);
            }
            self.app.keep_asking(&agent);
            restore_ultra(&self.app, &mut agent);
            // A rebuild brings a fresh tool context, so the old registry
            // handle is dead, re-point the rail at the live one.
            self.app.subagents = Some(agent.subagent_registry());
            self.app.context_window = Some(agent.context_window());
            // After /compact the history shrank: refresh the context
            // meter to the post-compact estimate (last_prompt was cleared
            // so context_tokens() falls back to a char/4 estimate of the
            // remaining history) instead of leaving the pre-compact size.
            if was_compacting {
                self.app.status.context_tokens = agent.context_tokens();
            }
            // Fresh agent owns the conversation again; any mid-turn
            // snapshot is stale.
            self.side_question_snapshot = Some(agent.side_question_context());
            self.fork_snapshot = Some(agent.fork_context());
            self.agent_slot = Some(agent);
        }
        // A cancelled pass changed nothing, so its own words stand.
        let cancelled = self
            .agent_slot
            .as_ref()
            .is_some_and(|agent| agent.cancel_handle().is_cancelled());
        if was_compacting && restored_agent && !cancelled && self.app.compact_before > 0 {
            let after = self.app.status.context_tokens;
            self.app.notice(format!(
                "compacted {} → {}",
                crate::tui::ui::fmt_tokens(self.app.compact_before),
                crate::tui::ui::fmt_tokens(after),
            ));
        } else {
            self.app.notice(rebuild.notice);
        }
        // An empty agent slot is invisible: the composer still accepts
        // text, `drain_message_queue` still declines to start a turn, and
        // the session is over without ever saying so. Try again from the
        // session file, and when that stops working say plainly what the
        // state is instead of retrying into the void.
        match rebuild_recovery(self.agent_slot.is_some(), self.failed_rebuilds + 1) {
            RebuildRecovery::Idle => self.failed_rebuilds = 0,
            RebuildRecovery::Retry => {
                self.failed_rebuilds += 1;
                spawn_session_rebuild(
                    &mut self.app,
                    &self.client,
                    &self.skills,
                    &self.project_root,
                    &self.manager,
                    self.events.sender(),
                    "agent restored",
                );
            }
            RebuildRecovery::GiveUp => {
                self.failed_rebuilds += 1;
                self.app.notice(
                    "error: the agent could not be rebuilt; this session cannot run \
                     another turn; /quit and relaunch",
                );
            }
        }
        // A `/model` in the queue triggered this rebuild and deferred the
        // rest of the queued commands; drain them now the agent is back.
        self.drain_agent_commands().await;
        // Then any user prompts that were typed mid-turn.
        self.drain_message_queue();
    }

    /// The independent goal critic returned its verdict on a stopped turn.
    /// `ACHIEVED` ends the loop; `NOT ACHIEVED` queues a turn carrying the
    /// critic's feedback.
    fn goal_critiqued(
        &mut self,
        epoch: u64,
        ran: bool,
        verdict: crate::agent::critic::GoalVerdict,
    ) {
        use crate::agent::critic;
        // The user stopped or replaced the loop while the critic was out.
        if epoch != self.app.goal_epoch {
            return;
        }
        self.app.goal_inflight = false;
        self.app.goal_critic = None;
        self.app.goal_critic_failures = if ran {
            0
        } else {
            self.app.goal_critic_failures.saturating_add(1)
        };
        if let Some(goal) = self.app.active_goal.clone() {
            self.app.note_critique(&verdict.summary());
            match critic::plan_after_critique(
                &goal,
                &verdict,
                self.app.goal_idle_turns,
                self.app.goal_critic_failures,
            ) {
                critic::GoalOutcome::Achieved => self.app.finish_goal_loop(),
                critic::GoalOutcome::Rework(prompt) => self.app.queue_goal_turn(prompt),
                critic::GoalOutcome::Stop(why) => self.app.stop_goal_loop(&why),
            }
        }
    }

    /// The completion review came back: accept the claim or queue the rework.
    fn completion_reviewed(&mut self, verdict: crate::agent::critic::ReviewVerdict) {
        self.app.review_inflight = false;
        // Cleared, resumed or rewound since the review started.
        if self.app.review_request.is_none() {
            return;
        }
        match crate::agent::critic::plan_after_review(
            crate::agent::critic::Claim::Finished(
                self.app.review_request.as_deref().unwrap_or_default(),
            ),
            &verdict,
            self.app.review_rounds,
        ) {
            crate::agent::critic::ReviewAction::Accept => {
                // Either it passed, or the rework round is spent and the
                // claim stands. Both were announced by the notice the
                // review itself sent; nothing to add.
            }
            crate::agent::critic::ReviewAction::Rework(prompt) => {
                self.app.expected_review_rework = Some(prompt.clone());
                self.app.queue_prompt_turn(prompt);
            }
        }
    }

    /// The background MCP connect finished: merge the servers' tools into the
    /// live agent's registry, or later if a turn has the agent.
    async fn mcp_connected(&mut self, connected: usize, configured: usize, extensions: usize) {
        self.app.mcp_connecting = false;
        // Some configured servers came up but not all: surface the shortfall
        // as an `error:`-prefixed notice (bold/white, counts as conversation)
        // the actionable counterpart to the silent success path.
        if connected < configured {
            self.app.notice(format!(
                "error: {} of {configured} MCP servers failed to connect (see logs)",
                configured - connected
            ));
        }
        if connected > 0 || extensions > 0 {
            if self.agent_slot.is_some() {
                self.commands().merge_mcp_registry().await;
            } else {
                self.app.mcp_merge_pending = true;
            }
        }
    }

    /// A pi extension's message, dialog or notice for the person.
    fn pi(&mut self, item: crate::ext::pi::ext::ToUser) {
        match item {
            crate::ext::pi::ext::ToUser::Message(message) => self.app.queue_prompt_turn(message),
            crate::ext::pi::ext::ToUser::Ask(questions, gate) => {
                self.app
                    .handle_agent_event(AgentEvent::Interview { questions, gate });
            }
            crate::ext::pi::ext::ToUser::Notice(text) => self.app.notice(text),
        }
    }

    /// What a keystroke or click asked for.
    async fn act(&mut self, action: AppAction, terminal: &mut Tui) {
        match action {
            AppAction::Submit(prepared) => {
                if !self.start_turn(prepared) {
                    self.app
                        .notice("the agent is busy: wait for the current turn to finish");
                }
            }
            AppAction::Command(command) => {
                self.commands().run(command).await;
            }
            AppAction::CycleMode => {
                self.commands().cycle_mode();
            }
            AppAction::Interrupt => {
                // Ask the turn to stop before killing it. The agent checks
                // the cancel flag between stream chunks and between tool
                // calls, and `/ultra`'s pre-phase selects on it, so on the
                // cooperative path every subagent closes its own pane out,
                // the partial answer stays on screen, and the agent comes
                // back through the ordinary Done path with no rebuild at
                // all. The flag cannot shorten a tool call that is already
                // running, though (a 5-minute `cargo build` is 5 minutes),
                // so the abort below takes over after `INTERRUPT_GRACE`.
                if self.agent_task.is_some() {
                    match (&self.agent_cancel, self.interrupt_at) {
                        // Asked already and it has not stopped: the user is
                        // pressing again, so stop waiting for it.
                        (_, Some(_)) => self.interrupt_at = Some(Instant::now()),
                        (Some(cancel), None) => {
                            cancel.cancel();
                            self.interrupt_at = Some(Instant::now() + INTERRUPT_GRACE);
                        }
                        // A turn with no handle cannot be asked, only
                        // killed. (It does not happen, the handle is cloned
                        // wherever the task is spawned, but a Ctrl-C that
                        // did nothing at all would be the worse failure.)
                        (None, None) => self.interrupt_at = Some(Instant::now()),
                    }
                } else if self.app.compacting
                    && let Some(cancel) = &self.agent_cancel
                {
                    // `/compact` holds the agent; the handle ends its summary
                    // call and the agent comes back with its history whole.
                    cancel.cancel();
                }
            }
            AppAction::Background => {
                if let Some(inbox) = &self.app.steer {
                    inbox.urge();
                }
                if let Some(cancel) = &self.agent_cancel {
                    cancel.background();
                }
            }
            AppAction::CopySelection => copy_app_selection(terminal, &mut self.app),
            AppAction::SelectWord { x, y } => pick_then_copy(terminal, &mut self.app, |buf, _| {
                crate::tui::ui::word_selection(buf, x, y)
            }),
            AppAction::SelectLine { y } => pick_then_copy(terminal, &mut self.app, |buf, app| {
                crate::tui::ui::line_selection(buf, y, &app.text_origins.borrow())
            }),
        }
    }

    /// The three things that suspend the TUI for a program that owns the
    /// terminal: the config file in an editor, a `/setup` section, and the
    /// draft in an editor. Each takes the reader off stdin first, so a key the
    /// stream won instead does not land in the composer afterwards.
    async fn run_suspended(&mut self, terminal: &mut Tui) {
        // The `/settings` "Open config file" row.
        if self.app.pending_edit_config {
            self.app.pending_edit_config = false;
            self.events.pause().await;
            edit_config_file(&mut self.app, terminal);
            self.events.resume();
        }
        // A `/setup` row that asked questions on the plain terminal. The
        // config it wrote is live now: the agent is rebuilt on it, the way
        // the provider picker does, not after a restart.
        if let Some(section) = self.app.pending_setup.take() {
            self.events.pause().await;
            let saved = run_setup_suspended(&mut self.app, terminal, section);
            self.events.resume();
            if saved {
                self.commands()
                    .rebuild_active_provider("setup saved; the agent now runs on it".to_string())
                    .await;
            }
        }

        // Ctrl-G: same suspend/restore dance, on the composer draft.
        if self.app.pending_edit_prompt {
            self.app.pending_edit_prompt = false;
            self.events.pause().await;
            edit_prompt_in_editor(&mut self.app, terminal);
            self.events.resume();
        }
    }

    /// `/compact`: take the agent and summarize history off the event loop so
    /// the TUI keeps animating the progress bar. The agent returns via
    /// `Event::AgentRebuilt`, the same path as crash recovery.
    fn start_compact(&mut self) {
        match self.agent_slot.take() {
            Some(mut agent) => {
                self.agent_cancel = Some(agent.cancel_handle());
                self.app.compacting = true;
                self.app.compact_before = self.app.status.context_tokens;
                self.app.compact_done = 0;
                self.app.compact_total = 0;
                // The agent has left its slot, so a panic in the summariser
                // would strand it: no `AgentRebuilt`, no agent, `compacting`
                // lit forever, and every message from then on silently
                // queued. The fallback hands the loop an empty rebuild,
                // which its recovery path turns back into a working agent.
                let progress = self.events.sender();
                spawn_answering(
                    self.events.sender(),
                    Event::AgentRebuilt(Box::new(AgentRebuild {
                        agent: None,
                        model: None,
                        pin_model: false,
                        notice: "compacting crashed: restarting the agent".to_string(),
                    })),
                    async move {
                        // Bounded for the same reason the rebuild is: a
                        // summarisation call that never returns holds the
                        // agent hostage, and there is no key that gets it
                        // back. Chunk counts ride the same channel the
                        // rebuild will, so the bar fills while this task
                        // still holds the agent.
                        let rebuild = match within(
                            "compacting the conversation",
                            COMPACTION_DEADLINE,
                            agent.compact_reporting(&|done, total| {
                                let _ = progress.try_send(Event::CompactProgress { done, total });
                            }),
                        )
                        .await
                        {
                            Ok(outcome) => AgentRebuild {
                                agent: Some(agent),
                                model: None,
                                pin_model: false,
                                notice: outcome.describe(),
                            },
                            // The agent is dropped with the timed-out
                            // future; the loop rebuilds it from the
                            // session, which is where the history it was
                            // compacting lives anyway.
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
            None => self.app.notice("the agent is busy: try again in a moment"),
        }
    }

    /// `/btw`: a one-shot, tool-less completion against a snapshot of the
    /// conversation. Works while a turn holds the agent, from the snapshot
    /// taken when the turn started.
    fn start_btw(&mut self, question: String) {
        let ctx = self
            .agent_slot
            .as_ref()
            .map(|agent| agent.side_question_context())
            .or_else(|| self.side_question_snapshot.clone());
        match ctx {
            Some(ctx) => {
                self.app.btw_inflight = true;
                let notify = self.events.sender();
                // `btw_inflight` gates the next `/btw`; a panic that never
                // sent `BtwFinished` disabled the command for the rest of
                // the session with nothing on screen to explain it.
                spawn_answering(notify.clone(), Event::BtwFinished, async move {
                    let notice = match ctx.ask(&question).await {
                        Ok(answer) => format!("/btw {question}\n{answer}"),
                        Err(err) => format!("/btw failed: {err:#}"),
                    };
                    let _ = notify.send(Event::Notice(notice)).await;
                    Some(Event::BtwFinished)
                });
            }
            None => {
                // No agent in the slot and no mid-turn snapshot, still
                // try a bare context from the idle agent once it's back,
                // but right now there's nothing to ask against.
                self.app.notice(
                    "no conversation context for /btw yet: wait for the agent to finish rebuilding",
                );
            }
        }
    }

    /// `/fork`: detach a side quest that inherits the full conversation. Its
    /// progress streams into the loop through a collector that outlives turns.
    fn start_fork(&mut self, task: String) {
        let ctx = self
            .agent_slot
            .as_ref()
            .map(|agent| agent.fork_context())
            .or_else(|| self.fork_snapshot.clone());
        match ctx {
            Some(ctx) => {
                // Prefer the live turn's forwarder when one is up; otherwise
                // ensure an idle collector so panes still open between turns.
                let progress = self.ensure_idle_fork_tx();
                let notify = self.events.sender();
                tokio::spawn(async move {
                    match ctx.spawn(&task, Some(progress)).await {
                        Ok(id) => {
                            let _ = notify
                                .send(Event::Notice(format!("fork #{id} started: {task}")))
                                .await;
                        }
                        Err(err) => {
                            let _ = notify
                                .send(Event::Notice(format!("/fork failed: {err:#}")))
                                .await;
                        }
                    }
                });
            }
            None => {
                self.app.notice(
                    "no conversation context for /fork yet: wait for the agent to finish rebuilding",
                );
            }
        }
    }

    /// Between turns, report the background tasks and subagents (forks
    /// included) that finished while the agent was idle, so their reports land
    /// in history without waiting for the next message.
    fn collect_finished(&mut self) {
        if self.agent_task.is_some() {
            return;
        }
        let Some(agent) = self.agent_slot.as_mut() else {
            return;
        };
        let notifications = agent.drain_finished_notifications();
        if !notifications.is_empty() && self.app.config.background_wake.unwrap_or(true) {
            self.app.wake_pending = true;
        }
        for notification in notifications {
            match notification {
                FinishedNotification::Task(task) => {
                    self.app.handle_agent_event(AgentEvent::TaskFinished {
                        id: task.id,
                        command: task.command,
                        status: task.status,
                    });
                }
                FinishedNotification::Subagent(task) => {
                    self.app.handle_agent_event(AgentEvent::SubagentFinished {
                        id: task.id,
                        name: task.name,
                        task: task.task,
                        completed: task.completed,
                        output: task.output,
                    });
                }
            }
        }
        // The chip counts start and finish events, which miss work the agent
        // lost (a rebuild drops its tasks) or never announced. Idle, the
        // registry itself is the answer.
        self.app.status.background_tasks = agent.running_tasks();
        self.app.status.background_subagents = agent.running_subagents();
        // Keep the mid-turn snapshots current after any history injection.
        self.fork_snapshot = Some(agent.fork_context());
        self.side_question_snapshot = Some(agent.side_question_context());
    }

    /// The turn ended: take the agent back from its task, then start whatever
    /// follows it (the goal critic, the completion review, a deferred MCP merge),
    /// or rebuild when the task died with the agent.
    async fn finish_turn(&mut self, done_reason: Option<DoneReason>) {
        let Some(handle) = self.agent_task.take() else {
            return;
        };
        // What the turn ended too soon to read is sent as the next one.
        if let Some(inbox) = self.app.steer.take() {
            for text in inbox.take_user().into_iter().rev() {
                self.app
                    .message_queue
                    .push_front(crate::commands::Preprocessed::text_only(text));
            }
        }
        // Whatever ended it, a finished turn, or a cooperative interrupt
        // that landed, this turn is no longer interruptible.
        self.agent_cancel = None;
        self.interrupt_at = None;
        match handle.await {
            Ok(agent) => {
                // Latest history is back in the slot; refresh the
                // mid-turn snapshots so a follow-up `/btw` or `/fork` sees it.
                self.side_question_snapshot = Some(agent.side_question_context());
                self.fork_snapshot = Some(agent.fork_context());
                // A goal turn just finished. Every time the builder stops,
                // a fresh critic examines the work off the event loop (a
                // model call must not freeze the TUI) and reports back via
                // `Event::GoalCritiqued`. The critic, not the builder's
                // say-so, decides whether the goal is met.
                let was_goal_turn = self.app.goal_turn_running;
                if self.app.goal_turn_running && !self.app.goal_inflight {
                    self.app.goal_turn_running = false;
                    if let Some(goal) = self.app.active_goal.clone() {
                        use crate::agent::critic;
                        let did_work = agent.effects() > self.app.review_effects_mark;
                        self.app.goal_idle_turns = if did_work {
                            0
                        } else {
                            self.app.goal_idle_turns.saturating_add(1)
                        };
                        match critic::plan_after_goal_turn(
                            &goal,
                            done_reason.unwrap_or(DoneReason::Stopped),
                            self.app.goal_idle_turns,
                        ) {
                            critic::GoalStep::Continue(prompt) => self.app.queue_goal_turn(prompt),
                            critic::GoalStep::Stop(why) => self.app.stop_goal_loop(&why),
                            critic::GoalStep::Critique => {
                                spawn_goal_critic(&mut self.app, &agent, goal, &self.events);
                            }
                        }
                    }
                }
                // Off in the TUI unless asked for: the user is reading
                // the claim as it arrives and can say so themselves, and
                // an extra model call per turn is their time and their
                // money. `completion_review = true` turns it on, and then
                // it works exactly as it does headless. A goal turn is the
                // goal loop's to judge, never both.
                if !was_goal_turn {
                    maybe_review_completion(&mut self.app, &agent, &self.events);
                }
                self.agent_slot = Some(agent);
                // The provider just served a turn, so any earlier health
                // warning was transient, drop it so it self-heals.
                self.app.provider_health_error = None;
                // MCP finished connecting mid-turn: merge its tools now that
                // the agent is back in its slot.
                if self.app.mcp_merge_pending {
                    self.app.mcp_merge_pending = false;
                    self.commands().merge_mcp_registry().await;
                }
            }
            Err(err) => {
                // The turn task was aborted, or died somewhere the
                // `catch_unwind` in `start_turn` could not reach, and
                // took the agent with it, and with it every subagent loop
                // that would have closed its own pane. The queued messages
                // are left alone: they are the user's, they were typed
                // before any of this, and the rebuild below will run them.
                self.app.notice(format!("agent task crashed: {err}"));
                self.app.end_turn_abruptly("the turn crashed");
                if self.app.goal_turn_running {
                    self.app.stop_goal_loop("the turn crashed");
                }
                spawn_session_rebuild(
                    &mut self.app,
                    &self.client,
                    &self.skills,
                    &self.project_root,
                    &self.manager,
                    self.events.sender(),
                    "agent restarted from the last session",
                );
            }
        }
    }

    /// The interrupt the user asked for did not land: the turn is parked where
    /// the cancel flag is not checked (inside a long tool call, in practice).
    /// Kill the task. That costs the agent, which moved into the task, so
    /// rebuild from the session, the same path as crash recovery. Runs after
    /// [`Self::finish_turn`], so a turn that stopped in time is already gone.
    fn enforce_interrupt(&mut self) {
        let Some(deadline) = self.interrupt_at else {
            return;
        };
        if Instant::now() < deadline {
            return;
        }
        let Some(handle) = self.agent_task.take() else {
            return;
        };
        self.interrupt_at = None;
        self.agent_cancel = None;
        handle.abort();
        self.app.steer = None;
        // Aborting drops every subagent loop the turn had in flight
        // mid-poll and whatever `execute` was parked on, so none of them
        // will ever close its own pane or announce that its console
        // closed. `end_turn_abruptly` is what takes all of that back.
        self.app.end_turn_abruptly("interrupted");
        // Queued prompts belong to the interrupted conversation flow,
        // drop them so the rebuild doesn't auto-start a turn the user may
        // no longer want.
        self.app.message_queue.clear();
        // Interrupting a goal turn stops the whole critic-gated loop; the
        // dropped rework and the arm go with the queue.
        self.app.stop_goal_loop("the turn was interrupted");
        // Same for a review's rework: the turn it was going to fix is gone.
        self.app.expected_review_rework = None;
        self.app.review_request = None;
        self.app.notice("interrupted");
        spawn_session_rebuild(
            &mut self.app,
            &self.client,
            &self.skills,
            &self.project_root,
            &self.manager,
            self.events.sender(),
            "ready",
        );
    }
}

/// How [`run_tui`] ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TuiExit {
    /// Exit the process with this code.
    Quit(i32),
    /// `/ui` picked a full look. Start it now that the terminal is back, on
    /// this conversation when the agent was not mid-turn.
    Look(crate::tui::skin::Skin, Option<Handoff>),
}

/// Start the goal critic on the turn that just stopped.
///
/// Runs off the event loop, and bounded, because the loop waits on its answer.
/// A critic that cannot produce one comes back as `ran: false` and a
/// `NotAchieved`: nothing was verified, so nothing is signed off.
fn spawn_goal_critic(app: &mut App, agent: &Agent, goal: String, events: &EventLoop) {
    use crate::agent::critic;

    app.goal_inflight = true;
    app.notice("the agent stopped: an independent critic is examining the goal");
    let ctx = agent.critique_context(None);
    let notify = events.sender();
    let epoch = app.goal_epoch;
    let task = spawn_answering(
        notify.clone(),
        Event::GoalCritiqued {
            epoch,
            ran: false,
            verdict: critic::GoalVerdict::NotAchieved(
                "the goal critic crashed before it could check anything; verify the work \
                 yourself and stop again"
                    .to_string(),
            ),
        },
        async move {
            let review = ctx.critique(critic::Claim::Finished(&goal));
            let outcome = tokio::time::timeout(critic::GOAL_CRITIC_TIMEOUT, review).await;
            let (ran, verdict) = match outcome {
                Ok(Ok(verdict)) => (true, verdict),
                Ok(Err(err)) => (
                    false,
                    critic::GoalVerdict::NotAchieved(format!(
                        "the goal critic could not run ({err:#}); verify the work yourself \
                         and stop again"
                    )),
                ),
                Err(_) => (
                    false,
                    critic::GoalVerdict::NotAchieved(
                        "the goal critic timed out; verify the work yourself and stop again"
                            .to_string(),
                    ),
                ),
            };
            let _ = notify
                .send(Event::Notice(format!("goal critic: {}", verdict.summary())))
                .await;
            Some(Event::GoalCritiqued {
                epoch,
                ran,
                verdict,
            })
        },
    );
    app.goal_critic = Some(task.abort_handle());
}

/// Start a completion review of the turn that just finished, when one is due.
///
/// Runs off the event loop, because a model call must not freeze the TUI: the
/// verdict comes back as [`Event::CompletionReviewed`]. A reviewer that panics
/// releases the latch with a `Pass`, which is the same standing a run with no
/// review has. Nothing about the work is known either way at that point, and
/// throwing away a turn over a second model call that fell over trades one
/// wrong answer for another.
fn maybe_review_completion(app: &mut App, agent: &Agent, events: &EventLoop) {
    use crate::agent::critic;

    let enabled = critic::review_enabled(app.config.completion_review, true);
    let Some(request) = app.review_request.clone() else {
        return;
    };
    // One judge per finished turn. A goal turn already has the critic looking
    // at it, and two independent verifiers over the same turn is the stacking
    // this design is built to avoid.
    if !enabled
        && !app.goal_inflight
        && critic::plan_self_check(
            app.config.self_check,
            agent.effects().saturating_sub(app.review_effects_mark),
            app.review_rounds,
            app.turn_took.as_secs(),
        )
    {
        app.review_rounds = app.review_rounds.saturating_add(1);
        let prompt = critic::SELF_CHECK_PROMPT.to_string();
        app.expected_review_rework = Some(prompt.clone());
        app.queue_prompt_turn(prompt);
        return;
    }
    if app.review_inflight
        || app.goal_inflight
        || critic::plan_review(
            enabled,
            &critic::last_reply(agent.history()).unwrap_or_default(),
            agent.effects().saturating_sub(app.review_effects_mark),
            app.review_rounds,
            None,
            agent.ends_checked(),
        )
        .is_err()
    {
        return;
    }
    app.review_rounds = app.review_rounds.saturating_add(1);
    app.review_inflight = true;
    let ctx = agent.critique_context(None);
    let notify = events.sender();
    spawn_answering(
        notify.clone(),
        Event::CompletionReviewed(critic::ReviewVerdict::Pass),
        async move {
            let verdict = match ctx.review(critic::Claim::Finished(&request), None).await {
                Ok(verdict) => verdict,
                Err(err) => {
                    let _ = notify
                        .send(Event::Notice(format!(
                            "completion review could not run ({err:#}); the claim was not checked"
                        )))
                        .await;
                    return Some(Event::CompletionReviewed(critic::ReviewVerdict::Pass));
                }
            };
            let _ = notify
                .send(Event::Notice(format!(
                    "completion review: {}",
                    verdict.summary()
                )))
                .await;
            Some(Event::CompletionReviewed(verdict))
        },
    );
}

/// Re-render and copy the cells under `app.selection`. After a completed
/// `Terminal::draw` the swapped-in current buffer is reset, so this has to
/// read from the fresh frame, not `current_buffer_mut`. The highlight stays
/// until the next keystroke / click / scroll.
fn copy_app_selection(terminal: &mut Tui, app: &mut App) {
    if let Some(selection) = app.selection {
        let mut text = String::new();
        let drawn = present(terminal, |frame| {
            crate::tui::ui::draw(frame, app);
            text = super::link::expand(&crate::tui::ui::selection_text(
                frame.buffer_mut(),
                &selection,
                &app.text_origins.borrow(),
            ));
        });
        if let Err(err) = drawn {
            app.notice(format!("could not read the selection: {err}"));
            app.selection = None;
        } else if text.is_empty() {
            app.selection = None;
        } else {
            match copy_to_clipboard(&text) {
                Ok(notice) => {
                    app.copied = Some((text.chars().count(), Instant::now()));
                    if let Some(notice) = notice {
                        app.notice(notice);
                    }
                }
                Err(err) => {
                    app.notice(format!("could not copy selection: {err:#}"));
                }
            }
        }
    }
}

fn pick_then_copy(
    terminal: &mut Tui,
    app: &mut App,
    pick: impl FnOnce(&ratatui::buffer::Buffer, &App) -> Option<super::picker::Selection>,
) {
    let mut sel = None;
    match present(terminal, |frame| {
        crate::tui::ui::draw(frame, app);
        sel = pick(frame.buffer_mut(), app);
    }) {
        Err(err) => {
            app.notice(format!("could not read the selection: {err}"));
            app.selection = None;
        }
        Ok(_) => {
            app.selection = sel;
            copy_app_selection(terminal, app);
        }
    }
}

/// `saved ~/.wizard/config.toml · /setup changes it`: the card's line after
/// a first run.
fn first_run_line() -> String {
    let path = Config::path()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| "~/.wizard/config.toml".to_string());
    let home = crate::platform::paths::home_dir().map(|home| home.display().to_string());
    format!(
        "saved {} · /setup changes it",
        tilde(&path, home.as_deref())
    )
}

/// `path` with a leading `home` written as `~`. Only a whole component
/// counts: `/home/ted` is not a prefix of `/home/teddy/.wizard`.
fn tilde(path: &str, home: Option<&str>) -> String {
    match home {
        Some(home) => match path.strip_prefix(home) {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("~{rest}"),
            _ => path.to_string(),
        },
        None => path.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::tilde;

    #[test]
    fn tilde_only_replaces_a_whole_home_component() {
        assert_eq!(
            tilde("/home/teddy/.wizard/config.toml", Some("/home/teddy")),
            "~/.wizard/config.toml"
        );
        assert_eq!(
            tilde("/home/teddy/.wizard/config.toml", Some("/home/ted")),
            "/home/teddy/.wizard/config.toml"
        );
        assert_eq!(tilde("/home/teddy", Some("/home/teddy")), "~");
        assert_eq!(tilde("/etc/wizard.toml", None), "/etc/wizard.toml");
    }
}

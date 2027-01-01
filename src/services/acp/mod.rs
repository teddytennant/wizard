//! ACP (Agent Client Protocol) server: lets editors that speak ACP, Zed,
//! Neovim (CodeCompanion/avante), Emacs, embed Wizard as their agent over
//! stdio. `wizard acp` runs the server; the editor drives it with JSON-RPC.
//!
//! This is the inverse of the TUI and the window: the same agent core
//! ([`crate::agent`]), but the surface is an editor on the other end of a pipe
//! instead of a terminal. Each ACP `session/new` builds a headless agent for
//! the requested cwd; each `session/prompt` runs one turn and streams the
//! agent's events back as `session/update` notifications; `session/cancel`
//! interrupts it. `session/list` pages through the saved sessions for a
//! project, and `session/load` reopens one from `~/.wizard/sessions` by id,
//! replays its transcript as updates, and continues it, so an editor's thread
//! history reaches every Wizard conversation, from any surface, and a client
//! that restarted this process picks the conversation up where it left off.
//! Every session advertises `model`, `thought_level`, and `search_backend` config
//! options, plus `permission_mode` while permissions are on (setting it turns them on), and
//! `session/set_config_option` changes them for that session alone; see
//! [`models`]. It also advertises the slash commands this surface
//! runs, and a prompt that is one is dispatched rather than sent to the model;
//! see [`command`].
//!
//! Two extensions, both off unless the client uses them. A client that asks
//! is told about subagent runs; see [`subagents`]. And the notification
//! [`STEER_METHOD`] (`{"sessionId", "text"}`) hands the running turn something
//! the user typed: the agent reads it at the top of its next step, without
//! stopping what is running, and it comes back as a `user_message_chunk` at
//! the point it was read. A turn that ends first runs it as one more turn
//! inside the same `session/prompt`. [`BACKGROUND_METHOD`] (`{"sessionId"}`) moves the foreground
//! commands the turn is waiting on to background tasks.
//!
//! ACP 2.0's request handlers run inside the connection's dispatch loop, so a
//! long `session/prompt` is spawned off the loop (see [`ConnectionTo::spawn`])
//! so `session/cancel` can still be delivered mid-turn. Wizard runs tools
//! without a per-action approval gate unless the mode asks for one. A finished
//! plan (`exit_plan` in plan mode) and a gated tool call go to the client as
//! `session/request_permission`. It advertises no client-side capabilities and
//! does its own file and shell I/O.
//!
//! # As a plugin
//!
//! `wizard acp` calls [`run`].

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use agent_client_protocol::schema::v1::{
    AgentCapabilities, AuthenticateRequest, AuthenticateResponse, AvailableCommandsUpdate,
    CancelNotification, ConfigOptionUpdate, ContentBlock, ContentChunk, Implementation,
    InitializeRequest, InitializeResponse, ListSessionsRequest, ListSessionsResponse,
    LoadSessionRequest, LoadSessionResponse, Meta, NewSessionRequest, NewSessionResponse,
    PermissionOption, PermissionOptionKind, Plan, PlanEntry, PlanEntryPriority, PlanEntryStatus,
    PromptRequest, PromptResponse, RequestPermissionOutcome, RequestPermissionRequest,
    SessionCapabilities, SessionConfigOption, SessionId, SessionInfo, SessionInfoUpdate,
    SessionListCapabilities, SessionNotification, SessionUpdate, SetSessionConfigOptionRequest,
    SetSessionConfigOptionResponse, StopReason, ToolCall, ToolCallContent, ToolCallId,
    ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields, ToolKind,
};
use agent_client_protocol::{
    self as acp, Agent as AcpRole, Client, ConnectionTo, Responder, Stdio, UntypedMessage,
};
use anyhow::{Context, Result};
use serde_json::Value;
use tokio::sync::{Mutex, OnceCell, mpsc, watch};

use crate::agent::session::{self, Session};
use crate::agent::{
    self, Agent, AgentEvent, AgentView, CancelHandle, DoneReason, InterviewGate, InterviewQuestion,
    PermissionAnswer, PermissionGate, PlanGate, PlanVerdict,
};
use crate::config::Config;
use crate::config::defaults::DefaultPick;
use crate::ext::kernel::{Capability, Ctx, Plugin, PluginManifest};
use crate::ext::mcp::McpManager;
use crate::llm::{self, ChatMessage, Role};
use crate::tools::CommandDispatch;
use crate::tools::compat::alias::{presented_args, presented_name, presented_output};
use crate::tools::subagent_tasks::{FROM_USER, Inbox};
use crate::tools::tasks::TaskRegistry;

mod auth;
mod command;
mod models;
mod subagents;

use crate::agent::permissions::PermissionMode;
use crate::tui::skin::handoff::Handoff;
use models::{Catalog, Selection};

/// Drop the cached model lists of the providers named, so the next
/// `/model` asks them again: after `claude update`, say, which can bring new
/// models.
pub fn forget_cached_models(names: &[String]) {
    let mut catalog = Catalog::load();
    let mut changed = false;
    for name in names {
        changed |= catalog.forget(name);
    }
    if changed && let Err(err) = catalog.save() {
        tracing::warn!("could not save the model catalog: {err:#}");
    }
}

/// Cap on a tool result's text streamed to the editor, so a huge file read or
/// command output does not flood the transcript.
const TOOL_OUTPUT_CAP: usize = 8_192;

/// The longest leaving waits for what the sessions run to end. Under the 5 seconds the
/// looks give `wizard acp` before they kill it.
const STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// How long a sign-in waits for the new provider's model list.
const CATALOG_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// How long a `session/new` waits for a first-ever model listing before
/// answering with what has arrived; the rest follows as an update.
const FIRST_LIST_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

/// Sessions per `session/list` page.
const SESSION_LIST_PAGE: usize = 50;

/// Cap on a listed session's title (its first prompt), in characters.
const SESSION_TITLE_CHARS: usize = 100;

/// Serve the ACP protocol over stdio until the client closes the pipe.
pub async fn run(config: Config) -> Result<()> {
    // No Node until a session is prompted; see `run_prompt`.
    crate::ext::pi::ext::defer();
    // The model catalog is read from disk now and refreshed off the request
    // path when a provider was never listed or its list has gone stale.
    let catalog = Catalog::load();
    let refresh_due = catalog.needs_refresh(&config, models::now_secs());
    let (catalog_done, catalog_ready) = watch::channel(!refresh_due);

    let state = Arc::new(State {
        config: std::sync::RwLock::new(Arc::new(config)),
        handoff: std::sync::Mutex::new(Handoff::from_env()),
        sign_in: std::sync::Mutex::new(None),
        setting: Arc::new(Mutex::new(())),
        loading: std::sync::Mutex::new(None),
        mcp: OnceCell::new(),
        sessions: Mutex::new(HashMap::new()),
        next_call_id: Arc::new(AtomicU64::new(0)),
        catalog: std::sync::Mutex::new(catalog),
        catalog_ready,
        connection: std::sync::Mutex::new(None),
        answer_unknown: std::sync::atomic::AtomicBool::new(false),
        signs_in: std::sync::atomic::AtomicBool::new(false),
        subagent_rows: std::sync::atomic::AtomicBool::new(false),
        questions: std::sync::atomic::AtomicBool::new(false),
        told_config_problems: std::sync::atomic::AtomicBool::new(false),
        task_news: std::sync::atomic::AtomicBool::new(false),
        task_rows: std::sync::atomic::AtomicBool::new(false),
        ui_asked: Arc::default(),
        prompting: std::sync::Mutex::new(None),
    });
    if refresh_due {
        // Each provider's list goes in as it arrives, and every open session
        // hears about it, so one slow or dead provider holds up nobody else.
        let state = Arc::clone(&state);
        tokio::spawn(async move {
            use futures_util::StreamExt;
            let config = state.config();
            let mut pending: futures_util::stream::FuturesUnordered<_> = models::providers(&config)
                .into_iter()
                .map(|provider| async move {
                    let listed = models::fetch(&provider).await;
                    (provider, listed)
                })
                .collect();
            while let Some((provider, listed)) = pending.next().await {
                if let Some(listed) = listed {
                    state
                        .catalog()
                        .record(&provider, listed, models::now_secs());
                    state.tell_sessions().await;
                }
            }
            let catalog = {
                let mut catalog = state.catalog();
                catalog.retain_configured(&config);
                catalog.clone()
            };
            if let Err(err) = catalog.save() {
                tracing::debug!("acp: could not cache the model catalog: {err:#}");
            }
            let _ = catalog_done.send(true);
        });
    }

    let new_session_state = Arc::clone(&state);
    let load_session_state = Arc::clone(&state);
    let config_state = Arc::clone(&state);
    let prompt_state = Arc::clone(&state);
    let cancel_state = Arc::clone(&state);
    let steer_state = Arc::clone(&state);
    let exit_state = Arc::clone(&state);
    let auth_state = Arc::clone(&state);
    let init_state = Arc::clone(&state);

    let serve = AcpRole
        .builder()
        .name("wizard")
        .on_receive_request(
            async move |args: InitializeRequest, responder: Responder<InitializeResponse>, _cx| {
                let wizard = args.meta.as_ref().and_then(|meta| meta.get("wizard"));
                let asked = |key: &str| {
                    wizard
                        .and_then(|wizard| wizard.get(key))
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                };
                init_state
                    .answer_unknown
                    .store(asked("unknownCommands"), Ordering::Relaxed);
                init_state
                    .signs_in
                    .store(asked("signIn"), Ordering::Relaxed);
                init_state
                    .subagent_rows
                    .store(asked("subagents"), Ordering::Relaxed);
                init_state
                    .task_news
                    .store(asked("tasks"), Ordering::Relaxed);
                init_state
                    .task_rows
                    .store(asked("taskRows"), Ordering::Relaxed);
                if asked("questions") && !init_state.questions.swap(true, Ordering::Relaxed) {
                    listen_to_extensions(Arc::clone(&init_state));
                }
                // Echo the client's protocol version; advertise Wizard with
                // text prompts, the sign-ins `auth` can run, no client-side
                // fs/terminal needed (Wizard does its own I/O), `session/load`,
                // and `session/list`.
                let capabilities = AgentCapabilities::new()
                    .load_session(true)
                    .session_capabilities(
                        SessionCapabilities::new().list(SessionListCapabilities::new()),
                    );
                responder.respond(
                    InitializeResponse::new(args.protocol_version)
                        .agent_capabilities(capabilities)
                        .auth_methods(auth::methods())
                        .agent_info(
                            Implementation::new("wizard", env!("CARGO_PKG_VERSION"))
                                .title("Wizard"),
                        ),
                )
            },
            acp::on_receive_request!(),
        )
        .on_receive_request(
            async move |args: AuthenticateRequest,
                        responder: Responder<AuthenticateResponse>,
                        cx: ConnectionTo<Client>| {
                // An OAuth sign-in waits minutes for the browser, so it runs
                // off the dispatch loop like a prompt does.
                let state = Arc::clone(&auth_state);
                let connection = cx.clone();
                cx.spawn(async move {
                    let result = sign_in(&state, &args, &connection).await;
                    match result {
                        Ok(()) => {
                            // Signed in for a session: move it to the provider.
                            let asking = args.meta.as_ref().and_then(|meta| meta.get("sessionId"));
                            let mut response = AuthenticateResponse::default();
                            if let Some(id) = asking.and_then(Value::as_str)
                                && let Err(err) = switch_provider(&state, id, &connection).await
                            {
                                let why = err.data.unwrap_or_else(|| err.message.into());
                                let error = serde_json::json!({ "switchError": why });
                                response.meta =
                                    Some(Meta::from_iter([("wizard".to_string(), error)]));
                            }
                            responder.respond(response)
                        }
                        Err(err) => responder.respond_with_error(err),
                    }
                })?;
                Ok(())
            },
            acp::on_receive_request!(),
        )
        .on_receive_request(
            async move |args: NewSessionRequest,
                        responder: Responder<NewSessionResponse>,
                        cx: ConnectionTo<Client>| {
                let cwd = args.cwd.clone();
                new_session_state.keep_connection(&cx);
                // Off the dispatch loop: a local model may be downloading in
                // here, and the client has to be able to stop that.
                let state = Arc::clone(&new_session_state);
                let connection = cx.clone();
                cx.spawn(async move {
                    match watched(&state, &connection, true, open_session(&state, args)).await {
                        Ok(response) => {
                            let id = response.session_id.clone();
                            responder.respond(response)?;
                            tell_config_problems(&state, &connection, &id, &cwd)?;
                            advertise_commands(&state, &connection, id, &cwd)
                        }
                        Err(err) => responder.respond_with_error(err),
                    }
                })?;
                Ok(())
            },
            acp::on_receive_request!(),
        )
        .on_receive_request(
            async move |args: ListSessionsRequest,
                        responder: Responder<ListSessionsResponse>,
                        _cx| {
                // Summarizing reads every session file; keep that off the
                // dispatch loop so a turn's `session/cancel` still lands.
                let listed = tokio::task::spawn_blocking(move || list_sessions(&args)).await;
                match listed {
                    Ok(Ok(response)) => responder.respond(response),
                    Ok(Err(err)) => responder.respond_with_error(err),
                    Err(err) => responder.respond_with_error(internal(err)),
                }
            },
            acp::on_receive_request!(),
        )
        .on_receive_request(
            async move |args: LoadSessionRequest,
                        responder: Responder<LoadSessionResponse>,
                        cx: ConnectionTo<Client>| {
                let id = args.session_id.clone();
                let cwd = args.cwd.clone();
                load_session_state.keep_connection(&cx);
                let state = Arc::clone(&load_session_state);
                let connection = cx.clone();
                cx.spawn(async move {
                    let load = load_session(&state, args, &connection);
                    match watched(&state, &connection, true, load).await {
                        Ok(response) => {
                            responder.respond(response)?;
                            tell_config_problems(&state, &connection, &id, &cwd)?;
                            advertise_commands(&state, &connection, id, &cwd)
                        }
                        Err(err) => responder.respond_with_error(err),
                    }
                })?;
                Ok(())
            },
            acp::on_receive_request!(),
        )
        .on_receive_request(
            async move |args: SetSessionConfigOptionRequest,
                        responder: Responder<SetSessionConfigOptionResponse>,
                        cx| {
                // Taken here, so that a prompt right behind it is behind it.
                let first = Arc::clone(&config_state.setting).try_lock_owned().ok();
                let state = Arc::clone(&config_state);
                let connection = cx.clone();
                cx.spawn(async move {
                    let _held = match first {
                        Some(held) => held,
                        None => Arc::clone(&state.setting).lock_owned().await,
                    };
                    let change = set_config_option(&state, args);
                    match watched(&state, &connection, false, change).await {
                        Ok(response) => responder.respond(response),
                        Err(err) => responder.respond_with_error(err),
                    }
                })?;
                Ok(())
            },
            acp::on_receive_request!(),
        )
        .on_receive_request(
            async move |args: PromptRequest, responder: Responder<PromptResponse>, cx| {
                // Hold the dispatch loop only long enough to spawn: a turn can
                // run for minutes, and `session/cancel` must still be delivered.
                let state = Arc::clone(&prompt_state);
                let connection = cx.clone();
                cx.spawn(async move {
                    // Never return Err from a spawned task, that tears down the
                    // whole connection. Surface turn failures on the responder.
                    match run_prompt(&state, args, &connection).await {
                        Ok(response) => responder.respond(response)?,
                        Err(err) => {
                            tracing::warn!("acp: prompt task failed: {err}");
                            responder.respond_with_error(err)?
                        }
                    }
                    Ok(())
                })?;
                Ok(())
            },
            acp::on_receive_request!(),
        )
        .on_receive_notification(
            async move |args: CancelNotification, _cx: ConnectionTo<Client>| {
                // Fires the cancel handle without touching the agent lock the
                // running turn holds, cooperative, stops at the next
                // stream/tool boundary.
                if let Some(entry) = cancel_state
                    .sessions
                    .lock()
                    .await
                    .get(args.session_id.0.as_ref())
                {
                    entry.cancel.cancel();
                }
                Ok(())
            },
            acp::on_receive_notification!(),
        )
        .on_receive_notification(
            async move |message: UntypedMessage, _cx: ConnectionTo<Client>| {
                // Anything else a client made up is ignored, as ACP asks.
                let id = message.params.get("sessionId").and_then(Value::as_str);
                if message.method == STEER_METHOD {
                    let text = message.params.get("text").and_then(Value::as_str);
                    let sessions = steer_state.sessions.lock().await;
                    let steer = id.and_then(|id| sessions.get(id)?.steer.as_ref());
                    if let (Some(text), Some(inbox)) = (text, steer) {
                        inbox.push(FROM_USER, text);
                    }
                } else if message.method == STOP_LOADING_METHOD {
                    let stop = steer_state
                        .loading
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take();
                    if let Some(stop) = stop {
                        stop.notify_one();
                    }
                } else if message.method == CANCEL_SIGN_IN_METHOD {
                    let waiting = steer_state
                        .sign_in
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take();
                    if let Some(waiting) = waiting {
                        waiting.cancel();
                    }
                } else if message.method == BACKGROUND_METHOD
                    && let Some(entry) = steer_state
                        .sessions
                        .lock()
                        .await
                        .get(id.unwrap_or_default())
                {
                    // before the command lets go, so the step sees it
                    if let Some(inbox) = &entry.steer {
                        inbox.urge();
                    }
                    entry.cancel.background();
                }
                Ok(())
            },
            acp::on_receive_notification!(),
        )
        .connect_to(Stdio::new());

    // A client ends the server by closing stdin or, as Zeron and most process
    // supervisors do, with SIGTERM. Either way the sessions nothing was said
    // in are removed on the way out, so a client that opens a session only to
    // read its config options leaves nothing in ~/.wizard/sessions.
    let outcome = tokio::select! {
        result = serve => result.context("acp stdio loop"),
        () = terminated() => Ok(()),
    };
    // `serve` is gone, and with it any turn that was still running.
    stop_sessions(&exit_state).await;
    discard_unused_sessions(&exit_state).await;
    outcome
}

/// Resolves on SIGTERM or SIGHUP; never, where there are no such signals or
/// they cannot be watched (the default disposition still ends the process).
async fn terminated() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let (Ok(mut term), Ok(mut hup)) = (
            signal(SignalKind::terminate()),
            signal(SignalKind::hangup()),
        ) {
            tokio::select! {
                _ = term.recv() => {}
                _ = hup.recv() => {}
            }
            return;
        }
    }
    std::future::pending::<()>().await
}

/// End what every session left running: its background commands and subagents.
/// The process exits next, and nothing would own them.
async fn stop_sessions(state: &State) {
    let agents: Vec<_> = {
        let sessions = state.sessions.lock().await;
        for entry in sessions.values() {
            entry.cancel.cancel();
        }
        sessions.values().map(|e| Arc::clone(&e.agent)).collect()
    };
    let stop = async {
        futures_util::future::join_all(agents.iter().map(async |agent| {
            let mut agent = agent.lock().await;
            // the process exits without dropping the agent, so say so here
            agent.leave_background();
            agent.stop_background().await;
        }))
        .await;
        // a moment for what was only told to stop: a subagent's own subagents
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    let _ = tokio::time::timeout(STOP_WAIT, stop).await;
}

/// Delete the session files this connection created and never prompted.
async fn discard_unused_sessions(state: &State) {
    let sessions = state.sessions.lock().await;
    for entry in sessions.values() {
        if let Some(path) = &entry.unused_file
            && session_file_unused(path)
        {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// `authenticate`: run the sign-in, then serve every later session from the
/// config it saved. The model catalog is refreshed for the new provider,
/// bounded like a first `session/new`, so the picker lists its models.
async fn sign_in(
    state: &State,
    args: &AuthenticateRequest,
    connection: &ConnectionTo<Client>,
) -> Result<(), acp::Error> {
    let (canceller, cancel) = llm::oauth_callback::cancellation();
    let previous = state
        .sign_in
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .replace(canceller);
    if let Some(previous) = previous {
        previous.cancel();
    }
    // From the file, so this run's flags are not saved with the sign-in.
    let saved = Config::load().map_err(internal)?;
    let mut config = auth::authenticate(args, connection, &saved, cancel).await?;
    if let Some(cli) = crate::cli::run_flags::cli() {
        let mut cli = cli.clone();
        // the provider just signed in to is the person's pick
        cli.claude.model = None;
        config.apply_cli(&cli);
    }
    refresh_catalog(state, &config).await;
    *state.config.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(config);
    Ok(())
}

/// Move `session` to the provider a sign-in just made active, once no turn
/// holds its agent.
async fn switch_provider(
    state: &State,
    session: &str,
    connection: &ConnectionTo<Client>,
) -> Result<(), acp::Error> {
    let agent = match state.sessions.lock().await.get(session) {
        Some(entry) => Arc::clone(&entry.agent),
        None => return Ok(()),
    };
    drop(agent.lock().await);
    let active = state.config().active();
    let session = SessionId::new(session.to_string());
    let pick = SetSessionConfigOptionRequest::new(
        session.clone(),
        models::MODEL_OPTION,
        format!("{}/{}", active.name, active.model).as_str(),
    );
    let response = set_config_option(state, pick).await?;
    connection.send_notification(SessionNotification::new(
        session,
        SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(response.config_options)),
    ))
}

/// List the models of `config`'s providers again, bounded like a first `session/new`, so a
/// provider that was just added shows all of its models and not only the configured one.
async fn refresh_catalog(state: &State, config: &Config) {
    let current = state.catalog().clone();
    if let Ok(next) = tokio::time::timeout(CATALOG_WAIT, current.refresh(config)).await {
        if let Err(err) = next.save() {
            tracing::debug!("acp: could not cache the model catalog: {err:#}");
        }
        *state.catalog() = next;
    }
}

/// A session file that holds nothing but its header line.
fn session_file_unused(path: &Path) -> bool {
    std::fs::read_to_string(path)
        .is_ok_and(|text| text.lines().filter(|line| !line.trim().is_empty()).count() <= 1)
}

/// Shared connection state. `Send + Sync` so ACP 2.0's dispatch handlers (which
/// require `Send`) can share it across request/notification callbacks.
struct State {
    /// Replaced when `authenticate` adds a provider or a pick becomes the
    /// default; a session keeps the config it was built from.
    config: std::sync::RwLock<Arc<Config>>,
    /// What the look `/ui` came from ran on, for this one's sessions to start
    /// on instead of the defaults. A default picked here replaces its part.
    handoff: std::sync::Mutex<Option<Handoff>>,
    /// Held while a setting changes, which prompts and other changes wait for: a change of
    /// model can take as long as a download.
    setting: Arc<Mutex<()>>,
    /// Stops what is being waited for in [`watched`].
    loading: std::sync::Mutex<Option<Arc<tokio::sync::Notify>>>,
    /// Cancels the OAuth sign-in in flight, if any, so a newer one can bind
    /// the callback port.
    sign_in: std::sync::Mutex<Option<llm::oauth_callback::Canceller>>,
    /// Shared by all sessions. The `/resume` listing connection never needs tools.
    mcp: OnceCell<McpManager>,
    sessions: Mutex<HashMap<String, SessionEntry>>,
    /// Monotonic across the whole connection so every tool call gets a unique
    /// ACP `toolCallId`.
    next_call_id: Arc<AtomicU64>,
    /// Models each provider listed, cached across runs; see [`models`].
    catalog: std::sync::Mutex<Catalog>,
    /// Flips to true once a startup refresh of `catalog` is done (or was not
    /// needed).
    catalog_ready: watch::Receiver<bool>,
    /// The client, once it has opened a session, for telling every session
    /// about a model list that arrived late.
    connection: std::sync::Mutex<Option<ConnectionTo<Client>>>,
    /// The client asked, in `initialize`'s `_meta` (`wizard.unknownCommands`), for a `/name`
    /// nothing runs to be answered as unknown. Other clients send it to the model as before.
    answer_unknown: std::sync::atomic::AtomicBool,
    /// The client asked (`wizard.signIn`) to be the one that waits out a
    /// browser sign-in a command starts; see [`SIGN_IN`].
    signs_in: std::sync::atomic::AtomicBool,
    /// The client asked the same way (`wizard.subagents`) to be told about subagent runs.
    subagent_rows: std::sync::atomic::AtomicBool,
    /// [`tell_config_problems`] has run.
    told_config_problems: std::sync::atomic::AtomicBool,
    /// The client asked (`wizard.tasks`) to be told when background commands start and end.
    task_news: std::sync::atomic::AtomicBool,
    /// Only a client asking for live rows receives command output.
    task_rows: std::sync::atomic::AtomicBool,
    /// The look a `/ui` asked about before ending background work, until something else is sent.
    ui_asked: Arc<std::sync::Mutex<Option<crate::tui::skin::Skin>>>,
    /// The client asked (`wizard.questions`) to be put the `interview` tool's
    /// questions and pi extensions' dialogs. Other clients have them declined.
    questions: std::sync::atomic::AtomicBool,
    /// The session whose prompt came last, where an extension's dialog goes.
    prompting: std::sync::Mutex<Option<SessionId>>,
}

impl State {
    async fn mcp(&self) -> &McpManager {
        self.mcp.get_or_init(agent::connect_mcp).await
    }

    fn config(&self) -> Arc<Config> {
        Arc::clone(&self.config.read().unwrap_or_else(|e| e.into_inner()))
    }

    /// Save `pick` as the default, and start this server's later sessions on
    /// it too.
    fn save_default(&self, pick: &DefaultPick) -> Result<()> {
        pick.save()?;
        let config = {
            let mut config = self.config.write().unwrap_or_else(|e| e.into_inner());
            pick.apply(Arc::make_mut(&mut config));
            Arc::clone(&config)
        };
        let mut handoff = self.handoff.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(handoff) = handoff.as_mut() {
            match pick {
                DefaultPick::Provider(_) | DefaultPick::Model { .. } => {
                    let active = config.active();
                    handoff.provider = active.name;
                    handoff.model = active.model;
                }
                DefaultPick::Effort(effort) => handoff.effort = *effort,
            }
        }
        Ok(())
    }

    /// What a new or loaded session runs on: the config's defaults, unless
    /// `/ui` started this look from another one, which hands over its model
    /// and mode.
    fn starting_selection(&self) -> Selection {
        let mut config = Config::clone(&self.config());
        let handoff = self.handoff.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(handoff) = handoff.as_ref() {
            handoff.apply(&mut config);
        }
        Selection::from_config(&config)
    }

    fn catalog(&self) -> std::sync::MutexGuard<'_, Catalog> {
        self.catalog.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The config options for a session with `selection`. The first session
    /// of a fresh install waits a moment for the providers' model lists; any
    /// that come later reach it as a `config_option_update`.
    async fn config_options(&self, selection: &Selection) -> Vec<SessionConfigOption> {
        let config = self.config();
        if self.catalog().is_missing_any(&config) {
            let mut ready = self.catalog_ready.clone();
            let _ = tokio::time::timeout(FIRST_LIST_WAIT, ready.wait_for(|done| *done)).await;
        }
        let catalog = self.catalog().clone();
        models::config_options(&config, &catalog, selection)
    }

    /// Remember the client, so late model lists can reach its sessions.
    fn keep_connection(&self, connection: &ConnectionTo<Client>) {
        self.connection
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(|| connection.clone());
    }

    /// Watch the background commands of the session's agent, if the client asked. Called
    /// wherever a session may have got another agent or registry: a new or loaded session,
    /// a model switch, `/clear`.
    async fn watch_tasks_of(&self, id: &str) {
        if !self.task_news.load(Ordering::Relaxed) {
            return;
        }
        let Some(connection) = self
            .connection
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            return;
        };
        let mut sessions = self.sessions.lock().await;
        let Some(entry) = sessions.get_mut(id) else {
            return;
        };
        // a turn holds the agent; the registry it had before the turn still holds
        let Ok(agent) = entry.agent.try_lock() else {
            return;
        };
        let registry = agent.view().tasks;
        drop(agent);
        let replaced = match &entry.tasks {
            Some(watch) if Arc::ptr_eq(&watch.registry, &registry) => return,
            watch => watch.is_some(),
        };
        let tell = move |params: Value| {
            let sent = UntypedMessage::new(TASKS_METHOD, params)
                .and_then(|message| connection.send_notification(message));
            if let Err(err) = &sent {
                tracing::warn!("acp: task update failed: {err}");
            }
            sent.is_ok()
        };
        entry.tasks = Some(TaskWatch::start(
            registry,
            id.to_string(),
            replaced,
            self.task_rows.load(Ordering::Relaxed),
            tell,
        ));
    }

    /// For `/ui` in session `id`, which is `replying` or not: whether the client is a look (it
    /// asked for task news), and what the other sessions have running.
    async fn look(&self, id: &str, mut replying: bool) -> Option<command::Look> {
        if !self.task_news.load(Ordering::Relaxed) {
            return None;
        }
        let mut others = (0, 0);
        for (other, entry) in self.sessions.lock().await.iter() {
            if other == id {
                continue;
            }
            // a turn holds the agent; what it had as the turn began is near enough
            let view = match entry.agent.try_lock() {
                Ok(agent) => Some(agent.view()),
                Err(_) => {
                    replying = true;
                    entry.busy.view.clone()
                }
            };
            if let Some(view) = view {
                others.0 += view.running_tasks();
                others.1 += view.subagents.pending_count();
            }
        }
        Some(command::Look {
            replying,
            others,
            asked: Arc::clone(&self.ui_asked),
        })
    }

    /// Send every open session its options again, after a model list landed.
    async fn tell_sessions(&self) {
        let Some(connection) = self
            .connection
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            return;
        };
        let config = self.config();
        let catalog = self.catalog().clone();
        for (id, entry) in self.sessions.lock().await.iter() {
            let options = models::config_options(&config, &catalog, &entry.selection);
            let _ = connection.send_notification(SessionNotification::new(
                SessionId::new(id.clone()),
                SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(options)),
            ));
        }
    }
}

/// A live ACP session: the built agent (behind a mutex so a turn can borrow it
/// mutably without touching the sessions map) and a cancel handle the
/// `session/cancel` notification fires without disturbing a running turn.
struct SessionEntry {
    agent: Arc<Mutex<Agent>>,
    cancel: CancelHandle,
    /// Working directory the session runs in, for a rebuild on a model switch.
    cwd: PathBuf,
    /// The session file, for the same rebuild.
    session: Session,
    /// The model, effort, and permissions this session runs with.
    selection: Selection,
    /// Set while a session this connection created has never been prompted:
    /// its file is removed when the connection ends.
    unused_file: Option<PathBuf>,
    /// Turns run through the fusion panel (`/fusion`). A rebuild onto another
    /// model leaves it.
    fusion: bool,
    /// [`crate::ext::pi::ext::generation`] when the agent's tools were
    /// built; the first prompt after extensions start rebuilds them.
    tools_generation: u64,
    /// The same counter when the client was last told the commands.
    commands_generation: u64,
    /// Where [`STEER_METHOD`] leaves a message: the inbox of the agent the
    /// newest prompt ran on.
    steer: Option<Arc<Inbox>>,
    board: Arc<subagents::Board>,
    /// What the commands typed during a turn use; see [`Busy`].
    busy: Busy,
    /// Tells the client about the agent's background commands; see [`State::watch_tasks_of`].
    tasks: Option<TaskWatch>,
}

/// What a session keeps for the commands typed while a turn holds its agent.
#[derive(Default)]
struct Busy {
    /// The agent's shared handles as the running turn began, for the commands that only look.
    view: Option<AgentView>,
    /// Commands the turn made wait (`DuringTurn::AtEnd`), with whether each saves a default,
    /// run in order when it ends.
    at_end: Vec<(String, bool)>,
}

/// The notification a client sends with what the user typed while a turn runs.
const STEER_METHOD: &str = "_wizard/steer";
/// What a session that is being opened or changes its model waits for, `{"text", "start"}`; an
/// empty text ends it.
const LOADING_METHOD: &str = "_wizard/loading";
/// The user will not wait for it.
const STOP_LOADING_METHOD: &str = "_wizard/stop_loading";
/// The extension notification that ends the sign-in wait in flight.
const CANCEL_SIGN_IN_METHOD: &str = "_wizard/cancel_sign_in";
/// The extension notification that asks the client to sign in:
/// `{"sessionId": ..., "methodId": ..., "force": ...}`.
const SIGN_IN: &str = "_wizard/sign_in";
/// The notification (`{"sessionId"}`) for the user's Ctrl+B: every foreground command the turn is
/// waiting on becomes a background task, and the turn goes on.
const BACKGROUND_METHOD: &str = "_wizard/background";
/// What a pi extension's `sendUserMessage` is sent as: the client takes the text as a message
/// the user typed, queued behind a running turn as in the terminal.
const MESSAGE_METHOD: &str = "_wizard/message";
/// How many background commands a session is running and which have just ended:
/// `{"sessionId", "running": 1, "ended": [{"id": 1, "command": "make", "status": "exit 0"}]}`.
const TASKS_METHOD: &str = "_wizard/tasks";

/// The watcher of one session's [`TaskRegistry`]. Dropping it ends it.
struct TaskWatch {
    registry: Arc<TaskRegistry>,
    _task: tokio::task::JoinSet<()>,
}

impl TaskWatch {
    /// `replaced`: the session had another registry before, so the count is told even if
    /// it is zero.
    fn start(
        registry: Arc<TaskRegistry>,
        session: String,
        replaced: bool,
        rows: bool,
        tell: impl FnMut(Value) -> bool + Send + 'static,
    ) -> Self {
        let mut task = tokio::task::JoinSet::new();
        task.spawn(watch_tasks(
            Arc::clone(&registry),
            session,
            replaced,
            rows,
            tell,
        ));
        Self {
            registry,
            _task: task,
        }
    }
}

/// Tell the client about a session's background commands as they change, until `tell` fails.
/// Nothing else reaches a client between turns, so it would go on showing one that had ended.
/// With `taskRows` also sample output once a second while a shell runs. Reading the tail
/// does not drain any of the notifications the agent is waiting for.
async fn watch_tasks(
    tasks: Arc<TaskRegistry>,
    session: String,
    replaced: bool,
    rows: bool,
    mut tell: impl FnMut(Value) -> bool,
) {
    let mut ran = if replaced { usize::MAX } else { 0 };
    let mut told = HashSet::new();
    loop {
        // armed before the list is read, so a change in between still wakes
        let changed = tasks.changed();
        tokio::pin!(changed);
        changed.as_mut().enable();
        let all = tasks.list();
        let running = all.iter().filter(|t| !t.status.is_finished()).count();
        let ended: Vec<Value> = all
            .iter()
            .filter(|t| t.status.is_finished() && told.insert(t.id))
            .map(|t| {
                serde_json::json!({"id": t.id, "command": t.command,
                                   "status": t.status.describe()})
            })
            .collect();
        let polling = rows && running > 0;
        if running != ran || !ended.is_empty() || polling {
            ran = running;
            let mut params =
                serde_json::json!({"sessionId": session, "running": running, "ended": ended});
            if rows {
                params["active"] = Value::Array(
                    all.iter()
                        .filter(|t| !t.status.is_finished())
                        .map(|t| {
                            let tail = tasks
                                .output(t.id, 2048)
                                .map(|(_, tail)| tail)
                                .unwrap_or_default();
                            serde_json::json!({
                                "id": t.id,
                                "command": truncate(&t.command, 1024),
                                "elapsed": t.started.elapsed().as_secs(),
                                "tail": tail,
                            })
                        })
                        .collect(),
                );
            }
            if !tell(params) {
                return;
            }
        }
        if polling {
            tokio::select! {
                _ = &mut changed => (),
                _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => (),
            }
        } else {
            changed.await;
        }
    }
}

/// Send a session's subagent rows; see [`subagents`].
fn send_rows(connection: &ConnectionTo<Client>, session: &SessionId, rows: Value) {
    let params = serde_json::json!({ "sessionId": session, "subagents": rows });
    let sent = UntypedMessage::new(subagents::METHOD, params)
        .and_then(|message| connection.send_notification(message));
    if let Err(err) = sent {
        tracing::warn!("acp: subagent update failed: {err}");
    }
}

/// Say what is wrong with `config.toml` (a provider that does not exist, keys
/// nothing reads), once, in the first session, before anything is sent.
fn tell_config_problems(
    state: &State,
    connection: &ConnectionTo<Client>,
    id: &SessionId,
    cwd: &Path,
) -> Result<(), acp::Error> {
    if state.told_config_problems.swap(true, Ordering::Relaxed) {
        return Ok(());
    }
    if let Some(warning) = state.config().active_provider_warning() {
        connection.send_notification(SessionNotification::new(
            id.clone(),
            wizard_chunk(&warning, "warning"),
        ))?;
    }
    let ignored = crate::cli::run_flags::args().and_then(crate::cli::terminal::ignored_notice);
    if let Some(ignored) = ignored {
        connection.send_notification(SessionNotification::new(
            id.clone(),
            wizard_chunk(&ignored, "info"),
        ))?;
    }
    for problem in crate::agent::permissions::problems(&state.config(), cwd) {
        let level = match problem.stops_a_headless_run() {
            true => "error",
            false => "warning",
        };
        connection.send_notification(SessionNotification::new(
            id.clone(),
            wizard_chunk(&problem.to_string(), level),
        ))?;
    }
    if let Some(dormant) =
        crate::agent::permissions::dormant_rules_once(&state.config(), cwd, "session")
    {
        connection.send_notification(SessionNotification::new(
            id.clone(),
            wizard_chunk(&dormant, "warning"),
        ))?;
    }
    for key in Config::unknown_keys() {
        connection.send_notification(SessionNotification::new(
            id.clone(),
            wizard_chunk(&format!("config.toml: {key}"), "info"),
        ))?;
    }
    Ok(())
}

/// Tell the client which slash commands a session runs. Sent after the
/// `session/new` or `session/load` answer, so the client knows the session id
/// it belongs to.
fn advertise_commands(
    state: &State,
    connection: &ConnectionTo<Client>,
    id: SessionId,
    cwd: &Path,
) -> Result<(), acp::Error> {
    let update = AvailableCommandsUpdate::new(command::available_commands(
        cwd,
        state.signs_in.load(Ordering::Relaxed),
    ));
    connection.send_notification(SessionNotification::new(
        id,
        SessionUpdate::AvailableCommandsUpdate(update),
    ))
}

/// Run the opening of a session, or a change of its model, telling the client what it waits for.
async fn watched<T>(
    state: &State,
    connection: &ConnectionTo<Client>,
    opening: bool,
    work: impl std::future::Future<Output = T>,
) -> T {
    let stop = Arc::new(tokio::sync::Notify::new());
    *state.loading.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&stop));
    let connection = connection.clone();
    let report = Arc::new(move |text: &str, start: bool| {
        let params = serde_json::json!({ "text": text, "start": start });
        let sent = UntypedMessage::new(LOADING_METHOD, params)
            .and_then(|message| connection.send_notification(message));
        if let Err(err) = sent {
            tracing::warn!("acp: loading update failed: {err}");
        }
    });
    crate::platform::progress::WATCHER
        .scope(
            crate::platform::progress::Watcher {
                report,
                stop,
                opening,
            },
            work,
        )
        .await
}

async fn open_session(
    state: &State,
    args: NewSessionRequest,
) -> Result<NewSessionResponse, acp::Error> {
    let cwd = args.cwd;
    let sessions_dir = Config::sessions_dir().map_err(internal)?;
    let session = Session::create_in(&sessions_dir, &cwd).map_err(internal)?;
    let session_id = session.id.clone();
    let unused_file = session.path().to_path_buf();
    let mut selection = state.starting_selection();

    let built = build_session_agent(state, &selection, &cwd, session.clone(), None).await;
    let (agent, cancel) = match built {
        Ok(built) => built,
        Err(err) => {
            // Nothing will ever be said in it.
            let _ = std::fs::remove_file(&unused_file);
            return Err(err);
        }
    };

    selection.permission = permission_of(&*agent.lock().await);
    let options = state.config_options(&selection).await;
    state.sessions.lock().await.insert(
        session_id.clone(),
        SessionEntry {
            agent,
            cancel,
            cwd,
            session,
            selection,
            unused_file: Some(unused_file),
            fusion: false,
            tools_generation: crate::ext::pi::ext::generation(),
            commands_generation: crate::ext::pi::ext::generation(),
            steer: None,
            board: Arc::default(),
            busy: Busy::default(),
            tasks: None,
        },
    );
    state.watch_tasks_of(&session_id).await;
    Ok(NewSessionResponse::new(session_id).config_options(options))
}

/// Whether the client marked a request as the user's own pick, to be saved as
/// the default: `"_meta": {"wizard": {"saveDefault": true}}`. Anything else is
/// for its session only, since Wizard GUI and editors set each thread's
/// options again whenever they open it.
fn saves_default(meta: Option<&Meta>) -> bool {
    wizard_flag(meta, "saveDefault")
}

/// `"_meta": {"wizard": {key: true}}` on a request.
fn wizard_flag(meta: Option<&Meta>, key: &str) -> bool {
    meta.and_then(|meta| meta.get("wizard"))
        .and_then(|wizard| wizard.get(key))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// Build the agent a session runs, for its selection: the config with the
/// selection applied, over the session's file (so a rebuild keeps history).
async fn build_session_agent(
    state: &State,
    selection: &Selection,
    cwd: &Path,
    session: Session,
    replacing: Option<&mut Agent>,
) -> Result<(Arc<Mutex<Agent>>, CancelHandle), acp::Error> {
    let mut config = selection.apply(&state.config());
    // Set up after this server started? `wizard computer setup` writes the
    // file from another process; a new session picks that up.
    if let Some(computer) = Config::computer_on_disk() {
        config.computer = computer;
    }
    // A switch has to land on a provider that answers. A session that is
    // starting does not: one whose provider is down is where `/provider`
    // gets typed to leave it.
    let must_answer = replacing.is_some();
    let mut agent =
        agent::build_agent_for_session(&config, cwd, session, state.mcp().await, must_answer)
            .await
            .map_err(internal)?;
    // The user's `/command` prompts are dispatched by `run_slash_command`; the
    // model's `run_command` tool stays off, so it refuses cleanly rather than
    // queueing a command nothing on this surface drains.
    agent.set_command_dispatch(CommandDispatch::None);
    if let Some(old) = replacing {
        agent.usage().carry_session(old.usage());
        // plan mode and omakase live in the agent, not the selection: a model switch must not
        // drop them while the client still shows them
        agent.set_plan_mode(old.plan_mode());
        agent.set_omakase(old.omakase());
        // nor end what it left running
        agent.take_background(old);
    }
    // a model switch rebuilds the agent from the config, which would put back
    // the permission mode the client had changed
    if let Some(mode) = selection.permission {
        apply_permission(&agent, mode);
    }
    let cancel = agent.cancel_handle();
    Ok((Arc::new(Mutex::new(agent)), cancel))
}

/// The permission mode the agent's policy runs, `None` while permissions are
/// off and nothing is checked.
fn permission_of(agent: &Agent) -> Option<PermissionMode> {
    let policy = agent.hooks().policy();
    (!policy.is_inert()).then(|| policy.reported_mode())
}

/// Switch the policy to `mode`. Picking `default` means Claude Code's
/// `default` (ask before edits and commands), also when the session opted in
/// with rules alone.
fn apply_permission(agent: &Agent, mode: PermissionMode) {
    let mut policy = agent.hooks().policy();
    policy.mode = mode;
    policy.claude_defaults = true;
    agent.hooks().set_policy(policy);
}

/// `session/set_config_option`: switch this session's model, reasoning
/// effort, or permissions. Effort and permissions apply in place; a model switch rebuilds
/// the session's agent over its file, so the conversation carries over. The
/// choice lasts as long as the session is open here, and a client re-applies
/// it after `session/load`, unless the request asks for a model or effort to
/// be the default ([`saves_default`]). One that cannot be saved still applies,
/// and the answer's `_meta.wizard.saveError` says why.
async fn set_config_option(
    state: &State,
    args: SetSessionConfigOptionRequest,
) -> Result<SetSessionConfigOptionResponse, acp::Error> {
    let id = args.session_id.0.to_string();
    let save = saves_default(args.meta.as_ref());
    let mut pick = None;
    let value = args
        .value
        .as_value_id()
        .map(|value| value.0.to_string())
        .ok_or_else(acp::Error::invalid_params)?;
    let (agent_cell, mut selection, cwd, session) = {
        let sessions = state.sessions.lock().await;
        let entry = sessions.get(&id).ok_or_else(acp::Error::invalid_params)?;
        (
            Arc::clone(&entry.agent),
            entry.selection.clone(),
            entry.cwd.clone(),
            entry.session.clone(),
        )
    };
    // A running turn holds the agent; switching under it would leave two
    // agents writing one session file.
    let mut agent = agent_cell.try_lock().map_err(|_| {
        acp::Error::invalid_request().data("a turn is running; set options between turns")
    })?;

    let mut rebuilt = None;
    match args.config_id.0.as_ref() {
        models::MODEL_OPTION => {
            let (provider, model) =
                models::parse_model_id(&value, &state.config()).ok_or_else(|| {
                    acp::Error::invalid_params()
                        .data(format!("{value} names no configured provider"))
                })?;
            pick = Some(DefaultPick::Model {
                provider: provider.clone(),
                model: model.clone(),
            });
            if provider != selection.provider || model != selection.model {
                selection.provider = provider;
                selection.model = model;
                rebuilt = Some(
                    build_session_agent(state, &selection, &cwd, session, Some(&mut *agent))
                        .await?,
                );
            }
        }
        models::EFFORT_OPTION => {
            let effort = models::parse_effort(&value).ok_or_else(acp::Error::invalid_params)?;
            pick = Some(DefaultPick::Effort(effort));
            selection.effort = effort;
            agent.set_reasoning_effort(effort);
        }
        models::PERMISSION_OPTION => {
            let mode = models::parse_permission(&value).ok_or_else(acp::Error::invalid_params)?;
            apply_permission(&agent, mode);
            selection.permission = Some(mode);
        }
        models::SEARCH_OPTION => {
            let backend = models::parse_search_backend(&value).ok_or_else(|| {
                acp::Error::invalid_params().data(format!("unknown search backend {value}"))
            })?;
            agent.set_search_backend(&backend);
            selection.search_backend = backend;
        }
        _ => return Err(acp::Error::invalid_params()),
    }
    drop(agent);

    {
        let mut sessions = state.sessions.lock().await;
        let entry = sessions
            .get_mut(&id)
            .ok_or_else(acp::Error::invalid_params)?;
        if let Some((agent, cancel)) = rebuilt {
            entry.agent = agent;
            entry.cancel = cancel;
            entry.fusion = false;
        }
        entry.selection = selection.clone();
    }
    state.watch_tasks_of(&id).await;
    let saved = match pick.filter(|_| save) {
        Some(pick) => state.save_default(&pick),
        None => Ok(()),
    };
    let mut response = SetSessionConfigOptionResponse::new(state.config_options(&selection).await);
    if let Err(err) = saved {
        let error = serde_json::json!({ "saveError": format!("{err:#}") });
        response.meta = Some(Meta::from_iter([("wizard".to_string(), error)]));
    }
    Ok(response)
}

/// Reopen a persisted session by id: rebuild its agent over the saved history,
/// replay the transcript to the client, then answer. Every update goes out
/// before the response, which is the order the protocol asks for.
async fn load_session(
    state: &State,
    args: LoadSessionRequest,
    connection: &ConnectionTo<Client>,
) -> Result<LoadSessionResponse, acp::Error> {
    let id = args.session_id.0.to_string();
    // The id names a file under ~/.wizard/sessions, so anything that could
    // step outside that directory is refused rather than resolved.
    if !is_session_id(&id) {
        return Err(acp::Error::invalid_params());
    }
    let sessions_dir = Config::sessions_dir().map_err(internal)?;
    let session = Session::open_by_id(&sessions_dir, &id)
        .map_err(internal)?
        .ok_or_else(|| acp::Error::resource_not_found(Some(id.clone())))?;
    // Rebuilding under a running turn would orphan its cancel handle and put
    // a second writer on the session file.
    let live = match state.sessions.lock().await.get(&id) {
        Some(entry) if entry.agent.try_lock().is_err() => {
            return Err(acp::Error::invalid_request().data("a turn is running on this session"));
        }
        entry => entry.map(|entry| Arc::clone(&entry.agent)),
    };
    // Not open here, so whatever it left running ran in a process that is gone.
    if live.is_none()
        && let Err(err) = crate::agent::left::close(&session)
    {
        tracing::warn!("acp: closing what the session left running: {err:#}");
    }
    // The whole conversation, for the replay below. The agent loads its own
    // context, which starts at the last compaction.
    let history = session.load_full_history().map_err(internal)?;

    // Loading a session that is already live on this connection rebuilds it;
    // a turn still holding the old agent keeps it until the turn ends. It
    // reopens on the config's defaults, or on what the look before this one
    // ran: a model picked over ACP lasts as long as the connection, and the
    // client sets it again.
    let mut selection = state.starting_selection();
    let (agent, cancel) =
        build_session_agent(state, &selection, &args.cwd, session.clone(), None).await?;
    selection.permission = permission_of(&*agent.lock().await);
    // Opening it again, as a `/rewind` does, ends nothing it is running.
    if let Some(old) = &live {
        agent.lock().await.take_background(&mut *old.lock().await);
    }
    let options = state.config_options(&selection).await;
    let mut sessions = state.sessions.lock().await;
    let (board, tasks) = match sessions.remove(&id) {
        Some(old) => (old.board, old.tasks),
        None => Default::default(),
    };
    sessions.insert(
        id.clone(),
        SessionEntry {
            agent,
            cancel,
            cwd: args.cwd.clone(),
            session,
            selection,
            unused_file: None,
            fusion: false,
            tools_generation: crate::ext::pi::ext::generation(),
            commands_generation: crate::ext::pi::ext::generation(),
            steer: None,
            board,
            busy: Busy::default(),
            tasks,
        },
    );
    drop(sessions);
    state.watch_tasks_of(&id).await;

    // `_meta.isReplay` lets a client that already holds the transcript (T3
    // Code, Zeron) drop these instead of painting the history twice.
    let mut replay = Meta::new();
    replay.insert("isReplay".to_string(), Value::Bool(true));
    for update in history_updates(&history) {
        connection
            .send_notification(
                SessionNotification::new(args.session_id.clone(), update).meta(replay.clone()),
            )
            .map_err(internal)?;
    }
    Ok(LoadSessionResponse::new().config_options(options))
}

/// One page of saved sessions, last written first, for `session/list`. Files past
/// the cursor are not opened, and the page stops reading once it is full, so a
/// page costs the same with ten thousand sessions on disk as with ten.
fn list_sessions(args: &ListSessionsRequest) -> Result<ListSessionsResponse, acp::Error> {
    let dir = Config::sessions_dir().map_err(internal)?;
    let cursor = args.cursor.as_deref();
    let files = session::sessions_by_last_write(&dir)
        .into_iter()
        .map(|(written, id, path)| (list_key(written, &id), written, id, path))
        .filter(|(key, ..)| cursor.is_none_or(|cursor| key.as_str() < cursor));
    let listed = files.filter_map(|(key, written, id, path)| {
        let summary = session::summarize(&id, &path)?;
        Some(ListedSession {
            key,
            id: summary.id,
            cwd: summary.cwd?,
            title: summary.summary,
            updated_at: Some(chrono::DateTime::<chrono::Utc>::from(written).to_rfc3339()),
        })
    });
    let (sessions, next_cursor) =
        session_list_page(listed, args.cwd.as_deref(), args.cursor.as_deref());
    Ok(ListSessionsResponse::new(sessions).next_cursor(next_cursor))
}

/// A session's place in `session/list`, as text that sorts the way the
/// sessions do. The cursor is one of these.
fn list_key(written: std::time::SystemTime, id: &str) -> String {
    let nanos = written
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    format!("{nanos:020}/{id}")
}

/// A saved session as `session/list` reports it.
struct ListedSession {
    key: String,
    id: String,
    cwd: String,
    title: String,
    updated_at: Option<String>,
}

/// Select one page from sessions sorted by [`list_key`], greatest first. The
/// cursor is the last key of the previous page, so a session written between
/// two requests moves to the front and shifts nothing still to come. Sessions from
/// other working directories are left out when the client names one.
fn session_list_page(
    sessions: impl IntoIterator<Item = ListedSession>,
    cwd: Option<&Path>,
    cursor: Option<&str>,
) -> (Vec<SessionInfo>, Option<String>) {
    let mut matching = sessions
        .into_iter()
        .filter(|session| cwd.is_none_or(|cwd| Path::new(&session.cwd) == cwd))
        .filter(|session| cursor.is_none_or(|cursor| session.key.as_str() < cursor));
    let page: Vec<ListedSession> = matching.by_ref().take(SESSION_LIST_PAGE).collect();
    let next_cursor = match (matching.next(), page.last()) {
        (Some(_), Some(last)) => Some(last.key.clone()),
        _ => None,
    };
    let infos = page
        .into_iter()
        .map(|session| {
            SessionInfo::new(session.id, session.cwd)
                .title(truncate_title(&session.title))
                .updated_at(session.updated_at)
        })
        .collect();
    (infos, next_cursor)
}

fn truncate_title(title: &str) -> String {
    let title = title.trim();
    match title.char_indices().nth(SESSION_TITLE_CHARS) {
        Some((end, _)) => format!("{}…", &title[..end]),
        None => title.to_string(),
    }
}

/// Whether `id` can only name a file directly inside the sessions directory.
fn is_session_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('.')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// The updates that replay a saved transcript: what the user said, what the
/// model said and thought, and each tool call with its result. System notes
/// are the agent's own bookkeeping and stay out of the client's transcript.
fn history_updates(messages: &[ChatMessage]) -> Vec<SessionUpdate> {
    // Saved calls carry the provider's ids; a prefix keeps them clear of the
    // `call-N` ids this connection mints for live turns.
    let call_id = |id: &str| ToolCallId::new(format!("history-{id}"));
    let mut updates = Vec::new();
    let ended = crate::agent::left::ended_calls(messages);
    let mut records = 0;
    for message in messages {
        // Written for the model, not something the user typed. A client hears instead that
        // the reply above was cut off.
        if message.role == Role::User && message.text() == crate::agent::session::INTERRUPTED_REPLY
        {
            let reply = updates.iter_mut().rev().find_map(|update| match update {
                SessionUpdate::AgentMessageChunk(chunk) => Some(chunk),
                _ => None,
            });
            if let Some(chunk) = reply {
                chunk.meta = interrupted_meta(true);
            }
            continue;
        }
        // Only the summary of a compaction note: the rest repeats, for the
        // model, messages this replay has already sent.
        let shown = match crate::agent::note_summary(message) {
            Some(_) => &message.content[..1],
            None => &message.content[..],
        };
        // A `!` command and its output are one message here. Replay them as
        // the command and the call that ran it.
        if message.role == Role::User
            && let text = message.text()
            && let Some((command, output)) = crate::agent::parse_bash_record(&text)
        {
            let shown = if ended.contains(&crate::agent::left::shell_call(records)) {
                crate::agent::left::ended_output(output).into()
            } else {
                std::borrow::Cow::Borrowed(output)
            };
            records += 1;
            updates.extend(shell_updates(command, &shown, updates.len()));
            continue;
        }
        for block in shown {
            let update = match (message.role, block) {
                (Role::User, llm::ContentBlock::Text(text)) => SessionUpdate::UserMessageChunk(
                    ContentChunk::new(ContentBlock::from(text.text.clone())),
                ),
                (Role::Assistant, llm::ContentBlock::Text(text)) => {
                    SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from(
                        text.text.clone(),
                    )))
                }
                (Role::Assistant, llm::ContentBlock::Thinking(thinking))
                    if !thinking.thinking.is_empty() =>
                {
                    SessionUpdate::AgentThoughtChunk(ContentChunk::new(ContentBlock::from(
                        thinking.thinking.clone(),
                    )))
                }
                (Role::Assistant, llm::ContentBlock::ToolUse(call)) => {
                    let name = presented_name(&call.function.name);
                    let args = presented_args(&call.function.name, &call.function.arguments);
                    SessionUpdate::ToolCall(
                        ToolCall::new(call_id(&call.id), tool_title(name, &args))
                            .kind(tool_kind(name))
                            .status(ToolCallStatus::Completed)
                            .raw_input(args),
                    )
                }
                (Role::Tool, llm::ContentBlock::ToolResult(result)) => {
                    // the stored flag; a record from before it existed falls back on the
                    // prefix the turn gives a failed call's text, and a call that a
                    // dead run never answered is marked the same way
                    let failed = result.is_error.unwrap_or_else(|| {
                        result.content.starts_with("Error: ")
                            || result.content == crate::agent::session::INTERRUPTED_TOOL_RESULT
                    });
                    let status = if failed {
                        ToolCallStatus::Failed
                    } else {
                        ToolCallStatus::Completed
                    };
                    let mut shown = presented_output(
                        &result.name,
                        crate::agent::shown_result(&result.content, failed),
                        failed,
                    );
                    if ended.contains(&result.tool_use_id) {
                        shown = crate::agent::left::ended_output(&shown).into();
                    }
                    let fields = ToolCallUpdateFields::new().status(status).content(vec![
                        ToolCallContent::from(truncate(&shown, TOOL_OUTPUT_CAP)),
                    ]);
                    let stopped = failed && agent::cut_off(&result.name, &result.content);
                    SessionUpdate::ToolCallUpdate(
                        ToolCallUpdate::new(call_id(&result.tool_use_id), fields)
                            .meta(interrupted_meta(stopped)),
                    )
                }
                _ => continue,
            };
            updates.push(update);
        }
    }
    updates
}

/// `_meta.wizard.interrupted` on the update of a call that was stopped, so a client need not
/// know the words it was stopped with, and in a replay on a reply that was cut off.
fn interrupted_meta(stopped: bool) -> Option<Meta> {
    stopped.then(|| {
        Meta::from_iter([(
            "wizard".to_string(),
            serde_json::json!({ "interrupted": true }),
        )])
    })
}

/// A call made by a Claude Code name goes out as the call of the tool it stands for, so a
/// client draws `Write` as it draws `write_file`: with its diff, at the approval and after.
fn presented(event: AgentEvent) -> AgentEvent {
    match event {
        AgentEvent::ToolStarted { name, args } => AgentEvent::ToolStarted {
            args: presented_args(&name, &args),
            name: presented_name(&name).to_string(),
        },
        AgentEvent::ToolFinished { name, mut output } => {
            output.content = presented_output(&name, &output.content, output.is_error).into_owned();
            AgentEvent::ToolFinished {
                name: presented_name(&name).to_string(),
                output,
            }
        }
        AgentEvent::PermissionRequest {
            tool,
            args,
            reason,
            offer,
            gate,
        } => AgentEvent::PermissionRequest {
            args: presented_args(&tool, &args),
            tool: presented_name(&tool).to_string(),
            reason,
            offer,
            gate,
        },
        other => other,
    }
}

/// A saved `!` command as it showed while it ran. `n` keeps its call id apart.
fn shell_updates(command: &str, output: &str, n: usize) -> [SessionUpdate; 3] {
    let id = ToolCallId::new(format!("history-shell-{n}"));
    let args = serde_json::json!({ "command": command });
    let failed = output.starts_with("Error: ");
    let status = if failed {
        ToolCallStatus::Failed
    } else {
        ToolCallStatus::Completed
    };
    let shown = output.strip_prefix("Error: ").unwrap_or(output);
    let fields = ToolCallUpdateFields::new()
        .status(status)
        .content(vec![ToolCallContent::from(truncate(
            shown,
            TOOL_OUTPUT_CAP,
        ))]);
    [
        SessionUpdate::UserMessageChunk(ContentChunk::new(ContentBlock::from(format!(
            "!{command}"
        )))),
        SessionUpdate::ToolCall(
            ToolCall::new(id.clone(), tool_title("execute", &args))
                .kind(tool_kind("execute"))
                .status(ToolCallStatus::Completed)
                .raw_input(args),
        ),
        SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(id, fields)),
    ]
}

/// pi extensions start with the first prompt rather than with `session/new`, before anything
/// in it is looked up: their commands are what a first `/name` must find. A client that was
/// told the commands earlier is told again when the extensions added some.
async fn start_extensions(
    state: &State,
    session_id: &SessionId,
    connection: &ConnectionTo<Client>,
) -> Result<(), acp::Error> {
    let (_, failed) = crate::ext::pi::ext::start_deferred().await;
    for why in failed {
        connection.send_notification(SessionNotification::new(
            session_id.clone(),
            SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from(format!(
                "error: {why}\n"
            )))),
        ))?;
    }
    let generation = crate::ext::pi::ext::generation();
    let cwd = {
        let mut sessions = state.sessions.lock().await;
        let Some(entry) = sessions.get_mut(session_id.0.as_ref()) else {
            return Ok(());
        };
        if std::mem::replace(&mut entry.commands_generation, generation) == generation {
            return Ok(());
        }
        entry.cwd.clone()
    };
    advertise_commands(state, connection, session_id.clone(), &cwd)
}

async fn run_prompt(
    state: &State,
    args: PromptRequest,
    connection: &ConnectionTo<Client>,
) -> Result<PromptResponse, acp::Error> {
    let session_id = args.session_id.clone();
    drop(state.setting.lock().await);
    *state.prompting.lock().unwrap_or_else(|e| e.into_inner()) = Some(session_id.clone());
    let mut text = prompt_text(&args.prompt);
    // only an answer to the question goes ahead, not a `/ui` after other things
    if !text.trim_start().starts_with("/ui ") {
        *state.ui_asked.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    start_extensions(state, &session_id, connection).await?;
    // `!cmd` typed in the client, marked `"_meta": {"wizard": {"shell": true}}`: run as the
    // user's own `execute` call, through the same permission rules and hooks as the model's.
    let shell = wizard_flag(args.meta.as_ref(), "shell");
    // `/goal <text>` answers, then its goal is this prompt's turn.
    let mut goal_turn = false;
    if !shell && let Some(line) = command::command_line(&text) {
        let save = saves_default(args.meta.as_ref());
        let (response, then) = slash_command(state, &session_id, line, save, connection).await?;
        match then {
            Some(prompt) => (text, goal_turn) = (prompt, true),
            None => return Ok(response),
        }
    }

    // Short borrow of the sessions map: clone out the agent cell and cancel
    // handle, then release it so `cancel` can run during the turn.
    let (cwd, provider) = {
        let sessions = state.sessions.lock().await;
        let entry = sessions
            .get(session_id.0.as_ref())
            .ok_or_else(acp::Error::invalid_params)?;
        (entry.cwd.clone(), entry.selection.provider.clone())
    };
    // No key, no sign-in, or a local server that is down: say so now, with
    // what to do, instead of a request that cannot work.
    let blocked = crate::config::providers::blocked(
        &state.config(),
        &provider,
        &crate::config::providers::process_env,
    );
    if let Some(mut why) = blocked {
        if state.signs_in.load(Ordering::Relaxed) {
            why = crate::config::providers::in_place(why);
        }
        connection.send_notification(SessionNotification::new(
            session_id.clone(),
            SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from(why))),
        ))?;
        return Ok(PromptResponse::new(StopReason::EndTurn));
    }
    // The user's `/commands` expand here as they do in the terminal and in `-p`, and so do
    // `@file` references; a `/name` nothing runs is answered without a model call.
    let custom = crate::commands::load(&cwd);
    let answer_unknown = state.answer_unknown.load(Ordering::Relaxed);
    if let Some(name) =
        crate::commands::unknown(&text, &custom).filter(|_| answer_unknown && !shell && !goal_turn)
    {
        connection.send_notification(SessionNotification::new(
            session_id.clone(),
            SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from(format!(
                "Unknown slash command: {name}"
            )))),
        ))?;
        return Ok(PromptResponse::new(StopReason::EndTurn));
    }
    let prepared = if shell || goal_turn {
        crate::commands::Preprocessed::text_only(text)
    } else {
        crate::commands::preprocess(&text, &custom, &cwd)
    };

    let (agent_cell, cancel, board, stale_tools) = {
        let mut sessions = state.sessions.lock().await;
        let entry = sessions
            .get_mut(session_id.0.as_ref())
            .ok_or_else(acp::Error::invalid_params)?;
        // Something is being said in it now: the file stays.
        entry.unused_file = None;
        let generation = crate::ext::pi::ext::generation();
        let stale = entry.tools_generation != generation;
        entry.tools_generation = generation;
        (
            Arc::clone(&entry.agent),
            entry.cancel.clone(),
            Arc::clone(&entry.board),
            stale,
        )
    };
    // One turn at a time per session: a still-running turn keeps the lock.
    let mut agent = agent_cell
        .try_lock()
        .map_err(|_| acp::Error::internal_error())?;
    if stale_tools {
        let (client, hooks) = (Arc::clone(agent.client()), Arc::clone(agent.hooks()));
        match agent::build_tool_registry(&state.config(), &client, &hooks, state.mcp().await).await
        {
            Ok((registry, subagent_model)) => {
                agent.set_registry(registry);
                agent.bind_subagent_model(subagent_model);
            }
            Err(err) => tracing::warn!("acp: adding pi extension tools: {err:#}"),
        }
    }
    let board = state.subagent_rows.load(Ordering::Relaxed).then_some(board);
    let inbox = agent.inbox();
    // A steer that reached no turn is still here. The client saw it go
    // unread and has sent it again, as this prompt or one before it.
    inbox.take_user();
    if let Some(entry) = state.sessions.lock().await.get_mut(session_id.0.as_ref()) {
        entry.steer = Some(Arc::clone(&inbox));
        entry.busy.view = Some(agent.view().with_side(agent.side_question_context()));
    }
    let registry = agent.subagent_registry();

    let (update_tx, mut update_rx) = mpsc::unbounded_channel();
    let mut translator = Translator {
        session_id: session_id.clone(),
        updates: update_tx,
        next_call_id: Arc::clone(&state.next_call_id),
        open_calls: HashMap::new(),
        ask: true,
        questions: state.questions.load(Ordering::Relaxed),
        asked: HashMap::new(),
        reply_over: false,
    };

    // Pump session updates out while the turn runs, then respond. Closing the
    // translator (and its channel) ends the pump so the PromptResponse stays
    // ordered after every update.
    let pump = async {
        while let Some(out) = update_rx.recv().await {
            match out {
                Outgoing::Update(notification) => {
                    if let Err(err) = connection.send_notification(notification) {
                        tracing::warn!("acp: session update failed: {err}");
                        break;
                    }
                }
                // Sent from here so it lands after the tool call it is about; the
                // answer is awaited off the dispatch loop.
                Outgoing::Ask(request, gate) => {
                    let sent = connection.send_request(request);
                    let cancel = cancel.clone();
                    // a client that never answers is let go of when the turn is cancelled
                    let spawned = connection.spawn(async move {
                        let verdict = tokio::select! {
                            answer = sent.block_task() => plan_verdict(answer),
                            () = cancel.cancelled() => PlanVerdict::reject("the review was cancelled"),
                        };
                        let _ = gate.answer(verdict);
                        Ok(())
                    });
                    if let Err(err) = spawned {
                        tracing::warn!("acp: plan review request failed: {err}");
                    }
                }
                Outgoing::AskTool(request, gate) => {
                    let sent = connection.send_request(request);
                    let cancel = cancel.clone();
                    let spawned = connection.spawn(async move {
                        let answer = tokio::select! {
                            answer = sent.block_task() => tool_answer(answer),
                            () = cancel.cancelled() => PermissionAnswer::Deny { feedback: None },
                        };
                        let _ = gate.answer(answer);
                        Ok(())
                    });
                    if let Err(err) = spawned {
                        tracing::warn!("acp: permission request failed: {err}");
                    }
                }
                Outgoing::Interview(request, gate) => {
                    let sent = connection.send_request(request);
                    let cancel = cancel.clone();
                    let spawned = connection.spawn(async move {
                        let answers = tokio::select! {
                            answer = sent.block_task() => interview_answers(answer),
                            () = cancel.cancelled() => None,
                        };
                        let _ = gate.answer(answers);
                        Ok(())
                    });
                    if let Err(err) = spawned {
                        tracing::warn!("acp: interview request failed: {err}");
                    }
                }
                Outgoing::Subagents(rows) => send_rows(connection, &session_id, rows),
            }
        }
    };

    let turn = async {
        let (events_tx, mut events_rx) = mpsc::channel::<AgentEvent>(256);
        let mut forward = |event: AgentEvent| {
            if let Some(rows) = board.as_ref().and_then(|board| board.apply(&event)) {
                let _ = translator.updates.send(Outgoing::Subagents(rows));
            }
            translator.handle(event);
        };
        let (mut text, mut images, mut shell) = (prepared.text, prepared.images, shell);
        let result = loop {
            let result = {
                let events = events_tx.clone();
                let agent = &mut *agent;
                let run = async move {
                    if shell {
                        agent.run_shell(&text, events).await
                    } else {
                        agent.run_turn_with_images(&text, images, events).await
                    }
                };
                tokio::pin!(run);
                // Stream while the turn runs: the bounded channel back-pressures, so
                // draining concurrently is required. The turn ending is what stops
                // this, not the channel closing, because a background subagent keeps
                // a sender for as long as it runs.
                loop {
                    tokio::select! {
                        biased;
                        Some(event) = events_rx.recv() => forward(event),
                        result = &mut run => break result,
                    }
                }
            };
            while let Ok(event) = events_rx.try_recv() {
                forward(event);
            }
            // What the user wrote too late for that turn to read is one more turn.
            let unread = inbox.take_user();
            if unread.is_empty() || result.is_err() || cancel.is_cancelled() {
                break result;
            }
            for message in &unread {
                forward(AgentEvent::UserMessageRead(message.clone()));
            }
            (text, images, shell) = (unread.join("\n\n"), Vec::new(), false);
        };
        // No turn runs now, so a row still open is a background run or stale.
        if let Some(board) = &board {
            if let Some(rows) = board.settle(&registry) {
                let _ = translator.updates.send(Outgoing::Subagents(rows));
            }
            if board.running() {
                // A background run outlives the turn: go on reporting it.
                let (board, session, to) =
                    (Arc::clone(board), session_id.clone(), connection.clone());
                let tail = connection.spawn(async move {
                    while board.running()
                        && let Some(event) = events_rx.recv().await
                    {
                        if let Some(rows) = board.apply(&event) {
                            send_rows(&to, &session, rows);
                        }
                    }
                    Ok(())
                });
                if let Err(err) = tail {
                    tracing::warn!("acp: could not follow the background subagents: {err}");
                }
            }
        }
        drop(translator);
        result
    };

    let (result, ()) = tokio::join!(turn, pump);
    let provider = agent.active_provider();
    drop(agent);
    // Typed while the turn ran and changing what the agent is built from: run now.
    let waiting = match state.sessions.lock().await.get_mut(session_id.0.as_ref()) {
        Some(entry) => std::mem::take(&mut entry.busy.at_end),
        None => Vec::new(),
    };
    for (line, save) in waiting {
        run_slash_command(state, &session_id, &line, save, connection).await?;
    }
    let reason = result.map_err(|err| prompt_failed(err, &provider))?;
    Ok(PromptResponse::new(stop_reason(
        reason,
        cancel.is_cancelled(),
    )))
}

/// Run a `/command` prompt through the one dispatcher, against this session
/// only, and answer with what it said. No turn and no model call, except for
/// the commands whose whole point is one (`/btw`, `/compact`, `/evolve`).
///
/// A change to the model, effort, or permissions is also sent as a
/// `config_option_update`, so the client's pickers show what the session now
/// runs. With `save`, a provider, model or effort it picked is the default too.
async fn run_slash_command(
    state: &State,
    session_id: &SessionId,
    line: &str,
    save: bool,
    connection: &ConnectionTo<Client>,
) -> Result<PromptResponse, acp::Error> {
    Ok(slash_command(state, session_id, line, save, connection)
        .await?
        .0)
}

/// [`run_slash_command`], plus the prompt the command wants run as a turn
/// next (`/goal <text>`), for a caller that can run one.
async fn slash_command(
    state: &State,
    session_id: &SessionId,
    line: &str,
    save: bool,
    connection: &ConnectionTo<Client>,
) -> Result<(PromptResponse, Option<String>), acp::Error> {
    let line = &*crate::commands::short_provider(line, &state.config().providers);
    let id = session_id.0.to_string();
    let (agent_cell, selection, cwd, session, fusion) = {
        let sessions = state.sessions.lock().await;
        let entry = sessions.get(&id).ok_or_else(acp::Error::invalid_params)?;
        (
            Arc::clone(&entry.agent),
            entry.selection.clone(),
            entry.cwd.clone(),
            entry.session.clone(),
            entry.fusion,
        )
    };
    let Ok(mut agent) = agent_cell.try_lock() else {
        return Ok((
            run_during_turn(state, session_id, line, save, connection).await?,
            None,
        ));
    };

    let base = state.config();
    let mut providers_changed = false;
    let (mut answer, mut next, fusion, model_change, mut pick, goal_turn) =
        match crate::commands::SlashCommand::parse(line) {
            Some(Ok(parsed)) => {
                let mut surface = command::AcpSurface {
                    agent: &mut agent,
                    base: &base,
                    config: selection.apply(&base),
                    selection: selection.clone(),
                    mcp: state.mcp().await,
                    cwd: cwd.clone(),
                    fusion,
                    model_change: None,
                    pick: None,
                    base_change: None,
                    goal_turn: None,
                    signs_in: state.signs_in.load(Ordering::Relaxed),
                    sign_in: None,
                    look: state.look(&id, false).await,
                    out: String::new(),
                };
                crate::commands::surface::dispatch(parsed, &mut surface).await;
                if let Some((provider, force)) = surface.sign_in.take() {
                    ask_to_sign_in(connection, session_id, &provider, force)?;
                }
                if let Some(config) = surface.base_change.take() {
                    *state.config.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(config);
                    providers_changed = true;
                }
                (
                    surface.out,
                    surface.selection,
                    surface.fusion,
                    surface.model_change,
                    surface.pick,
                    surface.goal_turn,
                )
            }
            // The parser's own words: a bad argument, a usage line.
            Some(Err(message)) => (message, selection.clone(), fusion, None, None, None),
            None => (String::new(), selection.clone(), fusion, None, None, None),
        };

    // Still holding the old agent, so no turn starts on it mid-switch.
    let mut rebuilt = None;
    if let Some((provider, model)) = model_change {
        let mut switched = next.clone();
        switched.provider = provider;
        switched.model = model;
        // The same model on a provider that has a new key or address is another client.
        let same = switched == next;
        let line = if same && !providers_changed {
            format!("already on {}", next.model_id())
        } else {
            let build = build_session_agent(state, &switched, &cwd, session, Some(&mut *agent));
            match watched(state, connection, false, build).await {
                Ok(built) => {
                    let mut line = match same {
                        true => "this conversation uses it from now on".to_string(),
                        false => format!("switched to model {}", switched.model_id()),
                    };
                    if fusion {
                        line.push_str(" (fusion off)");
                    }
                    rebuilt = Some(built);
                    next = switched;
                    line
                }
                Err(err) => {
                    pick = None;
                    let why = err
                        .data
                        .as_ref()
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    format!("could not switch to {}: {why}", switched.model_id())
                }
            }
        };
        answer = match answer.is_empty() {
            true => line,
            false => format!("{answer}\n\n{line}"),
        };
    }
    let fusion = fusion && rebuilt.is_none();
    // A `/compact` the client cancelled ends as a cancelled prompt.
    let cancelled = matches!(
        crate::commands::SlashCommand::parse(line),
        Some(Ok(crate::commands::SlashCommand::Compact))
    ) && agent.cancel_handle().is_cancelled();
    {
        let mut sessions = state.sessions.lock().await;
        if let Some(entry) = sessions.get_mut(&id) {
            if let Some((agent, cancel)) = rebuilt {
                entry.agent = agent;
                entry.cancel = cancel;
            }
            entry.selection = next.clone();
            entry.fusion = fusion;
        }
    }
    drop(agent);
    state.watch_tasks_of(&id).await;

    if let Some(pick) = pick.filter(|_| save)
        && let Err(err) = state.save_default(&pick)
    {
        answer.push_str(&format!("\n\nerror: not saved as your default: {err:#}"));
    }
    if !answer.is_empty() {
        // Marked as one whole answer, so that a client which has sent several
        // commands does not run theirs together.
        let mut meta = Meta::new();
        meta.insert("wizard".into(), serde_json::json!({ "answer": true }));
        connection.send_notification(SessionNotification::new(
            session_id.clone(),
            SessionUpdate::AgentMessageChunk(
                ContentChunk::new(ContentBlock::from(answer)).meta(meta),
            ),
        ))?;
    }
    if next != selection || providers_changed {
        if providers_changed {
            refresh_catalog(state, &state.config()).await;
        }
        let options = state.config_options(&next).await;
        connection.send_notification(SessionNotification::new(
            session_id.clone(),
            SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(options)),
        ))?;
    }
    let reason = match cancelled {
        true => StopReason::Cancelled,
        false => StopReason::EndTurn,
    };
    Ok((PromptResponse::new(reason), goal_turn))
}

/// Have the client send `authenticate` for `provider`: the wait is its to
/// show and to end.
fn ask_to_sign_in(
    connection: &ConnectionTo<Client>,
    session_id: &SessionId,
    provider: &str,
    force: bool,
) -> Result<(), acp::Error> {
    let method = match provider {
        "chatgpt" => auth::CHATGPT_OAUTH,
        _ => auth::XAI_OAUTH,
    };
    let params = serde_json::json!({
        "sessionId": session_id,
        "methodId": method,
        "force": force,
    });
    connection.send_notification(UntypedMessage::new(SIGN_IN, params)?)
}

/// A `/command` typed while a turn holds the agent. The table in [`crate::commands`] says which
/// run now, on what the turn leaves in the open; which wait for the turn's end, recorded here and
/// run by the prompt that ends; and which the client holds back like a message, refused here.
async fn run_during_turn(
    state: &State,
    session_id: &SessionId,
    line: &str,
    save: bool,
    connection: &ConnectionTo<Client>,
) -> Result<PromptResponse, acp::Error> {
    use crate::commands::{DuringTurn, SlashCommand};
    let id = session_id.0.to_string();
    let turn_running =
        || acp::Error::invalid_request().data("a turn is running; send commands between turns");
    let say = |text: String| -> Result<PromptResponse, acp::Error> {
        // Marked, so a client does not take it for part of the answer the turn is writing.
        let mut meta = Meta::new();
        meta.insert("wizard".into(), serde_json::json!({ "command": true }));
        connection.send_notification(SessionNotification::new(
            session_id.clone(),
            SessionUpdate::AgentMessageChunk(
                ContentChunk::new(ContentBlock::from(text)).meta(meta),
            ),
        ))?;
        Ok(PromptResponse::new(StopReason::EndTurn))
    };
    let command = match SlashCommand::parse(line) {
        Some(Ok(command)) => command,
        Some(Err(message)) => return say(message),
        None => return Ok(PromptResponse::new(StopReason::EndTurn)),
    };
    match crate::commands::during_turn(command.name()) {
        DuringTurn::Wait => Err(turn_running()),
        DuringTurn::AtEnd => {
            let mut sessions = state.sessions.lock().await;
            let entry = sessions
                .get_mut(&id)
                .ok_or_else(acp::Error::invalid_params)?;
            entry.busy.at_end.push((line.to_string(), save));
            drop(sessions);
            say(format!("/{} runs when this turn ends", command.name()))
        }
        DuringTurn::Now => {
            let (view, selection, cwd, session) = {
                let sessions = state.sessions.lock().await;
                let entry = sessions.get(&id).ok_or_else(acp::Error::invalid_params)?;
                let view = entry.busy.view.clone().ok_or_else(turn_running)?;
                (
                    view,
                    entry.selection.clone(),
                    entry.cwd.clone(),
                    entry.session.clone(),
                )
            };
            let base = state.config();
            let mut surface = command::BusySurface {
                view: &view,
                config: selection.apply(&base),
                selection,
                session,
                cwd,
                look: state.look(&id, true).await,
                out: String::new(),
            };
            crate::commands::surface::dispatch(command, &mut surface).await;
            match surface.out.is_empty() {
                true => Ok(PromptResponse::new(StopReason::EndTurn)),
                false => say(surface.out),
            }
        }
    }
}

/// Map a `DoneReason` (plus whether the user cancelled) to the ACP stop
/// reason.
fn stop_reason(reason: DoneReason, cancelled: bool) -> StopReason {
    match reason {
        DoneReason::Completed => StopReason::EndTurn,
        DoneReason::MaxSteps => StopReason::MaxTurnRequests,
        // `Stopped` is a clean cancel or a mid-turn provider failure that was
        // already surfaced as an error message; the cancel handle disambiguates.
        DoneReason::Stopped if cancelled => StopReason::Cancelled,
        DoneReason::Stopped | DoneReason::TimeLimit | DoneReason::CircuitBreaker => {
            StopReason::EndTurn
        }
    }
}

/// Concatenate the text of a prompt's content blocks. Images/audio are not
/// advertised in `PromptCapabilities`, so a well-behaved client won't send
/// them; resource links are named inline.
fn prompt_text(blocks: &[ContentBlock]) -> String {
    let mut parts = Vec::new();
    for block in blocks {
        match block {
            ContentBlock::Text(text) => parts.push(text.text.clone()),
            ContentBlock::ResourceLink(link) => {
                parts.push(format!("[resource: {} ({})]", link.name, link.uri));
            }
            _ => {}
        }
    }
    parts.join("\n")
}

/// What a turn sends the client, in the order it happened.
enum Outgoing {
    Update(SessionNotification),
    /// A session's subagent rows; see [`subagents`].
    Subagents(Value),
    /// A plan waiting for review, and the gate its verdict goes back through.
    Ask(RequestPermissionRequest, PlanGate),
    /// A tool call waiting for approval, and the gate its answer goes back
    /// through.
    AskTool(RequestPermissionRequest, PermissionGate),
    /// The `interview` tool's questions, and the gate the answers go back through.
    Interview(RequestPermissionRequest, InterviewGate),
}

const ANSWER: &str = "answer";
const SKIP: &str = "skip";

/// Questions put to the client as a permission request on a call named
/// `interview`: the questions and their choices are its input, and the answers
/// come back in the response's `_meta.answers`, one per question.
fn interview_request(
    session: SessionId,
    call: String,
    questions: &[InterviewQuestion],
) -> RequestPermissionRequest {
    let questions: Vec<Value> = questions
        .iter()
        .map(|q| serde_json::json!({ "question": q.question, "options": q.options }))
        .collect();
    let call = ToolCallUpdate::new(
        ToolCallId::new(call),
        ToolCallUpdateFields::new()
            .title(crate::tools::interview::INTERVIEW_TOOL_NAME.to_string())
            .kind(ToolKind::Other)
            .raw_input(serde_json::json!({ "questions": questions })),
    );
    let options = vec![
        PermissionOption::new(ANSWER, "Answer", PermissionOptionKind::AllowOnce),
        PermissionOption::new(SKIP, "Skip", PermissionOptionKind::RejectOnce),
    ];
    RequestPermissionRequest::new(session, call, options)
}

/// The answers to [`interview_request`]. `None` (the questions declined) when
/// the person skipped them, the request was cancelled, or the client failed.
fn interview_answers(
    answer: Result<agent_client_protocol::schema::v1::RequestPermissionResponse, acp::Error>,
) -> Option<Vec<String>> {
    let response = answer.ok()?;
    match &response.outcome {
        RequestPermissionOutcome::Selected(picked) if picked.option_id.0.as_ref() == ANSWER => {}
        _ => return None,
    }
    let answers = response.meta.as_ref()?.get("answers")?.as_array()?;
    Some(
        answers
            .iter()
            .map(|a| a.as_str().unwrap_or_default().to_string())
            .collect(),
    )
}

/// pi extensions' `ctx.ui` dialogs, put to the session whose prompt came last
/// the way the `interview` tool's questions are, and their notes, said in it. Their
/// `sendUserMessage` goes to the client as [`MESSAGE_METHOD`].
fn listen_to_extensions(state: Arc<State>) {
    use crate::ext::pi::ext::ToUser;
    let (inbox, mut items) = mpsc::unbounded_channel();
    crate::ext::pi::ext::set_inbox(inbox);
    tokio::spawn(async move {
        while let Some(item) = items.recv().await {
            let connection = state
                .connection
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let session = state
                .prompting
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let (Some(connection), Some(session)) = (connection, session) else {
                if let ToUser::Ask(_, gate) = item {
                    gate.decline();
                }
                continue;
            };
            match item {
                ToUser::Ask(questions, gate) => {
                    let id = state.next_call_id.fetch_add(1, Ordering::Relaxed);
                    let request = interview_request(session, format!("call-{id}"), &questions);
                    let sent = connection.send_request(request);
                    let spawned = connection.spawn(async move {
                        let _ = gate.answer(interview_answers(sent.block_task().await));
                        Ok(())
                    });
                    if let Err(err) = spawned {
                        tracing::warn!("acp: extension dialog failed: {err}");
                    }
                }
                // A command's words come after its prompt has ended, so they are marked, and
                // a client shows them as a notice instead of text of a turn that isn't there.
                ToUser::Notice(text) => {
                    let mut meta = Meta::new();
                    meta.insert("wizard".into(), serde_json::json!({ "command": true }));
                    let chunk = ContentChunk::new(ContentBlock::from(format!("{text}\n")));
                    let _ = connection.send_notification(SessionNotification::new(
                        session,
                        SessionUpdate::AgentMessageChunk(chunk.meta(meta)),
                    ));
                }
                ToUser::Message(text) => {
                    let params = serde_json::json!({ "sessionId": session, "text": text });
                    let sent = UntypedMessage::new(MESSAGE_METHOD, params)
                        .and_then(|message| connection.send_notification(message));
                    if let Err(err) = sent {
                        tracing::warn!("acp: an extension's message was not sent: {err}");
                    }
                }
            }
        }
    });
}

const ALLOW_ONCE: &str = "allow";
const ALLOW_ALWAYS: &str = "allow-always";
const REJECT_ONCE: &str = "reject";
/// One todo item as an ACP plan entry.
fn plan_entry(item: crate::tools::todo::TodoItem) -> PlanEntry {
    use crate::tools::todo::TodoStatus;
    let status = match item.status {
        TodoStatus::Pending => PlanEntryStatus::Pending,
        TodoStatus::InProgress => PlanEntryStatus::InProgress,
        TodoStatus::Completed => PlanEntryStatus::Completed,
    };
    let mut entry = PlanEntry::new(item.content, PlanEntryPriority::Medium, status);
    if let Some(form) = item.active_form {
        let mut meta = Meta::new();
        meta.insert("active_form".to_string(), Value::String(form));
        entry = entry.meta(meta);
    }
    entry
}

const APPROVE_PLAN: &str = "approve";
const KEEP_PLANNING: &str = "keep-planning";

/// The client's answer to a plan review. A client that cannot ask (an error
/// back) gets what it had before the question existed: the plan goes ahead.
fn plan_verdict(
    answer: Result<agent_client_protocol::schema::v1::RequestPermissionResponse, acp::Error>,
) -> PlanVerdict {
    match answer {
        Ok(response) => {
            // On a turned down plan the typed text is the reason; on an approved one it rides
            // along with the approval.
            let typed = typed_feedback(response.meta.as_ref());
            match response.outcome {
                RequestPermissionOutcome::Selected(picked)
                    if picked.option_id.0.as_ref() == APPROVE_PLAN =>
                {
                    PlanVerdict {
                        approved: true,
                        feedback: typed.unwrap_or_default(),
                    }
                }
                RequestPermissionOutcome::Selected(_) => PlanVerdict::reject(
                    typed.unwrap_or_else(|| "the user wants to keep planning".to_string()),
                ),
                _ => PlanVerdict::reject("the review was cancelled"),
            }
        }
        Err(_) => PlanVerdict::approve(),
    }
}

/// What the person typed beside their answer, which a client sends as `_meta.feedback`.
fn typed_feedback(meta: Option<&Meta>) -> Option<String> {
    let typed = meta?.get("feedback")?.as_str()?.trim();
    (!typed.is_empty()).then(|| typed.to_string())
}

/// The client's answer to a tool approval. A client that errors cannot be
/// asked, so the call is refused the way a headless run refuses it.
fn tool_answer(
    answer: Result<agent_client_protocol::schema::v1::RequestPermissionResponse, acp::Error>,
) -> PermissionAnswer {
    match answer {
        Ok(response) => match response.outcome {
            RequestPermissionOutcome::Selected(picked) => match picked.option_id.0.as_ref() {
                ALLOW_ONCE => PermissionAnswer::Allow { remember: false },
                ALLOW_ALWAYS => PermissionAnswer::Allow { remember: true },
                // With a reason the model reads it and goes on; without one the turn stops.
                _ => PermissionAnswer::Deny {
                    feedback: typed_feedback(response.meta.as_ref()),
                },
            },
            _ => PermissionAnswer::Deny { feedback: None },
        },
        Err(_) => PermissionAnswer::Unavailable,
    }
}

/// One of wizard's own lines in the message stream: `[wizard] text`, with
/// `_meta.wizard.level` (`info` or `error`) telling a client which it is. The
/// prefix stays so a client that ignores the field still strips it and shows a
/// warning, as before.
fn wizard_chunk(text: &str, level: &str) -> SessionUpdate {
    let mut meta = Meta::new();
    meta.insert("wizard".into(), serde_json::json!({ "level": level }));
    SessionUpdate::AgentMessageChunk(
        ContentChunk::new(ContentBlock::from(format!("[wizard] {text}"))).meta(meta),
    )
}

/// Translates one turn's [`AgentEvent`] stream into ACP `session/update`
/// notifications, synthesizing stable tool-call ids.
struct Translator {
    session_id: SessionId,
    updates: mpsc::UnboundedSender<Outgoing>,
    next_call_id: Arc<AtomicU64>,
    /// Per tool name: a FIFO of (call id, args) from starts awaiting their
    /// finishes, the event stream carries no id tying the two together.
    open_calls: HashMap<String, VecDeque<(String, Value)>>,
    /// A finished plan is put to the client; off, it is approved here.
    ask: bool,
    /// The `interview` tool's questions are put to the client; off, declined.
    questions: bool,
    /// Ids handed out to approval requests, per tool, for the `ToolStarted`
    /// that follows to reuse: the client sees one call, not two.
    asked: HashMap<String, VecDeque<String>>,
    /// The last reply is complete: more text starts a paragraph of its own.
    reply_over: bool,
}

impl Translator {
    fn send(&self, update: SessionUpdate) {
        let _ = self.updates.send(Outgoing::Update(SessionNotification::new(
            self.session_id.clone(),
            update,
        )));
    }

    /// Put a finished plan to the client as a permission request on the
    /// `exit_plan` call that produced it.
    fn ask_about_plan(&mut self, plan: String, gate: PlanGate) {
        let id = self
            .open_calls
            .get(crate::tools::plan::EXIT_PLAN_TOOL_NAME)
            .and_then(|calls| calls.back())
            .map(|(id, _)| id.clone())
            .unwrap_or_else(|| self.alloc_call_id());
        let call = ToolCallUpdate::new(
            ToolCallId::new(id),
            ToolCallUpdateFields::new()
                .title("Ready to code?".to_string())
                .kind(ToolKind::SwitchMode)
                .raw_input(serde_json::json!({
                    "plan": plan,
                    "plan_file": crate::tools::plan::PLAN_FILE,
                })),
        );
        let options = vec![
            PermissionOption::new(
                APPROVE_PLAN,
                "Yes, proceed",
                PermissionOptionKind::AllowOnce,
            ),
            PermissionOption::new(
                KEEP_PLANNING,
                "No, keep planning",
                PermissionOptionKind::RejectOnce,
            ),
        ];
        let request = RequestPermissionRequest::new(self.session_id.clone(), call, options);
        if let Err(mpsc::error::SendError(Outgoing::Ask(_, gate))) =
            self.updates.send(Outgoing::Ask(request, gate))
        {
            let _ = gate.answer(PlanVerdict::approve());
        }
    }

    /// Put a tool approval to the client as a permission request on the call
    /// it is about.
    fn ask_about_tool(
        &mut self,
        tool: String,
        args: Value,
        offer: Option<crate::agent::permissions::Offer>,
        gate: PermissionGate,
    ) {
        let id = self.alloc_call_id();
        self.asked
            .entry(tool.clone())
            .or_default()
            .push_back(id.clone());
        let call = ToolCallUpdate::new(
            ToolCallId::new(id),
            ToolCallUpdateFields::new()
                .title(tool_title(&tool, &args))
                .kind(tool_kind(&tool))
                .raw_input(args),
        );
        let mut options = vec![PermissionOption::new(
            ALLOW_ONCE,
            "Yes",
            PermissionOptionKind::AllowOnce,
        )];
        if let Some(offer) = offer {
            options.push(PermissionOption::new(
                ALLOW_ALWAYS,
                offer.label,
                PermissionOptionKind::AllowAlways,
            ));
        }
        options.push(PermissionOption::new(
            REJECT_ONCE,
            "No",
            PermissionOptionKind::RejectOnce,
        ));
        let request = RequestPermissionRequest::new(self.session_id.clone(), call, options);
        if let Err(mpsc::error::SendError(Outgoing::AskTool(_, gate))) =
            self.updates.send(Outgoing::AskTool(request, gate))
        {
            let _ = gate.answer(PermissionAnswer::Unavailable);
        }
    }

    fn alloc_call_id(&self) -> String {
        let id = self.next_call_id.fetch_add(1, Ordering::Relaxed);
        format!("call-{id}")
    }

    fn handle(&mut self, event: AgentEvent) {
        match presented(event) {
            AgentEvent::ReplyEnded => self.reply_over = true,
            AgentEvent::TextDelta(mut text) => {
                // An editor appends chunks to one message until something
                // else comes between, and nothing does between two replies.
                if std::mem::take(&mut self.reply_over) {
                    text.insert_str(0, "\n\n");
                }
                self.send(SessionUpdate::AgentMessageChunk(ContentChunk::new(
                    ContentBlock::from(text),
                )));
            }
            AgentEvent::ThinkingDelta(text) => {
                self.send(SessionUpdate::AgentThoughtChunk(ContentChunk::new(
                    ContentBlock::from(text),
                )));
            }
            AgentEvent::ToolStarted { name, args } => {
                self.reply_over = false;
                let id = match self.asked.get_mut(&name).and_then(VecDeque::pop_front) {
                    Some(id) => id,
                    None => self.alloc_call_id(),
                };
                self.open_calls
                    .entry(name.clone())
                    .or_default()
                    .push_back((id.clone(), args.clone()));
                self.send(SessionUpdate::ToolCall(
                    ToolCall::new(ToolCallId::new(id), tool_title(&name, &args))
                        .kind(tool_kind(&name))
                        .status(ToolCallStatus::InProgress)
                        .raw_input(args),
                ));
            }
            AgentEvent::ToolOutputTail(tail) => {
                // Commands run one at a time, so the oldest open one is the one printing.
                let running = self
                    .open_calls
                    .iter()
                    .filter(|(name, _)| tool_kind(name) == ToolKind::Execute)
                    .find_map(|(_, calls)| calls.front());
                if let Some((id, _args)) = running {
                    let fields = ToolCallUpdateFields::new().content(vec![ToolCallContent::from(
                        truncate(&tail, TOOL_OUTPUT_CAP),
                    )]);
                    self.send(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                        ToolCallId::new(id.clone()),
                        fields,
                    )));
                }
            }
            AgentEvent::ToolFinished { name, output } => {
                // Pair to the matching start (FIFO per name); mint a fresh id if
                // somehow unpaired.
                let id = self
                    .open_calls
                    .get_mut(&name)
                    .and_then(|calls| calls.pop_front())
                    .map(|(id, _args)| id)
                    .unwrap_or_else(|| self.alloc_call_id());
                let status = if output.is_error {
                    ToolCallStatus::Failed
                } else {
                    ToolCallStatus::Completed
                };
                let text = truncate(&output.content, TOOL_OUTPUT_CAP);
                let fields = ToolCallUpdateFields::new()
                    .status(status)
                    .content(vec![ToolCallContent::from(text)]);
                let stopped = output.is_error && agent::cut_off(&name, &output.content);
                self.send(SessionUpdate::ToolCallUpdate(
                    ToolCallUpdate::new(ToolCallId::new(id), fields)
                        .meta(interrupted_meta(stopped)),
                ));
                // exit_plan only succeeds by leaving plan mode, approved or by omakase. Say so
                // the way `/plan` does, or a client that tracks plan mode from those notices
                // keeps showing it while the agent writes.
                if name == crate::tools::plan::EXIT_PLAN_TOOL_NAME && !output.is_error {
                    self.send(wizard_chunk("plan mode off", "info"));
                }
            }
            AgentEvent::Error(message) => self.send(wizard_chunk(&message, "error")),
            AgentEvent::Notice(message) => self.send(wizard_chunk(&message, "info")),
            // The model option still says what was picked, so what answers in
            // its place goes beside it, for a client that shows both.
            AgentEvent::ServedBy(model) => {
                let mut meta = Meta::new();
                meta.insert("wizard".into(), serde_json::json!({ "servedBy": model }));
                self.send(SessionUpdate::SessionInfoUpdate(
                    SessionInfoUpdate::new().meta(meta),
                ));
            }
            // A dead stream is re-generated from scratch, and the deltas above
            // have already left the building: an ACP client paints each chunk
            // as it arrives, so there is no partial buffer here to discard.
            // Saying so is the only honest move left: staying quiet welds the
            // abandoned attempt onto the front of its replacement, and the
            // editor shows the answer twice.
            AgentEvent::StreamRetrying => {
                self.send(SessionUpdate::AgentMessageChunk(ContentChunk::new(
                    ContentBlock::from(
                        "\n[wizard] the response stream dropped; it restarts below\n".to_string(),
                    ),
                )));
            }
            // `/plan` turns plan mode on over ACP too, and a finished plan waits
            // for a verdict: the client is asked. The interview tool's
            // questions go to a client that asked for them and are declined
            // for any other, so the turn cannot wedge on them.
            // The todo list goes out as an ACP plan: every update replaces the whole list. The
            // present-tense phrasing rides in `_meta.active_form`, for a client that shows it.
            AgentEvent::TodoUpdated(items) => self.send(SessionUpdate::Plan(Plan::new(
                items.into_iter().map(plan_entry).collect(),
            ))),
            // Only a client that steers (`STEER_METHOD`) ever gets this: its own
            // message, back at the point in the turn where the agent read it.
            AgentEvent::UserMessageRead(text) => self.send(SessionUpdate::UserMessageChunk(
                ContentChunk::new(ContentBlock::from(text)),
            )),
            AgentEvent::PlanReady { plan, gate } if self.ask => self.ask_about_plan(plan, gate),
            AgentEvent::PlanReady { gate, .. } => {
                gate.answer(PlanVerdict::approve());
            }
            AgentEvent::Interview { questions, gate } if self.questions => {
                let request =
                    interview_request(self.session_id.clone(), self.alloc_call_id(), &questions);
                if let Err(mpsc::error::SendError(Outgoing::Interview(_, gate))) =
                    self.updates.send(Outgoing::Interview(request, gate))
                {
                    gate.decline();
                }
            }
            AgentEvent::Interview { gate, .. } => {
                gate.decline();
            }
            AgentEvent::PermissionRequest {
                tool,
                args,
                offer,
                gate,
                ..
            } => self.ask_about_tool(tool, args, offer, gate),
            // v1 does not surface usage, context, images or background tasks to
            // the editor; the core text/thinking/tool stream is what an ACP client
            // renders. Subagent runs go to a client that asked, as rows, before an
            // event gets here; see [`subagents`]. Spelled out rather than caught by a
            // wildcard: a new event must break this match, so somebody decides
            // what an editor does with it instead of it vanishing here.
            AgentEvent::ToolDenied { .. }
            | AgentEvent::Images { .. }
            | AgentEvent::StepCompleted { .. }
            | AgentEvent::HookFired { .. }
            | AgentEvent::OmakaseProceeding { .. }
            | AgentEvent::Usage { .. }
            | AgentEvent::Reasoning { .. }
            | AgentEvent::ContextSize { .. }
            | AgentEvent::UltraGuidance { .. }
            | AgentEvent::TaskStarted { .. }
            | AgentEvent::TaskFinished { .. }
            | AgentEvent::SubagentStarted { .. }
            | AgentEvent::SubagentFinished { .. }
            | AgentEvent::SubagentRunStarted { .. }
            | AgentEvent::SubagentRunText { .. }
            | AgentEvent::SubagentRunToolStarted { .. }
            | AgentEvent::SubagentRunToolFinished { .. }
            | AgentEvent::SubagentRunImages { .. }
            | AgentEvent::SubagentRunStep { .. }
            | AgentEvent::SubagentRunDone { .. }
            | AgentEvent::CommandRequested(_)
            | AgentEvent::Done { .. } => {}
            // A shell command's console. ACP drives an editor, not a
            // terminal with a person typing into it, so this run's tool context
            // never declares `ConsoleAccess::Interactive` and no command ever
            // opens one. Named rather than wildcarded so that the day ACP grows
            // a place to type, somebody has to decide here.
            AgentEvent::ConsoleOpened { .. }
            | AgentEvent::ConsoleWaiting { .. }
            | AgentEvent::ConsoleOutput { .. }
            | AgentEvent::ConsoleClosed { .. } => {}
        }
    }
}

/// Classify a Wizard tool by name into an ACP tool kind (drives the editor's
/// tool-call iconography).
fn tool_kind(name: &str) -> ToolKind {
    match name {
        "read_file" | "list_files" | "git_status" | "git_diff" => ToolKind::Read,
        "write_file" | "edit_file" | "apply_patch" => ToolKind::Edit,
        "search_files" | "web_search" | "x_search" => ToolKind::Search,
        "execute" => ToolKind::Execute,
        "web_fetch" => ToolKind::Fetch,
        _ => ToolKind::Other,
    }
}

/// A one-line title for a tool call, preferring a path/command/query from its
/// arguments.
fn tool_title(name: &str, args: &Value) -> String {
    // `computer` has no path or command; its action and target are what a
    // reader of the thread wants to see.
    if name == crate::tools::computer::TOOL_NAME
        && let Some(action) = args.get("action").and_then(Value::as_str)
    {
        let xy = match (args.get("x"), args.get("y"), args.get("coordinate")) {
            (Some(x), Some(y), _) => Some((x.clone(), y.clone())),
            (_, _, Some(Value::Array(c))) if c.len() == 2 => Some((c[0].clone(), c[1].clone())),
            _ => None,
        };
        return match xy {
            Some((x, y)) => format!("{name}: {action} ({x}, {y})"),
            None => format!("{name}: {action}"),
        };
    }
    let detail = args
        .get("path")
        .and_then(Value::as_str)
        .or_else(|| args.get("command").and_then(Value::as_str))
        .or_else(|| args.get("query").and_then(Value::as_str))
        .or_else(|| args.get("url").and_then(Value::as_str));
    match detail {
        Some(detail) => format!("{name}: {detail}"),
        None => name.to_string(),
    }
}

/// Truncate `text` to at most `cap` bytes on a char boundary, marking the cut.
fn truncate(text: &str, cap: usize) -> String {
    if text.len() <= cap {
        return text.to_string();
    }
    let mut end = cap;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n… (truncated)", &text[..end])
}

/// Map any error into an ACP internal error. The whole cause chain rides in
/// `data`, which clients show beside the code: without it a signed-out
/// provider reaches the editor as a bare "Internal error", and the one line
/// that says to run `wizard --login` only lands in `~/.wizard/logs`.
fn internal<E: std::fmt::Display>(err: E) -> acp::Error {
    let detail = format!("{err:#}");
    tracing::warn!("acp: {detail}");
    acp::util::internal_error(detail)
}

/// A turn that ended in error. The turn has already put its detail and what to
/// do next in the transcript, so a failed model call is answered in the same
/// words, for a client to see that it says nothing new. A provider that refused
/// the key is answered as the authentication failure it is, not as an internal
/// one.
fn prompt_failed(err: anyhow::Error, config: &crate::config::ProviderConfig) -> acp::Error {
    let Some(provider) = err.downcast_ref::<crate::llm::ProviderError>() else {
        return internal(err);
    };
    tracing::warn!("acp: {err:#}");
    let mut detail = crate::llm::plain_error(&err);
    if let Some(advice) = crate::config::providers::advice(&err, config) {
        detail = format!("{detail}\n{advice}");
    }
    match provider.status {
        Some(401 | 403) => acp::Error::auth_required().data(detail),
        _ => acp::util::internal_error(detail),
    }
}

// ---------------------------------------------------------------------------
// Registration
// ---------------------------------------------------------------------------

/// The ACP server, as a plugin.
///
/// The registration sits at the bottom of this file rather than in a
/// `plugin.rs` beside it, which is where a reader looks.
pub struct AcpPlugin {
    manifest: PluginManifest,
}

impl AcpPlugin {
    pub fn new() -> Self {
        Self {
            manifest: PluginManifest {
                name: "acp".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                description: "`wizard acp`: an Agent Client Protocol server over stdio, for \
                              editors that embed Wizard"
                    .to_string(),
                // Everything a headless agent can do, because that is what a
                // `session/new` builds, and this surface runs its tools with
                // no per-action approval gate by default, so the process does its
                // own file and shell I/O. `Ui` is the transcript: every agent event becomes
                // a `session/update` the editor paints.
                //
                // Declared, not enforced.
                capabilities: vec![
                    Capability::Filesystem,
                    Capability::Process,
                    Capability::Network,
                    Capability::Model,
                    Capability::Ui,
                    Capability::Agent,
                ],
                optional_deps: Vec::new(),
                ..Default::default()
            },
        }
    }
}

impl Default for AcpPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl Plugin for AcpPlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    /// Registers nothing: `wizard acp` calls [`run`] directly.
    fn apply(&self, _ctx: &mut Ctx) -> anyhow::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::schema::v1::{ResourceLink, SelectedPermissionOutcome};
    use serde_json::json;

    #[test]
    fn prompt_text_joins_text_and_names_resource_links() {
        let blocks = vec![
            ContentBlock::from("first line".to_string()),
            ContentBlock::ResourceLink(ResourceLink::new("main.rs", "file:///main.rs")),
            ContentBlock::from("second line".to_string()),
        ];
        assert_eq!(
            prompt_text(&blocks),
            "first line\n[resource: main.rs (file:///main.rs)]\nsecond line"
        );
    }

    #[test]
    fn a_claude_name_goes_out_as_the_tool_it_stands_for() {
        let call = llm::ToolCall::new("Write", json!({ "file_path": "a.txt", "content": "a\n" }));
        let message = ChatMessage::new(Role::Assistant, vec![llm::ContentBlock::ToolUse(call)]);
        let sent = serde_json::to_value(history_updates(&[message])).unwrap();
        assert_eq!(sent[0]["title"], "write_file: a.txt");
        assert_eq!(sent[0]["kind"], "edit");
        assert_eq!(sent[0]["rawInput"]["path"], "a.txt");
    }

    #[test]
    fn tool_kind_classifies_the_native_tools() {
        assert_eq!(tool_kind("read_file"), ToolKind::Read);
        assert_eq!(tool_kind("edit_file"), ToolKind::Edit);
        assert_eq!(tool_kind("execute"), ToolKind::Execute);
        assert_eq!(tool_kind("web_fetch"), ToolKind::Fetch);
        assert_eq!(tool_kind("some_mcp_tool"), ToolKind::Other);
    }

    #[test]
    fn tool_title_prefers_a_detail_argument() {
        assert_eq!(
            tool_title("read_file", &json!({ "path": "src/main.rs" })),
            "read_file: src/main.rs"
        );
        assert_eq!(
            tool_title("execute", &json!({ "command": "cargo test" })),
            "execute: cargo test"
        );
        assert_eq!(tool_title("todo", &json!({})), "todo");
        assert_eq!(
            tool_title(
                "computer",
                &json!({ "action": "left_click", "x": 5, "y": 6 })
            ),
            "computer: left_click (5, 6)"
        );
        assert_eq!(
            tool_title("computer", &json!({ "action": "screenshot" })),
            "computer: screenshot"
        );
    }

    #[test]
    fn stop_reason_maps_done_reasons() {
        assert_eq!(
            stop_reason(DoneReason::Completed, false),
            StopReason::EndTurn
        );
        assert_eq!(
            stop_reason(DoneReason::Stopped, true),
            StopReason::Cancelled
        );
        assert_eq!(
            stop_reason(DoneReason::MaxSteps, false),
            StopReason::MaxTurnRequests
        );
    }

    /// The editor paints every delta the moment it arrives, so a retried
    /// stream cannot be un-rendered: the translator has to say the response
    /// restarts, or the abandoned attempt reads as the first half of the
    /// answer.
    #[test]
    fn stream_retrying_tells_the_editor_the_response_restarts() {
        let (updates, mut rx) = mpsc::unbounded_channel();
        let mut translator = Translator {
            session_id: SessionId::new("session-1"),
            updates,
            next_call_id: Arc::new(AtomicU64::new(1)),
            open_calls: HashMap::new(),
            ask: true,
            questions: false,
            asked: HashMap::new(),
            reply_over: false,
        };
        translator.handle(AgentEvent::StreamRetrying);
        let Ok(Outgoing::Update(notification)) = rx.try_recv() else {
            panic!("expected one update");
        };

        let SessionUpdate::AgentMessageChunk(chunk) = notification.update else {
            panic!("expected an assistant message chunk");
        };
        let ContentBlock::Text(text) = chunk.content else {
            panic!("expected text content");
        };
        assert!(text.text.contains("restarts below"), "{}", text.text);
    }

    /// A finished plan goes to the client as a permission request on the
    /// exit_plan call, after the call itself, and nothing answers it here.
    #[test]
    fn a_finished_plan_is_put_to_the_client() {
        let (updates, mut rx) = mpsc::unbounded_channel();
        let mut translator = Translator {
            session_id: SessionId::new("session-1"),
            updates,
            next_call_id: Arc::new(AtomicU64::new(1)),
            open_calls: HashMap::new(),
            ask: true,
            questions: false,
            asked: HashMap::new(),
            reply_over: false,
        };
        translator.handle(AgentEvent::ToolStarted {
            name: crate::tools::plan::EXIT_PLAN_TOOL_NAME.to_string(),
            args: serde_json::json!({ "plan": "1. edit main.rs" }),
        });
        let (gate, mut verdict) = PlanGate::open();
        translator.handle(AgentEvent::PlanReady {
            plan: "1. edit main.rs".to_string(),
            gate,
        });
        let Ok(Outgoing::Update(started)) = rx.try_recv() else {
            panic!("the tool call goes first");
        };
        let SessionUpdate::ToolCall(call) = started.update else {
            panic!("expected the exit_plan call");
        };
        let Ok(Outgoing::Ask(request, gate)) = rx.try_recv() else {
            panic!("then the question");
        };
        assert_eq!(request.tool_call.tool_call_id, call.tool_call_id);
        let ids: Vec<_> = request
            .options
            .iter()
            .map(|o| o.option_id.0.to_string())
            .collect();
        assert_eq!(ids, [APPROVE_PLAN, KEEP_PLANNING]);
        assert!(verdict.try_recv().is_err(), "nobody answered yet");
        assert!(gate.answer(PlanVerdict::reject("no")));
        assert!(!verdict.try_recv().expect("the verdict").approved);
    }

    /// The interview tool's questions reach a client that asked for them, and
    /// its answers come back to the tool; any other client has them declined.
    #[test]
    fn interview_questions_go_to_a_client_that_asked() {
        for asked in [true, false] {
            let (updates, mut rx) = mpsc::unbounded_channel();
            let mut translator = Translator {
                session_id: SessionId::new("session-1"),
                updates,
                next_call_id: Arc::new(AtomicU64::new(1)),
                open_calls: HashMap::new(),
                ask: true,
                questions: asked,
                asked: HashMap::new(),
                reply_over: false,
            };
            let (gate, answers) = InterviewGate::open();
            let questions = vec![InterviewQuestion {
                question: "Which database?".to_string(),
                options: vec!["sqlite".to_string(), "postgres".to_string()],
            }];
            translator.handle(AgentEvent::Interview { questions, gate });
            let mut answers = answers;
            if !asked {
                assert_eq!(answers.try_recv().expect("declined"), None);
                continue;
            }
            let Ok(Outgoing::Interview(request, gate)) = rx.try_recv() else {
                panic!("the questions go to the client");
            };
            assert_eq!(request.tool_call.fields.title.as_deref(), Some("interview"));
            let input = request.tool_call.fields.raw_input.expect("input");
            assert_eq!(input["questions"][0]["question"], "Which database?");
            assert_eq!(input["questions"][0]["options"][1], "postgres");
            let mut response = agent_client_protocol::schema::v1::RequestPermissionResponse::new(
                RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(ANSWER)),
            );
            response.meta = Some(Meta::from_iter([(
                "answers".to_string(),
                serde_json::json!(["postgres"]),
            )]));
            gate.answer(interview_answers(Ok(response)));
            assert_eq!(
                answers.try_recv().expect("answered"),
                Some(vec!["postgres".to_string()])
            );
        }
        let skipped = agent_client_protocol::schema::v1::RequestPermissionResponse::new(
            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(SKIP)),
        );
        assert_eq!(interview_answers(Ok(skipped)), None);
    }

    /// The todo list goes out as an ACP plan, the in-progress phrasing in `_meta.active_form`.
    #[test]
    fn a_todo_update_is_sent_as_a_plan() {
        use crate::tools::todo::{TodoItem, TodoStatus};
        let (updates, mut rx) = mpsc::unbounded_channel();
        let mut translator = Translator {
            session_id: SessionId::new("session-1"),
            updates,
            next_call_id: Arc::new(AtomicU64::new(1)),
            open_calls: HashMap::new(),
            ask: true,
            questions: false,
            asked: HashMap::new(),
            reply_over: false,
        };
        let item = |content: &str, status, form: Option<&str>| TodoItem {
            content: content.to_string(),
            status,
            active_form: form.map(str::to_string),
        };
        translator.handle(AgentEvent::TodoUpdated(vec![
            item(
                "Run the tests",
                TodoStatus::InProgress,
                Some("Running the tests"),
            ),
            item("Ship it", TodoStatus::Pending, None),
        ]));
        let Ok(Outgoing::Update(n)) = rx.try_recv() else {
            panic!("a plan update");
        };
        let SessionUpdate::Plan(plan) = n.update else {
            panic!("expected a plan");
        };
        assert_eq!(plan.entries.len(), 2);
        assert_eq!(plan.entries[0].status, PlanEntryStatus::InProgress);
        let form = |i: usize| {
            plan.entries[i]
                .meta
                .as_ref()
                .and_then(|m| m.get("active_form"))
                .and_then(Value::as_str)
        };
        assert_eq!(form(0), Some("Running the tests"));
        assert_eq!(form(1), None);
    }

    /// Leaving plan mode through exit_plan is announced like `/plan off`; a plan that was
    /// sent back leaves plan mode on and says nothing.
    #[test]
    fn an_approved_plan_says_plan_mode_is_off() {
        let (updates, mut rx) = mpsc::unbounded_channel();
        let mut translator = Translator {
            session_id: SessionId::new("session-1"),
            updates,
            next_call_id: Arc::new(AtomicU64::new(1)),
            open_calls: HashMap::new(),
            ask: true,
            questions: false,
            asked: HashMap::new(),
            reply_over: false,
        };
        let mut texts = |output: crate::tools::ToolOutput| {
            translator.handle(AgentEvent::ToolStarted {
                name: crate::tools::plan::EXIT_PLAN_TOOL_NAME.to_string(),
                args: serde_json::json!({ "plan": "1. edit main.rs" }),
            });
            translator.handle(AgentEvent::ToolFinished {
                name: crate::tools::plan::EXIT_PLAN_TOOL_NAME.to_string(),
                output,
            });
            let mut texts = Vec::new();
            while let Ok(Outgoing::Update(n)) = rx.try_recv() {
                if let SessionUpdate::AgentMessageChunk(chunk) = n.update
                    && let ContentBlock::Text(t) = chunk.content
                {
                    texts.push(t.text);
                }
            }
            texts
        };
        assert_eq!(
            texts(crate::tools::ToolOutput::ok(
                "Plan approved — proceed to execute it."
            )),
            ["[wizard] plan mode off"]
        );
        assert!(texts(crate::tools::ToolOutput::error("the plan was not accepted")).is_empty());
    }

    #[test]
    fn a_running_commands_output_goes_to_its_call() {
        let (updates, mut rx) = mpsc::unbounded_channel();
        let mut translator = Translator {
            session_id: SessionId::new("session-1"),
            updates,
            next_call_id: Arc::new(AtomicU64::new(1)),
            open_calls: HashMap::new(),
            ask: true,
            questions: false,
            asked: HashMap::new(),
            reply_over: false,
        };
        translator.handle(AgentEvent::ToolStarted {
            name: "execute".into(),
            args: serde_json::json!({"command": "make"}),
        });
        translator.handle(AgentEvent::ToolOutputTail("cc -c a.c\n".into()));
        let mut seen = Vec::new();
        while let Ok(Outgoing::Update(n)) = rx.try_recv() {
            seen.push(serde_json::to_value(n.update).unwrap());
        }
        assert_eq!(seen[1]["sessionUpdate"], "tool_call_update");
        assert_eq!(seen[1]["toolCallId"], seen[0]["toolCallId"]);
        assert_eq!(seen[1]["content"][0]["content"]["text"], "cc -c a.c\n");
        assert!(seen[1]["status"].is_null(), "it is still running");
    }

    /// A notice and an error share the `[wizard]` prefix; `_meta.wizard.level` is what tells a
    /// client which one it holds.
    #[test]
    fn notices_and_errors_carry_their_level() {
        let (updates, mut rx) = mpsc::unbounded_channel();
        let mut translator = Translator {
            session_id: SessionId::new("session-1"),
            updates,
            next_call_id: Arc::new(AtomicU64::new(1)),
            open_calls: HashMap::new(),
            ask: true,
            questions: false,
            asked: HashMap::new(),
            reply_over: false,
        };
        translator.handle(AgentEvent::Notice("elided 2 results".into()));
        translator.handle(AgentEvent::Error("401 bad key".into()));
        let mut seen = Vec::new();
        while let Ok(Outgoing::Update(n)) = rx.try_recv() {
            if let SessionUpdate::AgentMessageChunk(chunk) = n.update
                && let ContentBlock::Text(t) = &chunk.content
            {
                let level = chunk
                    .meta
                    .as_ref()
                    .and_then(|m| m["wizard"]["level"].as_str());
                seen.push((t.text.clone(), level.map(str::to_string)));
            }
        }
        assert_eq!(
            seen,
            [
                (
                    "[wizard] elided 2 results".to_string(),
                    Some("info".to_string())
                ),
                (
                    "[wizard] 401 bad key".to_string(),
                    Some("error".to_string())
                ),
            ]
        );
    }

    #[test]
    fn plan_review_answers_map_to_verdicts() {
        use agent_client_protocol::schema::v1::{
            RequestPermissionResponse, SelectedPermissionOutcome,
        };
        let pick = |id: &str| {
            Ok(RequestPermissionResponse::new(
                RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(id.to_string())),
            ))
        };
        assert!(plan_verdict(pick(APPROVE_PLAN)).approved);
        assert!(!plan_verdict(pick(KEEP_PLANNING)).approved);

        // A tool turned down with a reason hands the model that reason.
        let mut denied = pick(REJECT_ONCE).unwrap();
        denied.meta = Some(Meta::from_iter([(
            "feedback".to_string(),
            json!(" use trash "),
        )]));
        assert_eq!(
            tool_answer(Ok(denied)),
            PermissionAnswer::Deny {
                feedback: Some("use trash".to_string())
            }
        );
        assert_eq!(
            tool_answer(pick(REJECT_ONCE)),
            PermissionAnswer::Deny { feedback: None }
        );
        let mut typed = pick(KEEP_PLANNING).unwrap();
        let mut meta = Meta::new();
        meta.insert("feedback".to_string(), json!(" use tabs "));
        typed.meta = Some(meta);
        let verdict = plan_verdict(Ok(typed));
        assert!(!verdict.approved);
        assert_eq!(verdict.feedback, "use tabs");
        let mut approved = pick(APPROVE_PLAN).unwrap();
        let mut meta = Meta::new();
        meta.insert("feedback".to_string(), json!("mind the tests"));
        approved.meta = Some(meta);
        let verdict = plan_verdict(Ok(approved));
        assert!(verdict.approved);
        assert_eq!(verdict.feedback, "mind the tests");
        assert!(
            !plan_verdict(Ok(RequestPermissionResponse::new(
                RequestPermissionOutcome::Cancelled
            )))
            .approved
        );
        assert!(
            plan_verdict(Err(acp::Error::method_not_found())).approved,
            "a client that cannot ask keeps the old behaviour"
        );
    }

    /// A loaded session replays in order: the user's words, the model's
    /// reasoning and reply, and each tool call closed by its result under the
    /// same id. System notes are the agent's bookkeeping, not transcript.
    #[test]
    fn history_updates_replay_the_transcript_in_order() {
        let mut call = llm::ToolCall::new("read_file", json!({ "path": "src/main.rs" }));
        call.id = "toolu_1".to_string();
        let mut thought = ChatMessage::assistant_turn("", Vec::new(), vec![call]);
        thought
            .content
            .insert(0, llm::ContentBlock::thinking("look first", None));
        let history = vec![
            ChatMessage::system("compacted context"),
            ChatMessage::user("what does main do?"),
            thought,
            ChatMessage::tool_result("toolu_1", "read_file", "fn main() {}"),
            ChatMessage::assistant("It is empty."),
        ];

        let updates = history_updates(&history);
        assert_eq!(updates.len(), 5, "{updates:?}");
        let text = |chunk: &ContentChunk| match &chunk.content {
            ContentBlock::Text(text) => text.text.clone(),
            other => panic!("expected text, got {other:?}"),
        };
        let SessionUpdate::UserMessageChunk(chunk) = &updates[0] else {
            panic!("expected the user message first: {:?}", updates[0]);
        };
        assert_eq!(text(chunk), "what does main do?");
        let SessionUpdate::AgentThoughtChunk(chunk) = &updates[1] else {
            panic!("expected the reasoning: {:?}", updates[1]);
        };
        assert_eq!(text(chunk), "look first");
        let SessionUpdate::ToolCall(call) = &updates[2] else {
            panic!("expected the tool call: {:?}", updates[2]);
        };
        assert_eq!(call.tool_call_id, ToolCallId::new("history-toolu_1"));
        assert_eq!(call.title, "read_file: src/main.rs");
        assert_eq!(call.kind, ToolKind::Read);
        let SessionUpdate::ToolCallUpdate(result) = &updates[3] else {
            panic!("expected the tool result: {:?}", updates[3]);
        };
        assert_eq!(result.tool_call_id, call.tool_call_id);
        assert_eq!(result.fields.status, Some(ToolCallStatus::Completed));
        let SessionUpdate::AgentMessageChunk(chunk) = &updates[4] else {
            panic!("expected the reply last: {:?}", updates[4]);
        };
        assert_eq!(text(chunk), "It is empty.");
    }

    #[test]
    fn history_updates_replay_a_shell_command_as_it_showed() {
        let history = vec![ChatMessage::user(
            "<bash-input>echo hiya</bash-input>\n<bash-output>hiya</bash-output>",
        )];
        let updates = history_updates(&history);
        let [
            SessionUpdate::UserMessageChunk(said),
            SessionUpdate::ToolCall(call),
            SessionUpdate::ToolCallUpdate(result),
        ] = &updates[..]
        else {
            panic!("expected the command, its call and its output: {updates:?}");
        };
        assert_eq!(said.content, ContentBlock::from("!echo hiya".to_string()));
        assert_eq!(call.raw_input, Some(json!({ "command": "echo hiya" })));
        assert_eq!(result.tool_call_id, call.tool_call_id);
        assert_eq!(
            result.fields.content,
            Some(vec![ToolCallContent::from("hiya".to_string())])
        );
    }

    /// A call that worked and printed `Error: ` replays as completed: the
    /// stored flag decides, not the text.
    #[test]
    fn history_updates_trust_the_flag_over_the_text() {
        let mut call = llm::ToolCall::new("execute", json!({ "command": "echo 'Error: x'" }));
        call.id = "toolu_3".to_string();
        let mut result = ChatMessage::tool_result("toolu_3", "execute", "Error: x");
        if let llm::ContentBlock::ToolResult(block) = &mut result.content[0] {
            block.is_error = Some(false);
        }
        let history = vec![
            ChatMessage::user("run it"),
            ChatMessage::assistant_turn("", Vec::new(), vec![call]),
            result,
        ];
        let updates = history_updates(&history);
        let SessionUpdate::ToolCallUpdate(update) = &updates[2] else {
            panic!("expected the tool result: {:?}", updates[2]);
        };
        assert_eq!(update.fields.status, Some(ToolCallStatus::Completed));
    }

    #[test]
    fn history_updates_mark_a_reply_that_was_cut_off() {
        let history = [
            ChatMessage::user("hello"),
            ChatMessage::assistant_turn("It was a dark and", Vec::new(), Vec::new()),
            ChatMessage::user(crate::agent::session::INTERRUPTED_REPLY),
        ];
        let updates = serde_json::to_value(history_updates(&history)).expect("serialize");
        let updates = updates.as_array().expect("updates");
        assert_eq!(updates.len(), 2, "the note is for the model: {updates:?}");
        assert_eq!(updates[1]["_meta"]["wizard"]["interrupted"], true);
    }

    /// The placeholder for a call a killed run never answered carries no flag.
    #[test]
    fn history_updates_mark_an_interrupted_call_failed() {
        let mut call = llm::ToolCall::new("execute", json!({ "command": "sleep 600" }));
        call.id = "toolu_4".to_string();
        let mut history = vec![
            ChatMessage::user("run it"),
            ChatMessage::assistant_turn("", Vec::new(), vec![call]),
        ];
        crate::agent::session::repair_dangling_tool_calls(&mut history);
        let updates = history_updates(&history);
        let SessionUpdate::ToolCallUpdate(update) = &updates[2] else {
            panic!("expected the tool result: {:?}", updates[2]);
        };
        assert_eq!(update.fields.status, Some(ToolCallStatus::Failed));
    }

    /// A stopped subagent is said to be stopped, not only worded as it: a client need not
    /// know the words.
    #[test]
    fn history_updates_say_which_calls_were_stopped() {
        for (said, stopped) in [
            (
                "Error: tool 'spawn_subagent' failed: cancelled: the last thing it reported was:\nhm",
                true,
            ),
            ("Error: tool 'spawn_subagent' failed: cancelled", true),
            (crate::agent::session::INTERRUPTED_TOOL_RESULT, true),
            (
                "Error: tool 'spawn_subagent' failed: subagent 'worker' chat failed",
                false,
            ),
        ] {
            let mut call = llm::ToolCall::new("spawn_subagent", json!({}));
            call.id = "toolu_5".to_string();
            let history = vec![
                ChatMessage::assistant_turn("", Vec::new(), vec![call]),
                ChatMessage::tool_result("toolu_5", "spawn_subagent", said),
            ];
            let updates = history_updates(&history);
            let SessionUpdate::ToolCallUpdate(update) = updates.last().expect("a result") else {
                panic!("expected the tool result: {updates:?}");
            };
            assert_eq!(update.meta, interrupted_meta(stopped), "{said}");
        }
    }

    /// A call that failed replays as failed, not as one that worked.
    #[test]
    fn history_updates_keep_a_failed_call_failed() {
        let mut call = llm::ToolCall::new("edit_file", json!({ "path": "main.rs" }));
        call.id = "toolu_2".to_string();
        let history = vec![
            ChatMessage::user("edit it"),
            ChatMessage::assistant_turn("", Vec::new(), vec![call]),
            ChatMessage::tool_result("toolu_2", "edit_file", "Error: old_string not found"),
        ];
        let updates = history_updates(&history);
        let SessionUpdate::ToolCallUpdate(result) = &updates[2] else {
            panic!("expected the tool result: {:?}", updates[2]);
        };
        assert_eq!(result.fields.status, Some(ToolCallStatus::Failed));
    }

    fn listed(id: &str, cwd: &str, title: &str) -> ListedSession {
        ListedSession {
            key: id.to_string(),
            id: id.to_string(),
            cwd: cwd.to_string(),
            title: title.to_string(),
            updated_at: None,
        }
    }

    /// Editors page through history by cursor, scoped to the open project.
    #[test]
    fn session_list_pages_newest_first_within_the_requested_cwd() {
        let sessions: Vec<ListedSession> = (0..SESSION_LIST_PAGE + 3)
            .rev()
            .map(|n| listed(&format!("2026-09-22T10-{n:02}-00"), "/repo", "prompt"))
            .chain([listed("2026-09-22T09-00-00", "/elsewhere", "other project")])
            .collect();
        let ids = |infos: &[SessionInfo]| {
            infos
                .iter()
                .map(|info| info.session_id.0.to_string())
                .collect::<Vec<_>>()
        };

        let (first, cursor) = session_list_page(
            sessions.iter().map(|s| listed(&s.id, &s.cwd, &s.title)),
            Some(Path::new("/repo")),
            None,
        );
        assert_eq!(first.len(), SESSION_LIST_PAGE);
        assert_eq!(
            ids(&first)[0],
            format!("2026-09-22T10-{:02}-00", SESSION_LIST_PAGE + 2)
        );
        let cursor = cursor.expect("a second page");

        let (second, next) = session_list_page(
            sessions.iter().map(|s| listed(&s.id, &s.cwd, &s.title)),
            Some(Path::new("/repo")),
            Some(&cursor),
        );
        assert_eq!(
            ids(&second),
            [
                "2026-09-22T10-02-00",
                "2026-09-22T10-01-00",
                "2026-09-22T10-00-00"
            ]
        );
        assert_eq!(next, None);

        // Without a cwd every project's sessions are listed.
        let (all, _) = session_list_page(
            sessions.iter().map(|s| listed(&s.id, &s.cwd, &s.title)),
            None,
            Some("2026-09-22T10-00-00"),
        );
        assert_eq!(ids(&all), ["2026-09-22T09-00-00"]);
    }

    #[test]
    fn session_list_keys_sort_by_last_write_then_id() {
        let at = |secs| std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        assert!(list_key(at(2), "2026-01-01") > list_key(at(1), "2026-02-02"));
        assert!(list_key(at(10), "a") > list_key(at(9), "b"));
        assert!(list_key(at(1), "x-002") > list_key(at(1), "x"));
    }

    #[test]
    fn session_titles_are_trimmed_and_capped() {
        assert_eq!(truncate_title("  fix the build \n"), "fix the build");
        let long = "é".repeat(SESSION_TITLE_CHARS + 5);
        let title = truncate_title(&long);
        assert_eq!(title.chars().count(), SESSION_TITLE_CHARS + 1);
        assert!(title.ends_with('…'));
    }

    #[test]
    fn only_a_header_only_session_file_counts_as_unused() {
        let dir = tempfile::tempdir().unwrap();
        let session = Session::create_in(dir.path(), dir.path()).unwrap();
        assert!(session_file_unused(session.path()));
        session.append(&ChatMessage::user("hello")).unwrap();
        assert!(!session_file_unused(session.path()));
        // A file that is gone or unreadable is never "unused": nothing to delete.
        assert!(!session_file_unused(&dir.path().join("missing.jsonl")));
    }

    #[test]
    fn session_ids_cannot_leave_the_sessions_directory() {
        for id in [
            "2026-09-22T13-08-00",
            "2026-09-22T13-08-00-002",
            "imported_a1.b2",
        ] {
            assert!(is_session_id(id), "{id}");
        }
        for id in [
            "",
            ".",
            "..",
            "../config",
            "a/b",
            "a\\b",
            ".hidden",
            "/etc/passwd",
        ] {
            assert!(!is_session_id(id), "{id}");
        }
    }

    #[test]
    fn truncate_marks_the_cut_and_respects_boundaries() {
        assert_eq!(truncate("short", 100), "short");
        let long = "a".repeat(9000);
        let cut = truncate(&long, TOOL_OUTPUT_CAP);
        assert!(cut.ends_with("… (truncated)"));
        assert!(cut.len() < long.len());
    }

    /// A refused key is an authentication failure with what to do about it,
    /// not an internal error; anything else stays internal.
    #[test]
    fn a_refused_key_is_an_auth_error() {
        let refused: anyhow::Error = crate::llm::ProviderError::http(401, "bad key").into();
        let provider = crate::config::ProviderConfig {
            name: "fake".to_string(),
            kind: crate::llm::registry::ProviderKind::OPENAI,
            ..crate::config::ProviderConfig::default()
        };
        let err = prompt_failed(refused, &provider);
        assert_eq!(err.code, acp::ErrorCode::AuthRequired);
        let data = err.data.expect("detail rides in data").to_string();
        assert!(
            data.contains("bad key") && data.contains("/provider add"),
            "{data}"
        );

        // out of credit: the server's words, not the layers and the body
        let body = r#"402 Payment Required: {"error": {"message": "out of credit"}}"#;
        let broke = anyhow::Error::from(crate::llm::ProviderError::http(402, body))
            .context("starting chat completion");
        let said = prompt_failed(broke, &provider)
            .data
            .expect("detail")
            .to_string();
        assert!(said.contains("out of credit"), "{said}");
        assert!(
            !said.contains("starting chat") && !said.contains("{"),
            "{said}"
        );

        let other = prompt_failed(anyhow::anyhow!("disk full"), &provider);
        assert_eq!(other.code, acp::ErrorCode::InternalError);
    }

    #[tokio::test]
    async fn a_task_is_told_once_and_the_watcher_ends_with_the_session() {
        use crate::tools::tasks::TaskStatus;
        let registry = Arc::new(TaskRegistry::new());
        let (told, mut news) = mpsc::unbounded_channel();
        let watch = TaskWatch::start(
            Arc::clone(&registry),
            "s".into(),
            false,
            false,
            move |params| told.send(params).is_ok(),
        );
        tokio::task::yield_now().await;
        assert!(news.try_recv().is_err(), "nothing to say yet");

        // started and ended before the watcher runs again
        let (id, _kill) = registry.add_virtual("true");
        registry.finish_virtual(id, TaskStatus::Done(0));
        let first = news.recv().await.expect("told");
        assert_eq!(first["running"], 0);
        assert_eq!(first["ended"].as_array().map(Vec::len), Some(1), "{first}");

        // the next one wakes it: a start alone, without the first again
        let _second = registry.add_virtual("sleep 9");
        let second = news.recv().await.expect("told");
        assert_eq!(second["running"], 1);
        assert!(second.get("active").is_none());
        assert_eq!(second["ended"], serde_json::json!([]));

        drop(watch);
        // its end of the channel goes with it
        assert!(news.recv().await.is_none());
        assert_eq!(Arc::strong_count(&registry), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn shell_rows_follow_output_between_turns_and_stop_on_exit() {
        use crate::tools::tasks::TaskStatus;
        let registry = Arc::new(TaskRegistry::new());
        let (told, mut news) = mpsc::unbounded_channel();
        let _watch = TaskWatch::start(
            Arc::clone(&registry),
            "s".into(),
            false,
            true,
            move |params| told.send(params).is_ok(),
        );
        let (id, _kill) = registry.add_virtual("make check");
        let first = news.recv().await.unwrap();
        assert_eq!(first["active"][0]["command"], "make check");
        registry.append_output(id, "x".repeat(4096).as_bytes());
        let next = news.recv().await.unwrap();
        assert_eq!(next["active"][0]["tail"], "x".repeat(2048));
        registry.finish_virtual(id, TaskStatus::Done(0));
        let last = news.recv().await.unwrap();
        assert_eq!(last["active"], serde_json::json!([]));
        assert_eq!(last["ended"][0]["id"], id);
        tokio::time::advance(std::time::Duration::from_secs(3)).await;
        tokio::task::yield_now().await;
        assert!(news.try_recv().is_err());
    }
}

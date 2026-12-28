//! Pieces of the headless runner that Claude Code's flags add: which session
//! a run opens, falling back to another model, and checking the final answer
//! against `--json-schema`.

use std::collections::VecDeque;
use std::path::Path;

use anyhow::{Context, Result, anyhow};
use serde_json::Value;
use tokio::sync::mpsc;

use crate::agent::session::Session;
use crate::agent::{
    Agent, AgentEvent, DoneReason, build_headless_agent, build_headless_agent_for_session, critic,
};
use crate::claude::stream::schema;
use crate::cli::Cli;
use crate::config::Config;

/// The prompt a fallback model starts from: the conversation so far is its
/// context, and the first model never answered.
const FALLBACK_CONTINUE: &str = "The previous model could not finish this turn. Continue the \
     task from where you left off. If it is already complete, summarize what was done.";

/// How many times a final answer that fails `--json-schema` is sent back.
const SCHEMA_RETRIES: usize = 2;

async fn build_for(config: &Config, root: &Path, cli: &Cli) -> Result<Agent> {
    match cli.claude.resume_id.as_deref() {
        Some(id) => {
            let dir = Config::sessions_dir()?;
            let session = Session::open_by_id(&dir, id)?
                .with_context(|| format!("no session with the id '{id}'"))?;
            crate::agent::left::close(&session)?;
            build_headless_agent_for_session(config, root, session, None).await
        }
        None => {
            if cli.resume
                && let Some(session) = Session::open_latest(&Config::sessions_dir()?)?
            {
                crate::agent::left::close(&session)?;
            }
            build_headless_agent(config, root, cli.resume).await
        }
    }
}

/// Build the run's agent on the session the flags chose. If the model does
/// not come up and `--fallback-model` names others, the next one is tried.
/// The models still unused come back for the turn loop.
pub(super) async fn open_agent(
    config: &mut Config,
    root: &Path,
    cli: &Cli,
) -> Result<(Agent, VecDeque<String>)> {
    let mut fallbacks: VecDeque<String> = cli.claude.fallback_models().into();
    loop {
        match build_for(config, root, cli).await {
            Ok(agent) => return Ok((agent, fallbacks)),
            Err(err) => match fallbacks.pop_front() {
                Some(model) => {
                    crate::platform::stdio::eprint_line(&format!(
                        "wizard: {} did not start ({}); trying {model}",
                        config.active().model,
                        crate::llm::plain_error(&err)
                    ));
                    crate::claude::flags::set_model(config, &model);
                }
                None => {
                    return Err(crate::config::providers::advise_shell(
                        err,
                        &config.active(),
                    ));
                }
            },
        }
    }
}

/// Times one model call is retried while there is a fallback to go to.
/// Waiting out the whole ladder is the slow way to find out a model is down.
/// The last model named gets the retries it would get on its own.
const RETRIES_BEFORE_FALLBACK: u32 = 1;

/// One turn, and if the model is down (it fails outright or trips the circuit
/// breaker), the same task again on each fallback model in turn.
pub(super) async fn run_with_fallback(
    agent: &mut Agent,
    input: &str,
    images: Vec<std::path::PathBuf>,
    tx: &mpsc::Sender<AgentEvent>,
    fallbacks: &mut VecDeque<String>,
) -> Result<DoneReason> {
    let limit = |left: &VecDeque<String>| (!left.is_empty()).then_some(RETRIES_BEFORE_FALLBACK);
    agent.set_retry_limit(limit(fallbacks));
    let mut turn = agent.run_turn_with_images(input, images, tx.clone()).await;
    while matches!(turn, Err(_) | Ok(DoneReason::CircuitBreaker))
        && let Some(model) = fallbacks.pop_front()
    {
        let native =
            crate::llm::provider::probe_native_tools(agent.client().as_ref(), &model).await;
        agent.set_model(model.clone(), native);
        let why = match &turn {
            Err(err) => format!(" ({})", crate::llm::plain_error(err)),
            Ok(_) => String::new(),
        };
        // The failures so far were another model's.
        agent.reset_breaker();
        agent.set_retry_limit(limit(fallbacks));
        // What the failed call had streamed is no part of the answer.
        let _ = tx.send(AgentEvent::StreamRetrying).await;
        let _ = tx
            .send(AgentEvent::Notice(format!(
                "the model kept failing{why}; switching to the fallback model {model}"
            )))
            .await;
        turn = agent
            .run_turn_with_images(FALLBACK_CONTINUE, Vec::new(), tx.clone())
            .await;
    }
    agent.set_retry_limit(None);
    turn
}

/// What came of checking the final answer against `--json-schema`.
pub(super) enum SchemaOutcome {
    /// The answer is JSON and matches.
    Valid(Value),
    /// It still did not match after the retries; the problems found.
    Invalid(Vec<String>),
}

/// Check the run's last reply against the schema, and send it back for a fix
/// up to [`SCHEMA_RETRIES`] times when it does not match.
pub(super) async fn enforce_schema(
    agent: &mut Agent,
    schema_text: &str,
    tx: &mpsc::Sender<AgentEvent>,
) -> Result<SchemaOutcome> {
    let schema = schema::parse(schema_text).map_err(|why| anyhow!("--json-schema {why}"))?;
    let mut attempt = 0;
    loop {
        let reply = critic::last_reply(agent.history()).unwrap_or_default();
        let problems = match schema::extract_json(&reply) {
            None => vec!["the final message holds no JSON value".to_string()],
            Some(value) => match schema::validate(&schema, &value) {
                Ok(()) => return Ok(SchemaOutcome::Valid(value)),
                Err(problems) => problems,
            },
        };
        if attempt >= SCHEMA_RETRIES {
            return Ok(SchemaOutcome::Invalid(problems));
        }
        attempt += 1;
        let list: String = problems
            .iter()
            .take(8)
            .map(|problem| format!("- {problem}\n"))
            .collect();
        let prompt = format!(
            "Your final message does not match the required JSON Schema:\n{list}\n\
             Reply again with only the corrected JSON value, no other text."
        );
        agent
            .run_turn_with_images(&prompt, Vec::new(), tx.clone())
            .await?;
    }
}

/// `--no-session-persistence`: drop the session's files once the run is over.
pub(super) fn discard_session(agent: &Agent) {
    if std::env::var_os(crate::claude::flags::env::EPHEMERAL_SESSION).is_none() {
        return;
    }
    let path = agent.session().path();
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(crate::claude::session_flags::name_path(path));
}

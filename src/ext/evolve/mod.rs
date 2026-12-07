//! Tiered self-extension (`/evolve`).
//! See `docs/evolve.md`.
//!
//! Fork-and-distribute (`/publish`) is a Lua plugin, `src/ext/plugins/lua/publish/`.
//! It shares two things with this module: the source checkout at `~/.wizard/src` that deep evolve builds in, and the
//! `evolution.jsonl` line format. Both cross the boundary as *data* rather
//! than as a call, which is what let it go: the plugin asks `wizard.paths` for
//! the two paths and writes a line marked with the `"event"` key
//! `read_events` already skips.
//!
//! Tier 1 (runtime, default): write a skill, MCP server entry, scripted
//! tool, or subagent under `~/.wizard/` and activate via `/reload`.
//! Tier 2 (`--deep`): propose a diff over Wizard's own source, then take it
//! through the gate before it may replace the running binary: it must build
//! (`cargo build --release --locked`), pass the suite (`cargo test --release
//! --locked`), and smoke-test. Any rung failing reverts the patch, records the
//! failing output in `~/.wizard/evolution.jsonl`, and keeps the current
//! binary. Falls back to Tier 1 when no toolchain/source can be provisioned.
//!
//! The pieces, in the order a run meets them: `runtime` plans and writes a
//! Tier-1 artifact, `deep` drives the Tier-2 pipeline over the source
//! checkout (installing cargo when there is none), `gate` runs the build,
//! test and smoke rungs, `reply` digs JSON and diffs out of model replies,
//! and `history` owns `evolution.jsonl` and `wizard evolve list|undo`.

mod deep;
mod gate;
mod history;
pub use history::EvolveCmd;
mod reply;
mod runtime;

use std::io::{IsTerminal, Write};
use std::path::PathBuf;

use anyhow::{Context, Result, anyhow, bail};
use chrono::Utc;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::llm::{ChatMessage, ChatOptions, ChatRequest};

#[cfg(test)]
pub(crate) use gate::DEFAULT_TEST_TIMEOUT;
pub use history::run_history_cli;

/// How many times we re-prompt the model when its reply cannot be parsed.
const PROPOSAL_ATTEMPTS: usize = 2;

/// Self-extension tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EvolveTier {
    /// Tier 1: runtime extension via data/config; no recompile.
    Runtime,
    /// Tier 2: rebuild Wizard's own source (`--deep`).
    Deep,
}

/// What the user asked `/evolve` to do.
#[derive(Debug, Clone)]
pub struct EvolveRequest {
    /// Natural-language description of the capability to add.
    pub description: String,
    pub tier: EvolveTier,
}

/// What an evolution produced.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EvolveOutcome {
    SkillAdded {
        name: String,
        path: PathBuf,
    },
    McpServerRegistered {
        name: String,
    },
    ScriptedToolAdded {
        name: String,
        path: PathBuf,
    },
    SubagentAdded {
        name: String,
    },
    /// Deep evolve built and staged a new binary; the process will
    /// `exec`-replace itself next.
    DeepRebuilt {
        binary: PathBuf,
    },
    /// Deep evolve could not proceed (no toolchain/source) and ran a Tier-1
    /// evolution instead.
    FellBackToRuntime {
        reason: String,
        outcome: Box<EvolveOutcome>,
    },
    /// The user denied the proposed change. No longer produced; kept so
    /// existing `evolution.jsonl` records still deserialize.
    Denied,
}

/// Drives the evolve pipeline. Holds config and paths; the model
/// interaction itself runs through a dedicated agent turn.
pub struct Evolver {
    config: Config,
    /// Print progress and stream model output to stdout (CLI runs).
    verbose: bool,
    /// The session's settings `env`, for the commands this runs.
    env: Vec<(String, String)>,
}

impl Evolver {
    pub fn new(config: Config) -> Self {
        Self {
            config,
            verbose: false,
            env: Vec::new(),
        }
    }

    /// Run commands with the session's settings `env` (see
    /// [`crate::tools::ToolContext::env`]).
    pub fn with_env(mut self, env: &[(String, String)]) -> Self {
        self.env = env.to_vec();
        self
    }

    /// Enable progress printing to stdout (used by the CLI entry point).
    pub fn with_verbose(mut self, verbose: bool) -> Self {
        self.verbose = verbose;
        self
    }

    /// Run one evolution end to end: have the agent pick a Tier-1 channel
    /// (or drive the deep pipeline), apply it, log it, and return the
    /// outcome. Tier-1 results become live after `/reload`.
    pub async fn run(&mut self, request: EvolveRequest) -> Result<EvolveOutcome> {
        if request.description.trim().is_empty() {
            bail!("evolution request has an empty description");
        }
        match request.tier {
            EvolveTier::Runtime => {
                let outcome = self.run_runtime(&request).await?;
                self.log_event(&request, EvolveTier::Runtime, &outcome, None, None)?;
                Ok(outcome)
            }
            EvolveTier::Deep => self.run_deep(&request).await,
        }
    }

    fn log_event(
        &self,
        request: &EvolveRequest,
        tier: EvolveTier,
        outcome: &EvolveOutcome,
        diff: Option<String>,
        build_ok: Option<bool>,
    ) -> Result<()> {
        history::append(
            &Config::evolution_log_path()?,
            &history::EvolutionEvent {
                timestamp: Utc::now(),
                tier,
                description: request.description.clone(),
                outcome: outcome.clone(),
                diff,
                build_ok,
            },
        )
    }

    /// Run a dedicated model turn and parse the reply, re-prompting once
    /// with `retry_hint` when parsing fails.
    async fn propose<T>(
        &self,
        mut messages: Vec<ChatMessage>,
        parse: impl Fn(&str) -> Result<T>,
        retry_hint: &str,
    ) -> Result<T> {
        let mut last_err: Option<anyhow::Error> = None;
        for _ in 0..PROPOSAL_ATTEMPTS {
            let reply = self.complete(&messages).await?;
            match parse(&reply) {
                Ok(value) => return Ok(value),
                Err(err) => {
                    messages.push(ChatMessage::assistant(reply));
                    messages.push(ChatMessage::user(format!(
                        "That response could not be used ({err:#}). {retry_hint}"
                    )));
                    last_err = Some(err);
                }
            }
        }
        Err(last_err
            .unwrap_or_else(|| anyhow!("the model produced no reply"))
            .context("the model did not produce a usable evolution proposal"))
    }

    /// Stream one completion from the active provider and return the
    /// accumulated text.
    async fn complete(&self, messages: &[ChatMessage]) -> Result<String> {
        let active = self.config.active();
        let client = active
            .build()
            .with_context(|| format!("building provider '{}'", active.name))?;
        let request = ChatRequest {
            model: active.model,
            messages: messages.to_vec(),
            tools: Vec::new(),
            stream: true,
            options: Some(ChatOptions {
                // Low temperature: we want a parseable artifact, not prose.
                temperature: Some(0.3),
                num_ctx: None,
                reasoning_effort: None,
            }),
        };
        let mut stream = client.chat_stream(request).await?;
        let mut text = String::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            if let Some(message) = chunk.message
                && !message.text().is_empty()
            {
                if self.verbose {
                    print!("{}", message.text());
                    let _ = std::io::stdout().flush();
                }
                text.push_str(&message.text());
            }
            if chunk.done {
                break;
            }
        }
        if self.verbose && !text.is_empty() {
            println!();
        }
        Ok(text)
    }

    /// Print a progress line when verbose (CLI); always trace it.
    fn status(&self, message: &str) {
        tracing::info!(target: "wizard::ext::evolve", "{message}");
        if self.verbose {
            println!("{message}");
        }
    }
}

/// CLI entry point for `wizard --evolve [-p "..."] [--deep]`: runs one
/// evolution without the full TUI, printing progress to stdout.
pub async fn run_cli(config: Config, prompt: Option<&str>, deep: bool) -> Result<()> {
    let description = match prompt.map(str::trim) {
        Some(prompt) if !prompt.is_empty() => prompt.to_string(),
        _ => prompt_for_description()?,
    };
    let tier = if deep {
        EvolveTier::Deep
    } else {
        EvolveTier::Runtime
    };
    let request = EvolveRequest { description, tier };

    let mut evolver = Evolver::new(config).with_verbose(true);
    let outcome = evolver.run(request).await?;
    println!("{}", describe_outcome(&outcome));

    if let EvolveOutcome::DeepRebuilt { binary } = &outcome {
        println!("Restarting Wizard with the new binary…");
        crate::platform::process::exec_replace(binary)?; // never returns on success
    }
    Ok(())
}

/// Ask for a description interactively when `-p` was not given.
fn prompt_for_description() -> Result<String> {
    if !std::io::stdin().is_terminal() {
        bail!("no evolution description provided; pass one with -p \"...\"");
    }
    print!("What capability should Wizard add? ");
    std::io::stdout().flush().context("flushing stdout")?;
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .context("reading the description")?;
    let description = line.trim().to_string();
    if description.is_empty() {
        bail!("no evolution description provided");
    }
    Ok(description)
}

/// What an [`EvolveOutcome`] means, in the one line every surface reports it
/// with. Runtime-tier changes land on disk but are not live until the tools
/// are reloaded, so each says so.
pub fn describe_outcome(outcome: &EvolveOutcome) -> String {
    match outcome {
        EvolveOutcome::SkillAdded { name, path } => {
            format!(
                "evolve: added skill '{name}' at {} — run /reload to activate",
                path.display()
            )
        }
        EvolveOutcome::McpServerRegistered { name } => {
            format!("evolve: registered MCP server '{name}' — run /reload to activate")
        }
        EvolveOutcome::ScriptedToolAdded { name, path } => {
            format!(
                "evolve: added scripted tool '{name}' at {} — run /reload to activate",
                path.display()
            )
        }
        EvolveOutcome::SubagentAdded { name } => {
            format!("evolve: added subagent '{name}' — run /reload to activate")
        }
        EvolveOutcome::DeepRebuilt { binary } => {
            format!(
                "evolve: deep rebuild succeeded ({}) — restart wizard to run the new binary",
                binary.display()
            )
        }
        EvolveOutcome::FellBackToRuntime { reason, outcome } => {
            format!(
                "evolve: fell back to runtime tier ({reason}); {}",
                describe_outcome(outcome)
            )
        }
        EvolveOutcome::Denied => "evolve: change denied".to_string(),
    }
}

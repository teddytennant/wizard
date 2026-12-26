//! Claude on a Pro or Max subscription: `kind = "claudecode"`.
//!
//! Anthropic allows subscription sign-in only through Claude Code itself, so
//! this provider never holds a credential and never opens a connection. Each
//! model call spawns the user's own `claude -p` and reads its `stream-json`
//! events; signing in is `claude auth login`, and whether that happened is
//! whatever `claude auth status` says. Nothing here reads Claude Code's
//! credentials: [`limits`] asks `claude` for the plan's usage too.
//!
//! Wizard keeps its own prompt and tools. The child runs with `--tools ""`
//! and Wizard's system prompt. A call that offers tools gets them as native
//! tool calls: the child is given Wizard's tool specs through a loopback MCP
//! server and kept alive for the conversation, and the agent loop still runs
//! every tool itself. See [`session`] and [`bridge`].
//!
//! `claude -p` answers every user line on stdin with a turn of its own and
//! takes no assistant lines, so a history that is not already inside a live
//! child cannot be replayed as turns. It goes in as one user message
//! instead: see [`encode`].

pub mod autoupdate;
mod bridge;
pub mod cloudroute;
pub mod limits;
mod session;

pub use session::{close_idle, keep_up_to};
pub mod setup;

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use futures_util::stream;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdout};
use tokio::task::JoinHandle;

use crate::config::ProviderConfig;
use crate::llm::provider::LlmProvider;
use crate::llm::refusal;
use crate::llm::registry::{Credentials, ProviderDescriptor, ProviderKind};
use crate::llm::{
    CacheTokens, ChatChunk, ChatMessage, ChatRequest, ChatStream, ContentBlock, Role,
};

/// Anthropic's installer, as https://code.claude.com/docs/en/setup gives it.
#[cfg(not(windows))]
pub const INSTALL_COMMAND: &str = "curl -fsSL https://claude.ai/install.sh | bash";
#[cfg(windows)]
pub const INSTALL_COMMAND: &str = "irm https://claude.ai/install.ps1 | iex";

pub const LOGIN_COMMAND: &str = "claude auth login";

/// Claude Code's own model aliases, each following the newest model of its
/// family. They are what can be asked for, not what is listed: see
/// [`read_models`].
const ALIASES: &[&str] = &["sonnet", "opus", "haiku", "fable"];

/// How long `claude` has to list its models. It takes about half a second.
const LIST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(7);

const TRANSCRIPT_PREAMBLE: &str = "This is the conversation so far, oldest turn first. Each turn \
     starts with a line naming who spoke, like [user] or [assistant]. Write the next assistant \
     turn only, without the label.";

/// The entry `/provider` writes. The zero rates are what keep `/cost` from
/// pricing a subscription by the token.
pub fn provider_config() -> ProviderConfig {
    ProviderConfig {
        name: "claude-code".to_string(),
        kind: ProviderKind::CLAUDE_CODE,
        model: ALIASES[0].to_string(),
        usd_per_mtok_in: Some(0.0),
        usd_per_mtok_out: Some(0.0),
        ..ProviderConfig::default()
    }
}

/// An installed `claude`.
#[derive(Debug, Clone)]
pub struct Cli {
    program: PathBuf,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct AuthStatus {
    #[serde(default)]
    logged_in: bool,
    plan_tier: Option<String>,
}

impl Cli {
    pub fn find() -> Option<Self> {
        Self::find_in(
            std::env::var_os("PATH").as_deref(),
            crate::platform::paths::home_dir(),
        )
    }

    /// `claude` in one of `path`'s directories, then in `~/.local/bin`, where
    /// the installer puts it, then in `~/.claude/local`, where the
    /// `claude migrate-installer` flow puts it. A running shell may have neither on
    /// its `PATH` yet.
    fn find_in(path: Option<&OsStr>, home: Option<PathBuf>) -> Option<Self> {
        let name = if cfg!(windows) {
            "claude.exe"
        } else {
            "claude"
        };
        let home_dirs = home.into_iter().flat_map(|home| {
            [
                home.join(".local").join("bin"),
                home.join(".claude").join("local"),
            ]
        });
        path.into_iter()
            .flat_map(std::env::split_paths)
            .chain(home_dirs)
            .map(|dir| dir.join(name))
            .find(|candidate| crate::platform::host::is_executable(candidate))
            .map(|program| Self { program })
    }

    /// `claude` with the cloud route's variables, so `auth status` agrees with
    /// what a turn will do: Claude Code reports a Bedrock, Vertex or Foundry
    /// route as signed in (`authMethod: third_party`) only when it sees them.
    fn command(&self) -> std::process::Command {
        let mut command = std::process::Command::new(&self.program);
        crate::llm::providers::claude_code::cloudroute::apply_std(&mut command);
        command
    }

    pub fn version(&self) -> Result<String> {
        let output = self
            .command()
            .arg("--version")
            .stdin(Stdio::null())
            .output()
            .with_context(|| format!("running {}", self.program.display()))?;
        if !output.status.success() {
            bail!("`claude --version` failed: {}", output.status);
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    pub fn signed_in(&self) -> Result<bool> {
        Ok(self.auth_status()?.logged_in)
    }

    fn auth_status(&self) -> Result<AuthStatus> {
        let output = self
            .command()
            .args(["auth", "status", "--json"])
            .stdin(Stdio::null())
            .output()
            .with_context(|| format!("running {}", self.program.display()))?;
        serde_json::from_slice(&output.stdout)
            .context("`claude auth status --json` did not print JSON")
    }

    /// Claude Code's own sign-in, on the terminal Wizard was given.
    pub fn login(&self) -> Result<()> {
        #[cfg(unix)]
        let _lent = LentTerminal::new();
        self.command()
            .args(["auth", "login"])
            .status()
            .with_context(|| format!("running {}", self.program.display()))?;
        Ok(())
    }
}

/// The terminal while a child has it. Ctrl-C there is for the child, so it
/// must not take Wizard with it, and a child that stops half way can leave the
/// terminal without echo.
#[cfg(unix)]
struct LentTerminal {
    interrupt: libc::sighandler_t,
    modes: Option<libc::termios>,
}

#[cfg(unix)]
impl LentTerminal {
    fn new() -> Self {
        // A handler and not `SIG_IGN`, which the child would inherit.
        extern "C" fn stay(_: libc::c_int) {}
        // SAFETY: `stay` does nothing, so it is safe to run on any signal, and
        // `tcgetattr` only writes the struct it is given.
        unsafe {
            let interrupt = libc::signal(libc::SIGINT, stay as *const () as libc::sighandler_t);
            let mut modes = std::mem::zeroed();
            let modes = (libc::tcgetattr(0, &mut modes) == 0).then_some(modes);
            Self { interrupt, modes }
        }
    }
}

#[cfg(unix)]
impl Drop for LentTerminal {
    fn drop(&mut self) {
        // SAFETY: both values are what was read from the same calls above.
        unsafe {
            if let Some(modes) = &self.modes {
                libc::tcsetattr(0, libc::TCSADRAIN, modes);
            }
            libc::signal(libc::SIGINT, self.interrupt);
        }
    }
}

/// The oldest Claude Code Wizard drives. Older ones lack flags the child is
/// started with and fail with a usage error that says nothing about why.
const MIN_VERSION: (u32, u32, u32) = (2, 1, 0);

/// `(major, minor, patch)` from the start of `claude --version`, which prints
/// `2.1.314 (Claude Code)`.
fn parse_version(text: &str) -> Option<(u32, u32, u32)> {
    let mut parts = text.split_whitespace().next()?.split('.');
    let mut next = || parts.next()?.parse().ok();
    Some((next()?, next()?, next()?))
}

/// An error naming `claude update` when `version` is older than
/// [`MIN_VERSION`]. A version this cannot read passes: a newer release that
/// changes the format is not an old one.
fn check_version(version: &str) -> Result<()> {
    match parse_version(version) {
        Some(found) if found < MIN_VERSION => bail!(
            "Claude Code {version} is too old; Wizard needs {}.{}.{} or newer. Run: claude update",
            MIN_VERSION.0,
            MIN_VERSION.1,
            MIN_VERSION.2
        ),
        _ => Ok(()),
    }
}

/// The variables Claude Code signs in with ahead of its stored account.
const KEY_VARS: [&str; 2] = ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"];

/// Whether the child runs without [`KEY_VARS`], from the provider's
/// `api_key_env`. An exported key outranks the subscription inside Claude Code
/// and is billed by the token, so which of the two pays is the user's call:
/// `""` leaves the keys out, a name lets Claude Code use them, and with
/// neither an exported key is an error instead of a guess.
fn leave_keys_out(api_key_env: Option<&str>, exported: Option<&str>) -> Result<bool> {
    match (api_key_env, exported) {
        (Some(name), _) => Ok(name.trim().is_empty()),
        (None, None) => Ok(false),
        (None, Some(var)) => bail!(
            "{var} is set, so Claude Code would bill that key instead of your subscription. \
             Unset it, or set api_key_env on the claude-code provider in {config}: \
             \"\" to use the subscription, \"{var}\" to use the key",
            config = crate::platform::paths::shown("config.toml")
        ),
    }
}

fn exported_key() -> Option<&'static str> {
    KEY_VARS
        .into_iter()
        .find(|var| std::env::var_os(var).is_some_and(|value| !value.is_empty()))
}

fn ready(cli: Option<&Cli>) -> Result<AuthStatus> {
    let cli = cli.ok_or_else(not_installed)?;
    check_version(&cli.version()?)?;
    let status = cli.auth_status()?;
    if !status.logged_in {
        bail!("Claude Code is not signed in. Run: {LOGIN_COMMAND}");
    }
    Ok(status)
}

/// The row `wizard doctor` shows for Claude Code: where it is, its version,
/// and that it is signed in, or the one line that says what to run.
pub fn doctor() -> Result<String> {
    let cli = Cli::find().ok_or_else(not_installed)?;
    let version = cli.version()?;
    check_version(&version)?;
    if !cli.signed_in()? {
        bail!("Claude Code is not signed in. Run: {LOGIN_COMMAND}");
    }
    Ok(format!("{version} at {}, signed in", cli.program.display()))
}

fn not_installed() -> anyhow::Error {
    anyhow!("Claude Code is not installed. Install it with: {INSTALL_COMMAND}")
}

struct ClaudeCodeProvider {
    cli: Option<Cli>,
    model: String,
    api_key_env: Option<String>,
    /// Each model's context window, as `claude` gave it.
    windows: Mutex<HashMap<String, u32>>,
}

#[async_trait]
impl LlmProvider for ClaudeCodeProvider {
    async fn health(&self) -> Result<()> {
        leave_keys_out(self.api_key_env.as_deref(), exported_key())?;
        let cli = self.cli.clone();
        tokio::task::spawn_blocking(move || ready(cli.as_ref()))
            .await
            .context("the Claude Code check panicked")??;
        Ok(())
    }

    async fn supports_native_tools(&self, _model: &str) -> Result<bool> {
        Ok(true)
    }

    /// What the installed `claude` says, asked once per model: the same
    /// model can have 200k on one release or plan and 1M on another. When it
    /// does not say, 200k, which every model it offers has at least; without
    /// a window the loop would compact on a few dozen kilobytes.
    async fn context_window(&self, model: &str) -> Option<u32> {
        let known = self.windows.lock().ok()?.get(model).copied();
        if known.is_some() {
            return known;
        }
        let keyless = leave_keys_out(self.api_key_env.as_deref(), exported_key());
        let read = match (&self.cli, keyless) {
            (Some(cli), Ok(keyless)) => {
                tokio::time::timeout(LIST_TIMEOUT, read_window(cli, model, keyless))
                    .await
                    .ok()
                    .flatten()
            }
            _ => None,
        };
        let window = read.unwrap_or(200_000);
        self.windows.lock().ok()?.insert(model.to_string(), window);
        Some(window)
    }

    async fn list_models(&self) -> Result<Vec<String>> {
        let cli = self.cli.as_ref().ok_or_else(not_installed)?;
        // A key can offer other models than the subscription does.
        let keyless = leave_keys_out(self.api_key_env.as_deref(), exported_key())?;
        tokio::time::timeout(LIST_TIMEOUT, read_models(cli, keyless))
            .await
            .context("Claude Code took too long to list its models")?
    }

    /// Claude Code's own alias for the newest Haiku.
    fn small_model(&self, model: &str) -> Option<String> {
        (!model.contains("haiku")).then(|| "haiku".to_string())
    }

    /// The tools go to `claude` when its process starts, and it keeps them.
    fn fixed_tools(&self) -> bool {
        true
    }

    fn takes_unlisted(&self, model: &str) -> bool {
        ALIASES.contains(&model) || crate::llm::claude_names::title(model, &[]).is_some()
    }

    async fn chat_stream(&self, request: ChatRequest) -> Result<ChatStream> {
        let cli = self.cli.as_ref().ok_or_else(not_installed)?;
        let keyless = leave_keys_out(self.api_key_env.as_deref(), exported_key())?;
        if !request.tools.is_empty() {
            return session::chat(cli, request, keyless).await;
        }
        let (system, input) = encode(&request.messages, "");

        let mut system_file =
            tempfile::NamedTempFile::new().context("writing the system prompt for Claude Code")?;
        std::io::Write::write_all(&mut system_file, system.as_bytes())
            .context("writing the system prompt for Claude Code")?;

        let mut command = tokio::process::Command::new(&cli.program);
        command
            .args(["-p", "--input-format", "stream-json"])
            .args(["--output-format", "stream-json", "--verbose"])
            .arg("--include-partial-messages")
            .args(["--tools", "", "--strict-mcp-config", "--safe-mode"])
            .args(["--disable-slash-commands", "--no-session-persistence"])
            .args(["--model", &request.model])
            .arg("--system-prompt-file")
            .arg(system_file.path());
        if let Some(effort) = request.options.and_then(|options| options.reasoning_effort) {
            command.args(["--effort", &effort]);
        }
        let mut child = child_env(&mut command, keyless)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("starting {}", cli.program.display()))?;

        let mut stdin = child.stdin.take().context("claude has no stdin")?;
        tokio::spawn(async move {
            let _ = stdin.write_all(format!("{input}\n").as_bytes()).await;
        });
        let mut stderr = child.stderr.take().context("claude has no stderr")?;
        let stderr = tokio::spawn(async move {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text).await;
            text
        });
        let stdout = child.stdout.take().context("claude has no stdout")?;

        let turn = Turn {
            lines: BufReader::new(stdout).lines(),
            child,
            stderr,
            _system_file: system_file,
            done: false,
            served_by: None,
            model: None,
        };
        Ok(Box::pin(stream::try_unfold(turn, |mut turn| async move {
            Ok(turn.next().await?.map(|chunk| (chunk, turn)))
        })))
    }

    fn label(&self) -> String {
        format!("claude-code:{}", self.model)
    }
}

/// The models the installed `claude` offers this user, by id and in its order.
/// It answers the handshake an SDK opens with, so no model is called and
/// nothing is saved.
async fn read_models(cli: &Cli, keyless: bool) -> Result<Vec<String>> {
    let ask = json!({
        "type": "control_request",
        "request_id": "models",
        "request": {"subtype": "initialize"},
    });
    let mut command = tokio::process::Command::new(&cli.program);
    command
        .args(["-p", "--input-format", "stream-json"])
        .args(["--output-format", "stream-json", "--verbose"])
        .args(["--tools", "", "--strict-mcp-config", "--safe-mode"])
        .args(["--disable-slash-commands", "--no-session-persistence"]);
    let mut child = child_env(&mut command, keyless)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("starting {}", cli.program.display()))?;
    let mut stdin = child.stdin.take().context("claude has no stdin")?;
    stdin.write_all(format!("{ask}\n").as_bytes()).await?;
    drop(stdin);
    let output = child.wait_with_output().await?;
    let models = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|event| event["type"] == "control_response")
        .find_map(|event| offered(&event["response"]["response"]["models"]))
        .context("Claude Code did not list its models (`claude update` may help)")?;
    Ok(models)
}

/// `claude`'s answer to one control request, `{"subtype": "success",
/// "response": ...}` when it knew the request. Nothing is said to the model,
/// so no turn runs and nothing is billed.
async fn control(
    cli: &Cli,
    model: Option<&str>,
    keyless: bool,
    request: Value,
) -> std::result::Result<Value, String> {
    let mut command = tokio::process::Command::new(&cli.program);
    command
        .args(["-p", "--input-format", "stream-json"])
        .args(["--output-format", "stream-json", "--verbose"])
        .args(["--tools", "", "--strict-mcp-config"])
        .args(["--setting-sources", "", "--disable-slash-commands"])
        .arg("--no-session-persistence");
    if let Some(model) = model {
        command.args(["--model", model]);
    }
    let mut child = child_env(&mut command, keyless)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|err| format!("starting {}: {err}", cli.program.display()))?;
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        return Err("claude has no stdin or stdout".to_string());
    };
    // Answered with the input still open: `claude` exits at its end.
    for (id, request) in [("init", json!({"subtype": "initialize"})), ("ask", request)] {
        let line = json!({"type": "control_request", "request_id": id, "request": request});
        stdin
            .write_all(format!("{line}\n").as_bytes())
            .await
            .map_err(|_| "Claude Code closed its input".to_string())?;
    }
    let mut lines = BufReader::new(stdout).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(mut event) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if event["type"] == "control_response" && event["response"]["request_id"] == "ask" {
            return Ok(event["response"].take());
        }
    }
    Err("Claude Code exited without answering".to_string())
}

/// The window `claude` gives `model`, from the numbers behind its `/context`.
async fn read_window(cli: &Cli, model: &str, keyless: bool) -> Option<u32> {
    let ask = json!({"subtype": "get_context_usage"});
    let reply = control(cli, Some(model), keyless, ask).await.ok()?;
    let window = reply["response"]["rawMaxTokens"].as_u64()?;
    u32::try_from(window).ok().filter(|window| *window > 0)
}

/// The ids in the handshake's `models`. Each entry is an alias and the id it
/// resolves to; a release that does not say the id leaves the alias. Two
/// entries can be one model: the default is also listed by its name.
fn offered(models: &Value) -> Option<Vec<String>> {
    let mut ids: Vec<String> = Vec::new();
    for model in models.as_array()? {
        let Some(value) = model["value"].as_str() else {
            continue;
        };
        let id = match model["resolvedModel"].as_str() {
            Some(id) if value.ends_with("[1m]") && !id.ends_with("[1m]") => format!("{id}[1m]"),
            Some(id) => id.to_string(),
            None if value == "default" => continue,
            None => value.to_string(),
        };
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    (!ids.is_empty()).then_some(ids)
}

/// The child's environment: the user's own, less [`KEY_VARS`] when they asked
/// for that (see [`leave_keys_out`]).
///
/// The Bedrock, Vertex and Foundry variables the shell exported pass through
/// untouched, and the ones `/setup-bedrock` and `/setup-vertex` saved to
/// `~/.wizard/settings.json` are added (see [`crate::llm::providers::claude_code::cloudroute`]).
/// Message caching for runs with no person between turns (`wizard -p`).
///
/// On a subscription Claude Code writes every cache entry for an hour, which
/// costs twice the base input price, so the cache outlives a person's pause
/// between turns. A headless run has no such pause: its requests are seconds
/// apart. Claude Code's `CLAUDE_CODE_MESSAGES_PROMPT_CACHE_TTL=5m` keeps the
/// system prompt and tools on the hour and writes the conversation at the
/// 5-minute price, 1.25 times the base, which took about a fifth off a
/// coding run. The one way it loses is a step that waits past five minutes
/// for a tool, so [`crate::llm::warm`] caps tool waits while it is on.
static SHORT_CACHE: AtomicBool = AtomicBool::new(false);

/// Every tool wait stays under this while the conversation is on the
/// 5-minute cache: five minutes, less the longest a reply takes to write.
const KEEP_WARM: std::time::Duration = std::time::Duration::from_secs(200);

/// Put children started from now on on the 5-minute message cache, unless
/// the user chose a cache lifetime for Claude Code themselves.
pub fn prefer_short_cache() {
    SHORT_CACHE.store(true, Ordering::Relaxed);
}

/// What the child's message cache should be told, if anything, and whether
/// it ends up on five minutes either way.
fn message_cache(
    preferred: bool,
    get: impl Fn(&str) -> Option<String>,
) -> (Option<&'static str>, bool) {
    let set = |name: &str| get(name).is_some_and(|value| !value.trim().is_empty());
    let five = |name: &str| get(name).is_some_and(|value| value.trim() == "5m");
    let chosen = [
        "CLAUDE_CODE_PROMPT_CACHE_TTL",
        "CLAUDE_CODE_MESSAGES_PROMPT_CACHE_TTL",
    ]
    .into_iter()
    .any(set)
        || set("FORCE_PROMPT_CACHING_5M");
    if chosen {
        let short = set("FORCE_PROMPT_CACHING_5M")
            || five("CLAUDE_CODE_PROMPT_CACHE_TTL")
            || five("CLAUDE_CODE_MESSAGES_PROMPT_CACHE_TTL");
        return (None, short);
    }
    (preferred.then_some("5m"), preferred)
}

fn child_env(command: &mut tokio::process::Command, keyless: bool) -> &mut tokio::process::Command {
    crate::llm::providers::claude_code::cloudroute::apply(command);
    let (ttl, short) = message_cache(SHORT_CACHE.load(Ordering::Relaxed), |name| {
        std::env::var(name).ok()
    });
    if let Some(ttl) = ttl {
        command.env("CLAUDE_CODE_MESSAGES_PROMPT_CACHE_TTL", ttl);
    }
    if short {
        crate::llm::warm::hold(KEEP_WARM);
    }
    crate::llm::providers::tie(command);
    if keyless {
        for var in KEY_VARS {
            command.env_remove(var);
        }
    }
    command
}

/// One `claude -p` run, alive until its stream is dropped.
struct Turn {
    lines: Lines<BufReader<ChildStdout>>,
    child: Child,
    stderr: JoinHandle<String>,
    _system_file: tempfile::NamedTempFile,
    done: bool,
    served_by: Option<String>,
    model: Option<String>,
}

impl Turn {
    async fn next(&mut self) -> Result<Option<ChatChunk>> {
        if self.done {
            return Ok(None);
        }
        while let Some(line) = self.lines.next_line().await? {
            let Ok(event) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if event["event"]["type"] == "message_start" {
                self.model = message_model(&event["event"]);
            }
            if let Some(mut chunk) = decode(&event, &mut self.served_by)? {
                self.done = chunk.done;
                if chunk.done {
                    chunk.model = self.model.take();
                }
                return Ok(Some(chunk));
            }
        }
        let status = self.child.wait().await?;
        let stderr = (&mut self.stderr).await.unwrap_or_default();
        bail!(
            "claude exited before finishing the reply ({status}): {}",
            stderr.trim()
        );
    }
}

/// Wizard's history as `claude -p` input: the leading system messages as the
/// system prompt, and everything after them as one `stream-json` user line.
///
/// User messages alone go in as they are, one text block each. A history
/// with replies in it becomes a labelled transcript, one text block per
/// message, so a later call repeats the earlier blocks byte for byte and the
/// prompt cache still matches them. `prefix` is what the child's tool names
/// start with, empty when it has no tools.
fn encode(messages: &[ChatMessage], prefix: &str) -> (String, Value) {
    let (system, rest) = split_system(messages);
    let replied = rest.iter().any(|message| message.role != Role::User);
    (system, user_line(rest, replied.then_some(prefix)))
}

fn split_system(messages: &[ChatMessage]) -> (String, &[ChatMessage]) {
    let leading = messages
        .iter()
        .take_while(|message| message.role == Role::System)
        .count();
    let (system, rest) = messages.split_at(leading);
    let system = system
        .iter()
        .map(ChatMessage::text)
        .collect::<Vec<_>>()
        .join("\n\n");
    (system, rest)
}

/// What opens a transcript. A child with tools is also told how they are
/// named, because the system prompt and the turns' own prose call them by
/// their short names.
fn preamble(prefix: &str) -> String {
    if prefix.is_empty() {
        return TRANSCRIPT_PREAMBLE.to_string();
    }
    format!(
        "{TRANSCRIPT_PREAMBLE} Your tools are the ones named {prefix}<name>. Where the \
         instructions or this conversation name a tool by <name> alone, call {prefix}<name>."
    )
}

/// `messages` as one `stream-json` user line. With `transcript` it is several
/// turns labelled by speaker, and the tools in them carry that prefix.
///
/// Claude Code gives the child Wizard's `execute` as `mcp__wizard__execute`.
/// A transcript that showed two hundred past calls as `execute` had the child
/// call `execute`. Claude Code answers that itself with "No such tool
/// available", the loop never sees the call, and the model told the user its
/// tools were down.
fn user_line(messages: &[ChatMessage], transcript: Option<&str>) -> Value {
    let mut content = Vec::new();
    if let Some(prefix) = transcript {
        content.push(json!({"type": "text", "text": preamble(prefix)}));
    }
    let prefix = transcript.unwrap_or_default();
    for message in messages {
        // The model reads one text block straight after another, and would take
        // "fix a.rs" and "go on" for "fix a.rsgo on". The space goes in the
        // later one: the earlier may be in the prompt cache already.
        let after_text = content
            .last()
            .is_some_and(|block: &Value| block["type"] == "text");
        let mut text = String::from(if after_text { "\n\n" } else { "" });
        if transcript.is_some() {
            let who = match message.role {
                Role::System => "system",
                Role::User => "user",
                Role::Assistant => "assistant",
                Role::Tool => "tool",
            };
            text.push_str(&format!("[{who}]\n"));
        }
        for block in &message.content {
            match block {
                ContentBlock::Text(block) => text.push_str(&block.text),
                ContentBlock::ToolUse(call) => text.push_str(
                    &json!({
                        "tool": format!("{prefix}{}", call.function.name),
                        "arguments": call.function.arguments,
                    })
                    .to_string(),
                ),
                ContentBlock::ToolResult(result) => text.push_str(&format!(
                    "Tool result for `{prefix}{}`:\n{}",
                    result.name, result.content
                )),
                ContentBlock::Image(image) => {
                    push_text(&mut content, std::mem::take(&mut text));
                    content.push(json!({
                        "type": "image",
                        "source": {"type": "base64", "media_type": image.mime, "data": image.b64},
                    }));
                }
                ContentBlock::Thinking(_) => {}
            }
        }
        push_text(&mut content, text);
    }
    json!({"type": "user", "message": {"role": "user", "content": content}})
}

fn push_text(content: &mut Vec<Value>, text: String) {
    if !text.trim().is_empty() {
        content.push(json!({"type": "text", "text": text}));
    }
}

/// The model a `message_start` event names.
fn message_model(event: &Value) -> Option<String> {
    event["message"]["model"].as_str().map(str::to_string)
}

/// One `stream-json` event as a chunk. Text and thinking deltas stream live;
/// the `result` event closes the turn and carries the usage Claude Code
/// counted. Everything else on the stream is Claude Code's own bookkeeping.
fn decode(event: &Value, served_by: &mut Option<String>) -> Result<Option<ChatChunk>> {
    match event["type"].as_str() {
        Some("system") => Ok(refusal_notice(event, served_by)),
        Some("stream_event") => {
            Ok(delta_chunk(&event["event"]).or_else(|| opening_chunk(&event["event"])))
        }
        Some("result") => {
            if event["is_error"].as_bool().unwrap_or(false) {
                return Err(turn_error(event));
            }
            Ok(Some(ChatChunk {
                served_by: served_by.clone(),
                ..final_chunk(&event["usage"], event["stop_reason"].as_str(), None)
            }))
        }
        _ => Ok(None),
    }
}

/// Claude Code's word that safeguards flagged a request, as a chunk for the
/// user. `served_by` follows a fallback that lasts for the session.
///
/// Releases that send no `scope` only ever swapped the session's model, and
/// only they send a `direction` other than `retry`.
fn refusal_notice(event: &Value, served_by: &mut Option<String>) -> Option<ChatChunk> {
    let category = event["api_refusal_category"].as_str();
    let explanation = event["api_refusal_explanation"].as_str();
    let original = event["original_model"].as_str();
    let notice = match event["subtype"].as_str()? {
        "model_refusal_no_fallback" => refusal::refused(original, category, explanation),
        "model_refusal_fallback" => {
            if event["direction"] == "revert" {
                *served_by = None;
                return None;
            }
            let fallback = event["fallback_model"].as_str()?;
            let sticks = event["scope"] != "local";
            if sticks {
                *served_by = Some(fallback.to_string());
            }
            let original = original.unwrap_or("the chosen model");
            refusal::fell_back(original, fallback, category, explanation, sticks)
        }
        _ => return None,
    };
    Some(ChatChunk {
        notice: Some(notice),
        ..ChatChunk::default()
    })
}

/// A failed `result` event, in Claude Code's words. It carries the API's HTTP
/// status when there was one, so a rejected sign-in ends the run instead of
/// being retried like an outage. Signed out, no request was made to have a
/// status, and nothing but the text says so.
fn turn_error(event: &Value) -> anyhow::Error {
    let said = event["result"].as_str().unwrap_or("the turn failed");
    if said.starts_with("Not logged in") {
        let message = format!("Claude Code is not signed in. Run: {LOGIN_COMMAND}");
        return crate::llm::http_error_with_retry_after(401, message, None);
    }
    let message = format!("Claude Code: {said}");
    match event["api_error_status"]
        .as_u64()
        .and_then(|status| u16::try_from(status).ok())
    {
        Some(status) => crate::llm::http_error_with_retry_after(status, message, None),
        None => anyhow!(message),
    }
}

/// The text or thinking an API stream event adds, if it adds any.
fn delta_chunk(event: &Value) -> Option<ChatChunk> {
    let delta = &event["delta"];
    let (text, thinking) = match delta["type"].as_str()? {
        "text_delta" => (delta["text"].as_str()?, false),
        "thinking_delta" => (delta["thinking"].as_str()?, true),
        _ => return None,
    };
    Some(ChatChunk::text(text, thinking))
}

/// What `message_start` says the prompt cost, as a chunk of its own.
fn opening_chunk(event: &Value) -> Option<ChatChunk> {
    let usage = &event["message"]["usage"];
    if event["type"] != "message_start" || !usage["input_tokens"].is_u64() {
        return None;
    }
    let totals = final_chunk(usage, None, None);
    Some(ChatChunk {
        opening: totals
            .prompt_eval_count
            .map(|prompt| (prompt, totals.cache)),
        model: message_model(event),
        ..ChatChunk::default()
    })
}

/// The chunk that closes a reply, carrying the `usage` Claude Code counted.
fn final_chunk(usage: &Value, stop: Option<&str>, message: Option<ChatMessage>) -> ChatChunk {
    let count = |field: &str| usage[field].as_u64().unwrap_or(0);
    let cache = CacheTokens {
        read: count("cache_read_input_tokens"),
        write: count("cache_creation_input_tokens"),
        write_1h: usage["cache_creation"]["ephemeral_1h_input_tokens"]
            .as_u64()
            .unwrap_or(0),
    };
    ChatChunk {
        message,
        done: true,
        done_reason: stop.map(str::to_string),
        eval_count: Some(count("output_tokens")),
        prompt_eval_count: Some(count("input_tokens") + cache.read + cache.write),
        cache,
        reasoning_eval_count: usage["output_tokens_details"]["thinking_tokens"].as_u64(),
        ..Default::default()
    }
}

pub fn descriptor() -> ProviderDescriptor {
    ProviderDescriptor::new(
        ProviderKind::CLAUDE_CODE,
        "Claude (subscription)",
        Credentials::Account {
            login: "claude".to_string(),
        },
        |config| {
            Ok(Arc::new(ClaudeCodeProvider {
                cli: Cli::find(),
                model: config.model.clone(),
                api_key_env: config.api_key_env.clone(),
                windows: Mutex::default(),
            }))
        },
    )
}

/// A directory to search for `claude`, for tests: `tests/fixtures/fake-claude`
/// symlinked in as `claude`, answering from the files beside the link, so no
/// test needs a real sign-in.
#[cfg(all(test, unix))]
pub(crate) mod fake {
    use std::ffi::OsString;
    use std::path::PathBuf;

    const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake-claude");

    pub(crate) struct FakeClaude {
        dir: tempfile::TempDir,
    }

    impl FakeClaude {
        pub(crate) fn new(installed: bool) -> Self {
            let fake = Self {
                dir: tempfile::tempdir().expect("temp dir"),
            };
            if installed {
                std::os::unix::fs::symlink(SCRIPT, fake.file("claude")).expect("link the fake");
            }
            fake
        }

        pub(crate) fn signed_in() -> Self {
            let fake = Self::new(true);
            fake.write("signed-in", "");
            fake
        }

        pub(crate) fn path(&self) -> OsString {
            self.dir.path().as_os_str().to_owned()
        }

        pub(crate) fn file(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }

        pub(crate) fn write(&self, name: &str, contents: &str) {
            std::fs::write(self.file(name), contents).expect("write fixture");
        }

        pub(crate) fn read(&self, name: &str) -> String {
            std::fs::read_to_string(self.file(name)).expect("read fixture")
        }

        /// A shell command that installs the fake, standing in for the
        /// installer.
        pub(crate) fn installer(&self) -> String {
            format!("ln -s '{SCRIPT}' '{}'", self.file("claude").display())
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use futures_util::StreamExt;

    use super::fake::FakeClaude;
    use super::*;
    use crate::llm::{ChatOptions, Image};

    /// Recorded from `claude -p --output-format stream-json --verbose
    /// --include-partial-messages` 2.1.296, trimmed to the fields read here
    /// plus one of each event that is skipped.
    const EVENTS: &str = r#"{"type":"system","subtype":"init","tools":[],"model":"claude-haiku-5-5"}
{"type":"stream_event","event":{"type":"message_start","message":{"model":"claude-haiku-5-5","usage":{"input_tokens":2}}}}
{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Recall it."}}}
{"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Pli"}}}
{"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"nth."}}}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Plinth."}]}}
{"type":"rate_limit_event","rate_limit_info":{"status":"allowed"}}
{"duration_api_ms":2178,"stop_reason":"end_turn","total_cost_usd":0.0003028,"usage":{"input_tokens":2,"cache_creation_input_tokens":717,"cache_creation":{"ephemeral_5m_input_tokens":17,"ephemeral_1h_input_tokens":700},"cache_read_input_tokens":40,"output_tokens":7,"output_tokens_details":{"thinking_tokens":3}},"is_error":false,"type":"result","subtype":"success","result":"Plinth."}
"#;

    fn provider(fake: &FakeClaude) -> ClaudeCodeProvider {
        ClaudeCodeProvider {
            cli: Cli::find_in(Some(&fake.path()), None),
            model: "sonnet".to_string(),
            api_key_env: Some(String::new()),
            windows: Mutex::default(),
        }
    }

    fn request(messages: Vec<ChatMessage>) -> ChatRequest {
        ChatRequest {
            model: "haiku".to_string(),
            messages,
            tools: Vec::new(),
            stream: true,
            options: Some(ChatOptions {
                reasoning_effort: Some("high".to_string()),
                ..ChatOptions::default()
            }),
        }
    }

    async fn collect(provider: &ClaudeCodeProvider, request: ChatRequest) -> Vec<ChatChunk> {
        let stream = provider.chat_stream(request).await.expect("stream starts");
        stream
            .map(|chunk| chunk.expect("chunk"))
            .collect::<Vec<_>>()
            .await
    }

    #[tokio::test]
    async fn stream_json_events_become_chunks_with_claude_codes_usage() {
        let fake = FakeClaude::signed_in();
        fake.write("events", EVENTS);

        let chunks = collect(
            &provider(&fake),
            request(vec![
                ChatMessage::system("You are Wizard."),
                ChatMessage::user("What is my favorite word?"),
            ]),
        )
        .await;

        let said: Vec<(String, bool)> = chunks
            .iter()
            .filter_map(|chunk| Some((chunk.message.as_ref()?.text(), chunk.thinking)))
            .collect();
        assert_eq!(
            said,
            [
                ("Recall it.".to_string(), true),
                ("Pli".to_string(), false),
                ("nth.".to_string(), false),
            ]
        );
        let last = chunks.last().expect("a final chunk");
        assert!(last.done);
        assert_eq!(last.done_reason.as_deref(), Some("end_turn"));
        assert_eq!(last.prompt_eval_count, Some(2 + 717 + 40));
        assert_eq!(
            last.cache,
            CacheTokens {
                read: 40,
                write: 717,
                write_1h: 700,
            }
        );
        assert_eq!(last.eval_count, Some(7));
        assert_eq!(
            last.model.as_deref(),
            Some("claude-haiku-5-5"),
            "the reply names it"
        );
        assert_eq!(last.reasoning_eval_count, Some(3));
    }

    #[test]
    fn refusal_events_become_notices() {
        let mut served_by = None;
        let mut said = |event: Value| {
            let notice = refusal_notice(&event, &mut served_by).and_then(|chunk| chunk.notice);
            (notice, served_by.clone())
        };
        let local = json!({"type": "system", "subtype": "model_refusal_fallback",
            "direction": "retry", "scope": "local", "original_model": "a", "fallback_model": "b"});
        let (notice, served) = said(local);
        assert_eq!(
            notice.as_deref(),
            Some("safeguards flagged this request: switched from a to b for this reply")
        );
        assert_eq!(served, None);
        let none = json!({"type": "system", "subtype": "model_refusal_no_fallback",
            "original_model": "a", "api_refusal_category": "bio",
            "api_refusal_explanation": "Try the docs."});
        assert_eq!(
            said(none).0.as_deref(),
            Some("safeguards flagged this request (bio), and a did not answer it. Try the docs.")
        );
        assert_eq!(said(json!({"type": "system", "subtype": "init"})).0, None);
    }

    #[tokio::test]
    async fn the_child_gets_wizards_prompt_the_model_and_no_tools_of_its_own() {
        let fake = FakeClaude::signed_in();
        fake.write("events", EVENTS);

        collect(
            &provider(&fake),
            request(vec![
                ChatMessage::system("You are Wizard."),
                ChatMessage::user("hi"),
            ]),
        )
        .await;

        assert_eq!(fake.read("system"), "You are Wizard.");
        let args = fake.read("args");
        let args: Vec<&str> = args.lines().collect();
        let after = |flag: &str| args[args.iter().position(|arg| *arg == flag).expect(flag) + 1];
        assert_eq!(args[0], "-p");
        assert_eq!(after("--input-format"), "stream-json");
        assert_eq!(after("--output-format"), "stream-json");
        assert_eq!(after("--tools"), "");
        assert_eq!(after("--model"), "haiku");
        assert_eq!(after("--effort"), "high");
        assert!(args.contains(&"--strict-mcp-config"));

        let sent: Value = serde_json::from_str(fake.read("stdin").trim()).expect("one JSON line");
        assert_eq!(sent["type"], "user");
        assert_eq!(
            sent["message"]["content"],
            json!([{"type": "text", "text": "hi"}])
        );
    }

    /// An unattended run asks for the 5-minute message cache; a lifetime the
    /// user picked for Claude Code is left alone, and caps tool waits only
    /// when it is five minutes.
    #[test]
    fn the_short_message_cache_is_asked_for_only_when_nobody_chose() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| value.to_string())
            }
        };
        assert_eq!(message_cache(true, env(&[])), (Some("5m"), true));
        assert_eq!(message_cache(false, env(&[])), (None, false));
        assert_eq!(
            message_cache(true, env(&[("CLAUDE_CODE_PROMPT_CACHE_TTL", "1h")])),
            (None, false)
        );
        assert_eq!(
            message_cache(false, env(&[("CLAUDE_CODE_PROMPT_CACHE_TTL", "5m")])),
            (None, true)
        );
        assert_eq!(
            message_cache(false, env(&[("FORCE_PROMPT_CACHING_5M", "1")])),
            (None, true)
        );
    }

    #[test]
    fn a_longer_history_goes_in_as_a_labelled_transcript() {
        let (system, line) = encode(
            &[
                ChatMessage::system("You are Wizard."),
                ChatMessage::user("read it"),
                ChatMessage::assistant(r#"{"tool": "read_file", "arguments": {"path": "a"}}"#),
                ChatMessage::user_with_images(
                    "Tool result for `read_file`:\nshot",
                    vec![Image::new("AAAA", "image/png")],
                ),
            ],
            "",
        );

        assert_eq!(system, "You are Wizard.");
        let content = line["message"]["content"].as_array().expect("blocks");
        let texts: Vec<&str> = content
            .iter()
            .filter_map(|block| block["text"].as_str())
            .collect();
        assert_eq!(
            texts,
            [
                TRANSCRIPT_PREAMBLE,
                "\n\n[user]\nread it",
                "\n\n[assistant]\n{\"tool\": \"read_file\", \"arguments\": {\"path\": \"a\"}}",
                "\n\n[user]\nTool result for `read_file`:\nshot",
            ]
        );
        assert_eq!(
            content.last().expect("the image")["source"],
            json!({"type": "base64", "media_type": "image/png", "data": "AAAA"})
        );
    }

    #[test]
    fn two_messages_in_a_row_stay_two() {
        let (_, line) = encode(
            &[ChatMessage::user("fix a.rs"), ChatMessage::user("go on")],
            "",
        );
        let content = &line["message"]["content"];
        assert_eq!(content[0]["text"], "fix a.rs");
        assert_eq!(content[1]["text"], "\n\ngo on");
    }

    #[test]
    fn a_transcript_for_a_child_with_tools_names_them_as_the_child_calls_them() {
        let call = crate::llm::ToolCall::new("read_file", json!({"path": "a"}));
        let id = call.id.clone();
        let (_, line) = encode(
            &[
                ChatMessage::user("read it"),
                ChatMessage::assistant_turn("", Vec::new(), vec![call]),
                ChatMessage::tool_result(id, "read_file", "contents"),
            ],
            "mcp__wizard__",
        );

        let content = line["message"]["content"].as_array().expect("blocks");
        let texts: Vec<&str> = content
            .iter()
            .filter_map(|block| block["text"].as_str())
            .collect();
        assert!(texts[0].starts_with(TRANSCRIPT_PREAMBLE), "{}", texts[0]);
        assert!(
            texts[0].contains("call mcp__wizard__<name>"),
            "{}",
            texts[0]
        );
        let said: Value = serde_json::from_str(
            texts[2]
                .strip_prefix("\n\n[assistant]\n")
                .expect("the label"),
        )
        .expect("the call");
        assert_eq!(said["tool"], "mcp__wizard__read_file");
        assert_eq!(
            texts[3],
            "\n\n[tool]\nTool result for `mcp__wizard__read_file`:\ncontents"
        );
    }

    #[tokio::test]
    async fn the_window_is_the_one_claude_gives_the_model() {
        let fake = FakeClaude::signed_in();
        fake.write(
            "usage",
            r#"{"type":"control_response","response":{"subtype":"success","request_id":"init"}}
{"type":"control_response","response":{"subtype":"success","request_id":"ask","response":{"totalTokens":1094,"maxTokens":967000,"rawMaxTokens":1000000}}}
"#,
        );
        let claude = provider(&fake);
        assert_eq!(claude.context_window("sonnet").await, Some(1_000_000));
        let args = fake.read("args");
        assert!(
            args.lines()
                .collect::<Vec<_>>()
                .windows(2)
                .any(|w| w == ["--model", "sonnet"])
        );
        assert!(fake.read("stdin").contains("get_context_usage"));

        // Asked once per model.
        std::fs::remove_file(fake.file("usage")).expect("remove");
        fake.write("events", "");
        assert_eq!(claude.context_window("sonnet").await, Some(1_000_000));
    }

    #[tokio::test]
    async fn a_claude_that_does_not_say_leaves_200k() {
        let fake = FakeClaude::signed_in();
        fake.write(
            "usage",
            r#"{"type":"control_response","response":{"subtype":"error","request_id":"ask"}}"#,
        );
        assert_eq!(provider(&fake).context_window("haiku").await, Some(200_000));
    }

    #[tokio::test]
    async fn the_models_are_the_ones_claude_code_offers() {
        let fake = FakeClaude::signed_in();
        // From 2.1.333, with no account, trimmed to the fields read here.
        fake.write(
            "events",
            r#"{"type":"system","subtype":"ui_invalidate"}
{"type":"control_response","response":{"subtype":"success","request_id":"models","response":{"models":[{"value":"default","resolvedModel":"claude-opus-5-5","displayName":"Default (recommended)"},{"value":"opus","resolvedModel":"claude-opus-5-5"},{"value":"fable","resolvedModel":"claude-fable-5-2"},{"value":"sonnet","resolvedModel":"claude-sonnet-5-5"},{"value":"haiku","resolvedModel":"claude-haiku-5-5"}]}}}
"#,
        );
        let claude = provider(&fake);
        let models = claude.list_models().await.expect("models");
        let want = [
            "claude-opus-5-5",
            "claude-fable-5-2",
            "claude-sonnet-5-5",
            "claude-haiku-5-5",
        ];
        assert_eq!(models, want);
        let asked: Value = serde_json::from_str(fake.read("stdin").trim()).expect("one line");
        assert_eq!(asked["request"]["subtype"], "initialize", "and no message");
        assert!(fake.read("args").contains("--safe-mode"));

        for model in ["opus", "fable", "claude-opus-4-8"] {
            assert!(claude.takes_unlisted(model), "{model}");
        }
        assert!(!claude.takes_unlisted("gpt-5"));
    }

    #[tokio::test]
    async fn models_that_are_not_listed_are_not_made_up() {
        let fake = FakeClaude::signed_in();
        fake.write("events", r#"{"type":"result","is_error":true}"#);
        let err = provider(&fake).list_models().await.expect_err("no list");
        assert!(err.to_string().contains("did not list"), "{err}");

        let old = json!([{"value": "default"}, {"value": "opus"}, {"value": "sonnet[1m]", "resolvedModel": "claude-sonnet-5"}]);
        let ids = offered(&old).expect("models");
        assert_eq!(ids, ["opus", "claude-sonnet-5[1m]"]);
        assert_eq!(offered(&json!([{"value": "default"}])), None);
    }

    #[tokio::test]
    async fn a_signed_out_claude_fails_the_turn_for_good() {
        let fake = FakeClaude::signed_in();
        fake.write(
            "events",
            r#"{"type":"result","is_error":true,"result":"Not logged in · Please run /login"}"#,
        );

        let mut stream = provider(&fake)
            .chat_stream(request(vec![ChatMessage::user("hi")]))
            .await
            .expect("stream starts");
        let err = stream.next().await.expect("an item").expect_err("fails");
        assert!(err.to_string().contains("claude auth login"), "{err}");
        assert!(!crate::llm::error_is_transient(&err));
    }

    #[test]
    fn a_rejected_sign_in_is_final_and_an_outage_is_retried() {
        let transient = |status: Value| {
            let event = json!({"is_error": true, "result": "No", "api_error_status": status});
            let err = turn_error(&event);
            assert!(err.to_string().contains("Claude Code: No"), "{err}");
            crate::llm::error_is_transient(&err)
        };
        assert!(!transient(json!(401)));
        for status in [json!(429), json!(529), Value::Null] {
            assert!(transient(status.clone()), "{status}");
        }
    }

    #[tokio::test]
    async fn a_child_that_dies_without_a_result_is_an_error() {
        let fake = FakeClaude::signed_in();
        fake.write("events", "");

        let mut stream = provider(&fake)
            .chat_stream(request(vec![ChatMessage::user("hi")]))
            .await
            .expect("stream starts");
        let err = stream.next().await.expect("an item").expect_err("fails");
        assert!(err.to_string().contains("exited before"), "{err}");
    }

    #[test]
    fn an_exported_key_is_used_or_left_out_only_when_the_user_says_which() {
        let key = Some("ANTHROPIC_API_KEY");
        assert!(leave_keys_out(Some(""), key).unwrap());
        assert!(!leave_keys_out(Some("ANTHROPIC_API_KEY"), key).unwrap());
        assert!(!leave_keys_out(None, None).unwrap());
        let err = leave_keys_out(None, key).unwrap_err().to_string();
        assert!(err.contains("ANTHROPIC_API_KEY is set"), "{err}");
        assert!(err.contains("api_key_env"), "{err}");
    }

    #[test]
    fn keys_leave_the_childs_environment_only_when_asked() {
        let removed = |keyless| {
            let mut command = tokio::process::Command::new("claude");
            child_env(&mut command, keyless);
            command
                .as_std()
                .get_envs()
                .filter(|(name, value)| {
                    value.is_none() && KEY_VARS.iter().any(|var| *name == OsStr::new(var))
                })
                .count()
        };
        assert_eq!(removed(true), 2);
        assert_eq!(removed(false), 0);
    }

    #[test]
    fn versions_are_read_from_the_start_of_the_version_line() {
        assert_eq!(parse_version("2.1.314 (Claude Code)"), Some((2, 1, 314)));
        assert_eq!(parse_version("garbage"), None);
        assert!(check_version("2.0.9 (Claude Code)").is_err());
        assert!(check_version("2.1.0 (Claude Code)").is_ok());
        assert!(check_version("3.0.0 (Claude Code)").is_ok());
        assert!(check_version("not a version").is_ok());
    }

    #[tokio::test]
    async fn a_headless_run_is_told_what_to_run_instead_of_being_asked() {
        let missing = FakeClaude::new(false);
        let err = provider(&missing)
            .health()
            .await
            .expect_err("not installed");
        assert_eq!(
            err.to_string(),
            format!("Claude Code is not installed. Install it with: {INSTALL_COMMAND}")
        );

        let signed_out = FakeClaude::new(true);
        let err = provider(&signed_out)
            .health()
            .await
            .expect_err("not signed in");
        assert_eq!(
            err.to_string(),
            "Claude Code is not signed in. Run: claude auth login"
        );

        let signed_in = FakeClaude::signed_in();
        provider(&signed_in).health().await.expect("signed in");
    }

    #[tokio::test]
    async fn the_loop_is_told_the_window_so_it_does_not_compact_on_bytes() {
        let fake = FakeClaude::signed_in();
        assert_eq!(
            provider(&fake).context_window("sonnet").await,
            Some(200_000)
        );
    }

    #[tokio::test]
    async fn tools_reach_the_model_as_native_calls() {
        let fake = FakeClaude::signed_in();
        assert!(
            provider(&fake)
                .supports_native_tools("sonnet")
                .await
                .unwrap()
        );
    }

    #[test]
    fn the_stored_entry_selects_this_kind_and_is_not_priced_by_the_token() {
        let config = provider_config();
        assert_eq!(config.kind.as_str(), "claudecode");
        assert_eq!(config.usd_per_mtok_in, Some(0.0));
        assert_eq!(config.usd_per_mtok_out, Some(0.0));
    }
}

//! A `claude` child kept alive across the calls of one conversation.
//!
//! Starting `claude -p` costs about a second, and a child that is handed the
//! whole history again on every call cannot give the model real turns or keep
//! its prompt cache. So a call with tools opens a session: the child gets
//! Wizard's tools through the [`Bridge`] and stays up. The next call for the
//! same conversation only adds to it, either the results of the tool calls
//! the child is waiting on or the user's next message.
//!
//! A call that does not continue a live session starts a new child from the
//! transcript, exactly as a call without tools does. That is the first call,
//! the one after the history was rewritten (a compaction, a reply that was
//! interrupted) and the one after the child's fixed half changed: model,
//! effort, system prompt or tools, as when `tool_search` loads one.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::process::Stdio;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures_util::stream;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::bridge::{Bridge, SERVER, TOOL_PREFIX};
use super::{
    Cli, delta_chunk, encode, final_chunk, push_text, refusal_notice, split_system, user_line,
};
use crate::llm::refusal::is_refusal;
use crate::llm::{
    ChatChunk, ChatMessage, ChatRequest, ChatStream, ContentBlock, FunctionCall, Role, ToolCall,
};

/// Idle children kept for the conversations most likely to come back: the
/// main loop and a few subagents.
const KEPT: usize = 4;
static KEEP: AtomicUsize = AtomicUsize::new(KEPT);
const IDLE_LIMIT: Duration = Duration::from_secs(15 * 60);
/// How long a child waits on tool results. A subagent or a build can run past [`IDLE_LIMIT`],
/// but a turn stopped at a tool may never be gone on with, and the prompt cache a waiting
/// child is kept for lasts an hour at most.
const TOOLS_LIMIT: Duration = Duration::from_secs(2 * 60 * 60);

// Each turn builds a fresh provider, so the pool of idle children cannot live on it.
static IDLE: Mutex<Vec<Session>> = Mutex::new(Vec::new());

pub struct Session {
    /// The child's fixed half: binary, model, effort, system prompt, tools.
    key: u64,
    bridge: Bridge,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    child: Child,
    stderr: JoinHandle<String>,
    _files: [tempfile::NamedTempFile; 2],
    /// Where the closing run of user messages of the request that produced
    /// the last reply began, and a fingerprint of each message in that run.
    closing: Vec<u64>,
    from: usize,
    /// Fingerprint of the messages before `from`, what the child has read and kept.
    head: u64,
    /// Tool calls the child is waiting on. Empty once its turn has ended.
    pending: Vec<String>,
    /// How the results just handed over begin, by call id, until the child
    /// says it gave them to the model.
    given: HashMap<String, String>,
    /// The user said something with those results, and the child has not said
    /// yet that the model read it.
    unread: bool,
    calls: Vec<ToolCall>,
    /// The text of the reply in progress, then of the last one given.
    said: String,
    usage: Value,
    /// `cache_creation` of the reply now streaming.
    cache_creation: Value,
    used: Instant,
    /// The reply to the last request has started.
    heard: bool,
    /// The child's output has ended.
    gone: bool,
    /// The model the child fell back to when safeguards flagged a request. It
    /// stays on it for as long as it lives.
    served_by: Option<String>,
    /// The model the reply being read names.
    model: Option<String>,
}

/// What a request adds to a live session.
enum Next {
    /// What each call gave, then what the user said meanwhile.
    Results(Vec<(String, Vec<Value>)>, Option<Value>),
    User(Value),
}

pub async fn chat(cli: &Cli, request: ChatRequest, keyless: bool) -> Result<ChatStream> {
    let (system, _) = split_system(&request.messages);
    let key = key(cli, &request, &system, keyless);

    // Handing the request to a parked child fails only if it has died.
    let resumed = match take(key, &request.messages) {
        Some((mut session, next)) => session.resume(next).await.ok().map(|()| session),
        None => None,
    };
    let fresh = Fresh {
        cli: cli.clone(),
        system: system.to_string(),
        request,
        key,
        keyless,
    };
    // A parked child can also die unnoticed, so one more may have to be
    // started while the reply is read. A new one is not replaced again.
    let (session, fresh) = match resumed {
        Some(mut session) => {
            session.expect_reply(&fresh.request.messages);
            (session, Some(fresh))
        }
        None => (fresh.start().await?, None),
    };

    Ok(Box::pin(stream::try_unfold(
        Some((session, fresh)),
        |state| async move {
            let Some((mut session, mut fresh)) = state else {
                return Ok(None);
            };
            let chunk = loop {
                match session.next().await {
                    Ok(chunk) => break chunk,
                    Err(err) => match fresh.take() {
                        Some(fresh) if session.gone && !session.heard => {
                            tracing::debug!("the idle claude child was gone: {err:#}");
                            session = fresh.start().await?;
                        }
                        _ => return Err(err),
                    },
                }
            };
            if chunk.done {
                keep(session);
                return Ok(Some((chunk, None)));
            }
            Ok(Some((chunk, Some((session, fresh)))))
        },
    )))
}

/// What a new child is started from.
struct Fresh {
    cli: Cli,
    system: String,
    request: ChatRequest,
    key: u64,
    keyless: bool,
}

impl Fresh {
    /// A new child that has been handed the whole conversation.
    async fn start(&self) -> Result<Session> {
        let messages = &self.request.messages;
        tracing::debug!(messages = messages.len(), "starting a claude child");
        let mut session = Session::open(
            &self.cli,
            &self.request,
            &self.system,
            self.key,
            self.keyless,
        )
        .await?;
        // A child that has stopped reading has gone, and reading the reply
        // says why in its own words. More than a pipe holds finds that out
        // here first.
        if let Err(err) = session.send(&encode(messages, TOOL_PREFIX).1).await {
            let io = err.downcast_ref::<std::io::Error>();
            if io.map(std::io::Error::kind) != Some(std::io::ErrorKind::BrokenPipe) {
                return Err(err);
            }
        }
        session.expect_reply(messages);
        Ok(session)
    }
}

fn key(cli: &Cli, request: &ChatRequest, system: &str, keyless: bool) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    cli.program.hash(&mut hasher);
    request.model.hash(&mut hasher);
    effort(request).hash(&mut hasher);
    system.hash(&mut hasher);
    keyless.hash(&mut hasher);
    serde_json::to_string(&request.tools)
        .unwrap_or_default()
        .hash(&mut hasher);
    hasher.finish()
}

/// What the messages say, as one number. The child keeps what it was sent, so
/// a history edited behind it (an old tool result elided, a result cut down)
/// is not the conversation it holds, and its next prompt count would still be
/// the old, larger one.
fn fingerprint(messages: &[ChatMessage]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    serde_json::to_string(messages)
        .unwrap_or_default()
        .hash(&mut hasher);
    hasher.finish()
}

/// The first letters and digits of a tool result's text, to know it by.
/// Claude Code may trim or wrap what it passes on.
fn opening(content: &Value) -> String {
    let texts = content.as_array().into_iter().flatten();
    texts
        .filter_map(|block| block["text"].as_str())
        .chain(content.as_str())
        .flat_map(str::chars)
        .filter(|c| c.is_alphanumeric())
        .take(60)
        .collect()
}

fn effort(request: &ChatRequest) -> Option<&str> {
    request.options.as_ref()?.reasoning_effort.as_deref()
}

fn take(key: u64, messages: &[ChatMessage]) -> Option<(Session, Next)> {
    let mut idle = IDLE.lock().expect("session lock");
    expire(&mut idle);
    let (index, next) = idle.iter().enumerate().find_map(|(index, session)| {
        (session.key == key)
            .then(|| session.continues(messages))
            .flatten()
            .map(|next| (index, next))
    })?;
    Some((idle.remove(index), next))
}

/// Kill the children that have sat past their limit.
fn expire(idle: &mut Vec<Session>) {
    idle.retain(|session| session.used.elapsed() < session.limit());
}

/// Kill every idle child, for when the conversations they kept are over. A
/// child mid-reply is not here: its stream owns it, and dropping the stream
/// kills it.
pub fn close_idle() {
    let idle = std::mem::take(&mut *IDLE.lock().unwrap_or_else(|e| e.into_inner()));
    drop(idle);
}

/// Keep up to `count` idle children, for a run that holds that many
/// conversations open at once. With fewer, each step of the others would
/// start a new child and replay its history uncached.
pub fn keep_up_to(count: usize) {
    KEEP.store(count, Ordering::Relaxed);
}

/// Park `session` for its conversation's next call. Past [`KEPT`], the oldest
/// child whose turn has ended goes first: one waiting on tool results is
/// mid-turn and certain to be asked again, while a finished subagent's may
/// never be. Evicting by age alone dropped the main loop's child whenever
/// four subagents finished during one of its steps, and its next step then
/// replayed the whole conversation into a new child uncached.
fn keep(mut session: Session) {
    session.used = Instant::now();
    let at = session.used + session.limit();
    let mut idle = IDLE.lock().expect("session lock");
    idle.push(session);
    while idle.len() > KEEP.load(Ordering::Relaxed) {
        let ended = idle.iter().position(|session| session.pending.is_empty());
        idle.remove(ended.unwrap_or(0));
    }
    drop(idle);
    // The next call may be days away, so the limit cannot wait for it. A call
    // and this timer take turns at the list: the call gets a child that is
    // still in it, or starts one.
    tokio::spawn(async move {
        tokio::time::sleep_until(at).await;
        expire(&mut IDLE.lock().expect("session lock"));
    });
}

impl Session {
    /// How long this one may sit unused.
    fn limit(&self) -> Duration {
        match self.pending.is_empty() {
            true => IDLE_LIMIT,
            false => TOOLS_LIMIT,
        }
    }

    async fn open(
        cli: &Cli,
        request: &ChatRequest,
        system: &str,
        key: u64,
        keyless: bool,
    ) -> Result<Self> {
        let bridge = Bridge::start(&request.tools).await?;
        let write = |text: &str| -> Result<tempfile::NamedTempFile> {
            let mut file = tempfile::NamedTempFile::new()?;
            std::io::Write::write_all(&mut file, text.as_bytes())?;
            Ok(file)
        };
        let system_file = write(system).context("writing the system prompt for Claude Code")?;
        let config_file = write(&bridge.config().to_string())
            .context("writing the tool bridge config for Claude Code")?;

        let mut command = tokio::process::Command::new(&cli.program);
        command
            .args(["-p", "--input-format", "stream-json"])
            .args(["--output-format", "stream-json", "--verbose"])
            .args(["--include-partial-messages", "--replay-user-messages"])
            .args(["--tools", "", "--strict-mcp-config", "--mcp-config"])
            .arg(config_file.path())
            .args(["--allowedTools", &format!("mcp__{SERVER}")])
            .args(["--setting-sources", "", "--disable-slash-commands"])
            .arg("--no-session-persistence")
            .args(["--model", &request.model])
            .arg("--system-prompt-file")
            .arg(system_file.path());
        if let Some(effort) = effort(request) {
            command.args(["--effort", effort]);
        }
        // Wizard already bounds how long a tool runs and how much it returns.
        // Left alone, Claude Code gives up on a call after five silent minutes
        // (or two, where backgrounding is on), and the model goes on without
        // the result.
        let mut child = super::child_env(&mut command, keyless)
            .env("MCP_TOOL_TIMEOUT", "86400000")
            .env("CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT", "0")
            .env("CLAUDE_CODE_MCP_AUTO_BACKGROUND_MS", "0")
            .env("MAX_MCP_OUTPUT_TOKENS", "1000000")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("starting {}", cli.program.display()))?;

        let stdin = child.stdin.take().context("claude has no stdin")?;
        let stdout = child.stdout.take().context("claude has no stdout")?;
        let mut stderr = child.stderr.take().context("claude has no stderr")?;
        let stderr = tokio::spawn(async move {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text).await;
            text
        });
        Ok(Self {
            key,
            bridge,
            stdin,
            lines: BufReader::new(stdout).lines(),
            child,
            stderr,
            _files: [system_file, config_file],
            closing: Vec::new(),
            from: 0,
            head: 0,
            pending: Vec::new(),
            given: HashMap::new(),
            unread: false,
            calls: Vec::new(),
            said: String::new(),
            usage: Value::Null,
            cache_creation: Value::Null,
            used: Instant::now(),
            heard: false,
            gone: false,
            served_by: None,
            model: None,
        })
    }

    /// Hand a parked child what the request adds.
    async fn resume(&mut self, next: Next) -> Result<()> {
        match next {
            Next::Results(results, said) => {
                // Claude Code reads what arrives during a turn along with
                // the turn's next tool result, so it has to be there first.
                if let Some(line) = said {
                    self.send(&line).await?;
                    self.unread = true;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                for (id, content) in results {
                    self.given.insert(id.clone(), opening(&json!(content)));
                    self.bridge.answer(&id, content);
                }
            }
            Next::User(line) => self.send(&line).await?,
        }
        Ok(())
    }

    /// Note what was sent, to tell this conversation's next request by.
    fn expect_reply(&mut self, messages: &[ChatMessage]) {
        let closing = messages
            .iter()
            .rev()
            .take_while(|m| m.role == Role::User)
            .count();
        self.from = messages.len() - closing;
        self.head = fingerprint(&messages[..self.from]);
        self.closing = messages[self.from..]
            .iter()
            .map(|message| fingerprint(std::slice::from_ref(message)))
            .collect();
        self.pending.clear();
        self.said.clear();
        self.heard = false;
    }

    async fn send(&mut self, line: &Value) -> Result<()> {
        self.stdin
            .write_all(format!("{line}\n").as_bytes())
            .await
            .context("writing to claude")?;
        self.stdin.flush().await.context("writing to claude")
    }

    /// What `messages` adds, if it is this session's conversation one step on:
    /// the reply this session gave, then either the results of every call it
    /// is waiting on or what the user said next.
    ///
    /// The user messages that closed the last request need not come back:
    /// the loop sends its per-step notes (how full the context is, the clock)
    /// last and drops them again, and the child has already read them. The
    /// ones that do come back must be the ones it read: they are all that
    /// tells two conversations apart when nothing came before them.
    fn continues(&self, messages: &[ChatMessage]) -> Option<Next> {
        if fingerprint(messages.get(..self.from)?) != self.head {
            return None;
        }
        let kept = messages
            .get(self.from..)?
            .iter()
            .zip(&self.closing)
            .take_while(|(message, read)| {
                message.role == Role::User && fingerprint(std::slice::from_ref(*message)) == **read
            })
            .count();
        let (reply, added) = messages.get(self.from + kept..)?.split_first()?;
        let said: String = reply
            .content
            .iter()
            .filter_map(ContentBlock::as_text)
            .collect();
        if reply.role != Role::Assistant
            || said.trim() != self.said.trim()
            || added.is_empty()
            || added.iter().any(|message| message.role == Role::Assistant)
        {
            return None;
        }
        if self.pending.is_empty() {
            if added.iter().any(|message| message.role == Role::Tool) {
                return None;
            }
            return Some(Next::User(user_line(added, None)));
        }

        let (said, added): (Vec<_>, Vec<_>) =
            added.iter().partition(|message| message.said_by_user());
        let mut results: Vec<(String, Vec<Value>)> = Vec::new();
        let mut loose = Vec::new();
        for block in added.iter().flat_map(|message| &message.content) {
            match block {
                ContentBlock::ToolResult(result) if self.pending.contains(&result.tool_use_id) => {
                    let mut content = Vec::new();
                    push_text(&mut content, result.content.clone());
                    results.push((result.tool_use_id.clone(), content));
                }
                ContentBlock::Text(text) => push_text(&mut loose, text.text.clone()),
                ContentBlock::Image(image) => loose.push(json!({
                    "type": "image", "data": image.b64, "mimeType": image.mime,
                })),
                _ => {}
            }
        }
        let answered = |id: &String| results.iter().any(|(answered, _)| answered == id);
        if !self.pending.iter().all(answered) {
            return None;
        }
        // The loop's own notes ride along with the last result. What the user
        // said must not: the model takes orders from a user, and rightly
        // ignores the ones it finds in the output of a command.
        results.last_mut()?.1.extend(loose);
        let said: Vec<ChatMessage> = said.into_iter().cloned().collect();
        Some(Next::Results(
            results,
            (!said.is_empty()).then(|| user_line(&said, None)),
        ))
    }

    async fn next(&mut self) -> Result<ChatChunk> {
        while let Some(line) = self.lines.next_line().await? {
            let Ok(event) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            match event["type"].as_str() {
                Some("stream_event") => {
                    let inner = &event["event"];
                    if let Some(chunk) = delta_chunk(inner) {
                        if let (false, Some(message)) = (chunk.thinking, &chunk.message) {
                            self.said.push_str(&message.text());
                        }
                        return Ok(chunk);
                    }
                    // Only `message_start` says how long the cache writes are
                    // kept for.
                    if inner["type"] == "message_start" {
                        // Not any event: the end of the reply that called a
                        // tool is still in the pipe when its result goes in.
                        self.heard = true;
                        self.model = super::message_model(inner);
                        if self.unread {
                            bail!(
                                "Claude Code answered before it read what the user said; starting it again"
                            );
                        }
                        self.cache_creation = inner["message"]["usage"]["cache_creation"].clone();
                        if let Some(chunk) = super::opening_chunk(inner) {
                            return Ok(chunk);
                        }
                    }
                    if inner["type"] == "message_delta" {
                        self.usage = inner["usage"].clone();
                        if self.usage.is_object() {
                            self.usage["cache_creation"] = self.cache_creation.take();
                        }
                        // The retry on the fallback model makes its own calls.
                        if is_refusal(inner["delta"]["stop_reason"].as_str()) {
                            self.calls.clear();
                        }
                        if inner["delta"]["stop_reason"] == "tool_use" && !self.calls.is_empty() {
                            let calls = std::mem::take(&mut self.calls);
                            self.pending = calls.iter().map(|call| call.id.clone()).collect();
                            let message = ChatMessage::assistant_turn("", Vec::new(), calls);
                            return Ok(ChatChunk {
                                served_by: self.served_by.clone(),
                                model: self.model.clone(),
                                ..final_chunk(&self.usage, Some("tool_use"), Some(message))
                            });
                        }
                    }
                }
                Some("assistant") => {
                    let blocks = event["message"]["content"].as_array();
                    for block in blocks.into_iter().flatten() {
                        self.note_call(block);
                    }
                }
                Some("user") => self.check_results(&event)?,
                Some("system") => {
                    if let Some(notice) = refusal_notice(&event, &mut self.served_by) {
                        return Ok(notice);
                    }
                }
                Some("result") => {
                    if event["is_error"].as_bool().unwrap_or(false) {
                        return Err(super::turn_error(&event));
                    }
                    let usage = if self.usage.is_null() {
                        &event["usage"]
                    } else {
                        &self.usage
                    };
                    return Ok(ChatChunk {
                        served_by: self.served_by.clone(),
                        model: self.model.clone(),
                        ..final_chunk(usage, event["stop_reason"].as_str(), None)
                    });
                }
                _ => {}
            }
        }
        self.gone = true;
        let status = self.child.wait().await?;
        let stderr = (&mut self.stderr).await.unwrap_or_default();
        bail!(
            "claude exited before finishing the reply ({status}): {}",
            stderr.trim()
        );
    }

    /// Whether the model read the results it was given. If the child answered a
    /// call itself in the meantime (a timeout of its own, say), what it says
    /// next is a reply to something Wizard never sent. The error drops the
    /// child, and the retry starts another one from the transcript.
    fn check_results(&mut self, event: &Value) -> Result<()> {
        if event["isReplay"] == true {
            self.unread = false;
        }
        for block in event["message"]["content"].as_array().into_iter().flatten() {
            let id = block["tool_use_id"].as_str().unwrap_or_default();
            let Some(given) = self.given.remove(id) else {
                continue;
            };
            let read = opening(&block["content"]);
            if block["is_error"] == true || !(read.contains(&given) || given.contains(&read)) {
                bail!("Claude Code stopped waiting for a tool's result; starting it again");
            }
        }
        Ok(())
    }

    fn note_call(&mut self, block: &Value) {
        let (Some(id), Some(name)) = (block["id"].as_str(), block["name"].as_str()) else {
            return;
        };
        let Some(name) = name.strip_prefix(TOOL_PREFIX) else {
            // Claude Code refuses this one itself and the loop never hears of it.
            if block["type"] == "tool_use" {
                tracing::warn!(tool = name, "claude called a tool it was not given");
            }
            return;
        };
        if block["type"] != "tool_use" || self.calls.iter().any(|call| call.id == id) {
            return;
        }
        self.calls.push(ToolCall {
            id: id.to_string(),
            function: FunctionCall {
                name: name.to_string(),
                arguments: block["input"].clone(),
            },
        });
    }
}

#[cfg(all(test, unix))]
mod tests {
    use futures_util::StreamExt;

    use super::super::fake::FakeClaude;
    use super::*;
    use crate::llm::ToolSpec;

    const CALL_EVENTS: &str = r#"{"type":"stream_event","event":{"type":"message_start","message":{"usage":{"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":100}}}}}
{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Reading."}}}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"mcp__wizard__read_file","input":{"path":"a"}}]}}
{"type":"stream_event","event":{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"input_tokens":2,"cache_creation_input_tokens":100,"cache_read_input_tokens":0,"output_tokens":9}}}
"#;
    const CALL: &str = r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"read_file","arguments":{"path":"a"},"_meta":{"claudecode/toolUseId":"toolu_1"}}}"#;
    const EVENTS: &str = r#"{"type":"stream_event","event":{"type":"message_start","message":{"usage":{"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":20}}}}}
{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Plinth."}}}
{"type":"stream_event","event":{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":3,"cache_creation_input_tokens":20,"cache_read_input_tokens":100,"output_tokens":4}}}
{"type":"result","is_error":false,"stop_reason":"end_turn","usage":{"input_tokens":5,"cache_creation_input_tokens":120,"cache_read_input_tokens":100,"output_tokens":13}}
"#;

    const FALLBACK: &str = r#"{"type":"system","subtype":"model_refusal_fallback","trigger":"refusal","direction":"retry","scope":"session","original_model":"claude-fable-5-2","fallback_model":"claude-opus-4-8","api_refusal_category":"cyber","content":"x"}"#;

    fn request(messages: Vec<ChatMessage>) -> ChatRequest {
        ChatRequest {
            model: "haiku".to_string(),
            messages,
            tools: vec![ToolSpec::function(
                "read_file",
                "Read a file.",
                json!({"type": "object", "properties": {"path": {"type": "string"}}}),
            )],
            stream: true,
            options: None,
        }
    }

    /// The idle children are one list for the whole process, so tests that
    /// park children take turns.
    static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    async fn reply(cli: &Cli, messages: &[ChatMessage]) -> (String, ChatChunk) {
        let stream = chat(cli, request(messages.to_vec()), false)
            .await
            .expect("starts");
        let chunks: Vec<ChatChunk> = stream.map(|chunk| chunk.expect("chunk")).collect().await;
        let text = chunks
            .iter()
            .filter(|chunk| !chunk.done)
            .filter_map(|chunk| Some(chunk.message.as_ref()?.text()))
            .collect();
        (text, chunks.into_iter().last().expect("a final chunk"))
    }

    #[tokio::test]
    async fn one_child_serves_the_tool_call_its_result_and_the_next_turn() {
        let _serial = SERIAL.lock().await;
        if std::process::Command::new("curl")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipped: the fake claude needs curl to reach the bridge");
            return;
        }
        let fake = FakeClaude::signed_in();
        fake.write("call-events", CALL_EVENTS);
        fake.write("call", CALL);
        fake.write("events", EVENTS);
        let cli = Cli::find_in(Some(&fake.path()), None).expect("the fake");

        let mut messages = vec![
            ChatMessage::system("You are Wizard."),
            ChatMessage::user("What is in a?"),
        ];
        let (text, last) = reply(&cli, &messages).await;
        assert_eq!(text, "Reading.");
        assert_eq!(last.done_reason.as_deref(), Some("tool_use"));
        assert_eq!(last.prompt_eval_count, Some(102));
        assert_eq!(last.cache.write_1h, 100);
        let mut turn = last.message.expect("the tool call");
        let calls = turn.take_tool_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "toolu_1");
        assert_eq!(calls[0].function.name, "read_file");
        assert_eq!(calls[0].function.arguments, json!({"path": "a"}));

        messages.push(ChatMessage::assistant_turn("Reading.", Vec::new(), calls));
        messages.push(ChatMessage::tool_result("toolu_1", "read_file", "plinth"));
        let (text, last) = reply(&cli, &messages).await;
        assert_eq!(text, "Plinth.");
        assert_eq!(last.done_reason.as_deref(), Some("end_turn"));
        assert_eq!(last.prompt_eval_count, Some(123));
        assert_eq!(last.cache.write_1h, 20);
        let result: Value = serde_json::from_str(&fake.read("tool-result")).expect("JSON-RPC");
        assert_eq!(result["id"], 7);
        assert_eq!(
            result["result"]["content"],
            json!([{"type": "text", "text": "plinth"}])
        );

        messages.push(ChatMessage::assistant("Plinth."));
        messages.push(ChatMessage::user("Again?"));
        let (text, _) = reply(&cli, &messages).await;
        assert_eq!(text, "Plinth.");

        assert_eq!(fake.read("starts").lines().count(), 1);
        let sent = fake.read("stdin");
        let sent: Vec<Value> = sent
            .lines()
            .map(|line| serde_json::from_str(line).expect("a JSON line"))
            .collect();
        assert_eq!(sent.len(), 2);
        assert_eq!(
            sent[1]["message"]["content"],
            json!([{"type": "text", "text": "Again?"}])
        );
        let args = fake.read("args");
        assert!(args.lines().any(|arg| arg == "--mcp-config"), "{args}");
        assert!(args.lines().any(|arg| arg == "mcp__wizard"), "{args}");
    }

    #[tokio::test]
    async fn a_child_that_exits_at_once_says_why_however_long_the_transcript() {
        let _serial = SERIAL.lock().await;
        let fake = FakeClaude::signed_in();
        fake.write("refuses", "not allowed to run here");
        let cli = Cli::find_in(Some(&fake.path()), None).expect("the fake");
        for size in [10, 400_000] {
            let messages = vec![ChatMessage::user("x".repeat(size))];
            let chunks: Vec<Result<ChatChunk>> = match chat(&cli, request(messages), false).await {
                Ok(stream) => stream.collect().await,
                Err(err) => vec![Err(err)],
            };
            let err = chunks.into_iter().find_map(Result::err).expect("an error");
            let said = format!("{err:#}");
            assert!(said.contains("not allowed to run here"), "{size}: {said}");
        }
    }

    /// Killed while parked, or ending on the next line it reads: either way
    /// nothing answers, and there is no error to retry.
    #[tokio::test]
    async fn a_child_that_died_while_parked_is_replaced_at_once() {
        let _serial = SERIAL.lock().await;
        let fake = FakeClaude::signed_in();
        fake.write("call-events", "");
        fake.write("call", "");
        fake.write("events", EVENTS);
        let cli = Cli::find_in(Some(&fake.path()), None).expect("the fake");
        let mut messages = vec![ChatMessage::user("Are you there?")];
        reply(&cli, &messages).await;

        for (round, killed) in [(2, true), (3, false)] {
            if killed {
                let pid = fake
                    .read("pids")
                    .lines()
                    .last()
                    .expect("a child")
                    .to_string();
                let status = std::process::Command::new("kill")
                    .args(["-9", &pid])
                    .status()
                    .expect("kill");
                assert!(status.success());
                tokio::time::sleep(Duration::from_millis(300)).await;
            } else {
                fake.write("die", "");
            }
            messages.push(ChatMessage::assistant("Plinth."));
            messages.push(ChatMessage::user("Still there?"));
            let (text, _) = reply(&cli, &messages).await;
            assert_eq!(text, "Plinth.");
            assert_eq!(fake.read("starts").lines().count(), round);
        }
    }

    /// The reply that made the call ends after Wizard has stopped reading,
    /// so those lines are read with the answer to the result. They are no
    /// sign that the child heard it.
    #[tokio::test]
    async fn a_child_killed_during_a_tool_call_is_replaced_at_once() {
        let _serial = SERIAL.lock().await;
        if std::process::Command::new("curl")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipped: the fake claude needs curl to reach the bridge");
            return;
        }
        let stop = r#"{"type":"stream_event","event":{"type":"content_block_stop","index":0}}
{"type":"stream_event","event":{"type":"message_stop"}}
"#;
        let fake = FakeClaude::signed_in();
        fake.write("call-events", &format!("{CALL_EVENTS}{stop}"));
        fake.write("call", CALL);
        fake.write("events", EVENTS);
        let cli = Cli::find_in(Some(&fake.path()), None).expect("the fake");
        let mut messages = vec![ChatMessage::user("What is in a, again?")];
        let (_, last) = reply(&cli, &messages).await;
        let calls = last.message.expect("the tool call").take_tool_calls();

        let pid = fake.read("pids").trim().to_string();
        let status = std::process::Command::new("kill")
            .args(["-9", &pid])
            .status()
            .expect("kill");
        assert!(status.success());
        tokio::time::sleep(Duration::from_millis(300)).await;
        // the next child has nothing to call
        fake.write("call-events", "");
        fake.write("call", "");

        messages.push(ChatMessage::assistant_turn("Reading.", Vec::new(), calls));
        messages.push(ChatMessage::tool_result("toolu_1", "read_file", "plinth"));
        let (text, _) = reply(&cli, &messages).await;
        assert_eq!(text, "Plinth.");
        assert_eq!(fake.read("starts").lines().count(), 2);
    }

    /// An order found in the output of a command is one the model does well to
    /// ignore, so what the user says while a tool runs goes in as the user's.
    #[tokio::test]
    async fn what_the_user_says_after_an_interrupt_is_a_user_message() {
        let _serial = SERIAL.lock().await;
        if std::process::Command::new("curl")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipped: the fake claude needs curl to reach the bridge");
            return;
        }
        let never_mind = json!({"type": "user", "isReplay": true, "message": {
            "role": "user", "content": [{"type": "text", "text": "Never mind."}]}});
        // The second child answers without having read it.
        for (echoed, read) in [
            (format!("{never_mind}\n{EVENTS}"), true),
            (EVENTS.into(), false),
        ] {
            let fake = FakeClaude::signed_in();
            fake.write("call-events", CALL_EVENTS);
            fake.write("call", CALL);
            fake.write("events", &echoed);
            let cli = Cli::find_in(Some(&fake.path()), None).expect("the fake");
            let mut messages = vec![ChatMessage::user(format!("What is in a? {read}"))];
            let (_, last) = reply(&cli, &messages).await;
            let calls = last.message.expect("the tool call").take_tool_calls();
            messages.push(ChatMessage::assistant_turn("Reading.", Vec::new(), calls));
            let result = "(not executed: interrupted by user)";
            messages.push(ChatMessage::tool_result("toolu_1", "read_file", result));
            messages.push(ChatMessage::user("Never mind."));
            messages.push(ChatMessage::user("[time budget] 5m left"));

            let stream = chat(&cli, request(messages), false).await.expect("goes on");
            let chunks: Vec<Result<ChatChunk>> = stream.collect().await;
            let reply = chunks.into_iter().collect::<Result<Vec<_>>>();
            assert_eq!(reply.is_ok(), read);
            if let Err(err) = reply {
                assert!(crate::llm::error_is_transient(&err), "{err:#}");
                continue;
            }
            let given: Value = serde_json::from_str(&fake.read("tool-result")).expect("JSON-RPC");
            assert_eq!(
                given["result"]["content"],
                json!([{"type": "text", "text": result}, {"type": "text", "text": "[time budget] 5m left"}])
            );
            let ended = Instant::now();
            while fake.read("stdin").lines().count() < 2 {
                assert!(ended.elapsed() < Duration::from_secs(10), "never sent");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let sent = fake.read("stdin");
            let sent: Value =
                serde_json::from_str(sent.lines().nth(1).expect("a line")).expect("JSON");
            assert_eq!(
                sent["message"]["content"],
                json!([{"type": "text", "text": "Never mind."}])
            );
            assert_eq!(fake.read("starts").lines().count(), 1);
        }
    }

    /// Recorded from 2.1.358, which stopped waiting on a server that was quiet
    /// for five minutes and let the model go on without the result.
    #[tokio::test]
    async fn a_child_that_gave_up_on_a_result_is_replaced() {
        let _serial = SERIAL.lock().await;
        let fake = FakeClaude::signed_in();
        let echo = |text: &str, failed: bool| {
            json!({"type": "user", "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_1", "is_error": failed,
                 "content": [{"type": "text", "text": text}]}]}})
        };
        let cli = Cli::find_in(Some(&fake.path()), None).expect("the fake");
        for (echoed, failed, starts) in [
            ("plinth, as said", false, 1),
            ("sent no response or progress for 300s", true, 2),
            ("moved to the background", false, 2),
        ] {
            fake.write("starts", "");
            fake.write("call-events", CALL_EVENTS);
            fake.write("call", "");
            fake.write("events", &format!("{}\n{EVENTS}", echo(echoed, failed)));
            let mut messages = vec![ChatMessage::user(format!("What is in a? {echoed}"))];
            let (_, last) = reply(&cli, &messages).await;
            let calls = last.message.expect("the tool call").take_tool_calls();
            messages.push(ChatMessage::assistant_turn("Reading.", Vec::new(), calls));
            messages.push(ChatMessage::tool_result(
                "toolu_1",
                "read_file",
                "plinth, as said",
            ));
            let read = async |messages: &[ChatMessage]| {
                let stream = chat(&cli, request(messages.to_vec()), false).await?;
                let chunks: Vec<Result<ChatChunk>> = stream.collect().await;
                chunks.into_iter().collect::<Result<Vec<_>>>()
            };
            let first = read(&messages).await;
            assert_eq!(first.is_err(), starts == 2, "{echoed}");
            if let Err(err) = first {
                assert!(crate::llm::error_is_transient(&err), "{err:#}");
                fake.write("call-events", "");
                fake.write("events", EVENTS);
                assert!(read(&messages).await.is_ok(), "{echoed}");
            }
            assert_eq!(fake.read("starts").lines().count(), starts, "{echoed}");
        }
    }

    /// The child stays on the model it fell back to, so every later reply it
    /// gives says so, and only the switch itself is announced.
    #[tokio::test]
    async fn a_safeguard_fallback_is_announced_and_lasts_with_the_child() {
        let _serial = SERIAL.lock().await;
        let fake = FakeClaude::signed_in();
        fake.write("call-events", "");
        fake.write("call", "");
        fake.write("events", &format!("{FALLBACK}\n{EVENTS}"));
        let cli = Cli::find_in(Some(&fake.path()), None).expect("the fake");
        let mut messages = vec![ChatMessage::user("fallback, please")];

        let stream = chat(&cli, request(messages.clone()), false)
            .await
            .expect("starts");
        let chunks: Vec<ChatChunk> = stream.map(|chunk| chunk.expect("chunk")).collect().await;
        let notices: Vec<&str> = chunks.iter().filter_map(|c| c.notice.as_deref()).collect();
        assert_eq!(
            notices,
            [
                "safeguards flagged this request (cyber): switched from claude-fable-5-2 to claude-opus-4-8"
            ]
        );
        let last = chunks.last().expect("a final chunk");
        assert_eq!(last.served_by.as_deref(), Some("claude-opus-4-8"));

        fake.write("events", EVENTS);
        messages.push(ChatMessage::assistant("Plinth."));
        messages.push(ChatMessage::user("Again?"));
        let (_, last) = reply(&cli, &messages).await;
        assert_eq!(fake.read("starts").lines().count(), 1);
        assert_eq!(last.served_by.as_deref(), Some("claude-opus-4-8"));
        assert_eq!(last.notice, None);
    }

    /// The loop ends every request with notes that change each step (how
    /// full the context is, the clock) and drops them again before the next.
    /// A note must not look like a rewritten history, or past the first note
    /// every step would start a new child and replay the whole conversation
    /// into it uncached.
    #[tokio::test]
    async fn twenty_steps_with_a_new_note_each_keep_one_child() {
        let _serial = SERIAL.lock().await;
        if std::process::Command::new("curl")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipped: the fake claude needs curl to reach the bridge");
            return;
        }
        let fake = FakeClaude::signed_in();
        fake.write("call-every", "");
        fake.write("call-events", CALL_EVENTS);
        fake.write("call", CALL);
        fake.write("events", EVENTS);
        let cli = Cli::find_in(Some(&fake.path()), None).expect("the fake");
        let note = |step: usize| ChatMessage::user(format!("[context pressure] {step}0k tok"));

        let mut messages = vec![ChatMessage::system("You are Wizard.")];
        for turn in 0..10 {
            messages.push(ChatMessage::user(format!("turn {turn}")));
            messages.push(note(2 * turn));
            let (_, last) = reply(&cli, &messages).await;
            messages.pop();
            let calls = last.message.expect("the tool call").take_tool_calls();
            messages.push(ChatMessage::assistant_turn("Reading.", Vec::new(), calls));
            messages.push(ChatMessage::tool_result("toolu_1", "read_file", "plinth"));
            messages.push(note(2 * turn + 1));
            let (text, _) = reply(&cli, &messages).await;
            assert_eq!(text, "Plinth.");
            messages.pop();
            messages.push(ChatMessage::assistant("Plinth."));
        }

        assert_eq!(fake.read("starts").lines().count(), 1);
        let sent = fake.read("stdin");
        assert_eq!(sent.lines().count(), 10);
        let last: Value = serde_json::from_str(sent.lines().last().expect("a line")).expect("JSON");
        assert_eq!(
            last["message"]["content"],
            json!([
                {"type": "text", "text": "turn 9"},
                {"type": "text", "text": "\n\n[context pressure] 180k tok"},
            ])
        );
        let result: Value = serde_json::from_str(&fake.read("tool-result")).expect("JSON-RPC");
        assert_eq!(
            result["result"]["content"][1]["text"],
            "[context pressure] 190k tok"
        );
    }

    #[tokio::test]
    async fn a_rewritten_history_starts_a_new_child_from_the_transcript() {
        let _serial = SERIAL.lock().await;
        let fake = FakeClaude::signed_in();
        fake.write("call-events", "");
        fake.write("call", "{}");
        fake.write("events", EVENTS);
        let cli = Cli::find_in(Some(&fake.path()), None).expect("the fake");

        let first = [
            ChatMessage::system("You are Wizard."),
            ChatMessage::user("one"),
        ];
        reply(&cli, &first).await;
        let rewritten = [
            ChatMessage::system("You are Wizard."),
            ChatMessage::user("a summary of what came before"),
            ChatMessage::assistant("noted"),
            ChatMessage::user("two"),
        ];
        reply(&cli, &rewritten).await;

        assert_eq!(fake.read("starts").lines().count(), 2);
        let sent = fake.read("stdin");
        assert!(sent.lines().last().expect("a line").contains("[assistant]"));
    }

    #[tokio::test]
    async fn a_new_child_reads_past_calls_by_the_names_it_can_call() {
        let _serial = SERIAL.lock().await;
        let fake = FakeClaude::signed_in();
        fake.write("call-events", "");
        fake.write("call", "{}");
        fake.write("events", EVENTS);
        let cli = Cli::find_in(Some(&fake.path()), None).expect("the fake");

        let call = ToolCall::new("read_file", json!({"path": "a"}));
        let id = call.id.clone();
        let compacted = [
            ChatMessage::system("You are Wizard."),
            ChatMessage::user("a summary of what came before"),
            ChatMessage::assistant_turn("", Vec::new(), vec![call]),
            ChatMessage::tool_result(id, "read_file", "contents"),
        ];
        reply(&cli, &compacted).await;

        let sent = fake.read("stdin");
        assert!(sent.contains("mcp__wizard__read_file\\\""), "{sent}");
        assert!(
            sent.contains("Tool result for `mcp__wizard__read_file`"),
            "{sent}"
        );
        assert!(!sent.contains("`read_file`"), "{sent}");
        close_idle();
    }

    /// Conversations side by side can share a system prompt and get the same
    /// words back. Only what each one asked tells them apart.
    #[tokio::test]
    async fn another_conversation_with_the_same_reply_gets_its_own_child() {
        let _serial = SERIAL.lock().await;
        let fake = FakeClaude::signed_in();
        fake.write("call-events", "");
        fake.write("call", "{}");
        fake.write("events", EVENTS);
        let cli = Cli::find_in(Some(&fake.path()), None).expect("the fake");

        let ask = |question: &str| {
            vec![
                ChatMessage::system("You are Wizard."),
                ChatMessage::user(question),
            ]
        };
        reply(&cli, &ask("one")).await;
        let mut other = ask("two");
        other.push(ChatMessage::assistant("Plinth."));
        other.push(ChatMessage::user("Again?"));
        reply(&cli, &other).await;

        assert_eq!(fake.read("starts").lines().count(), 2);
        close_idle();
    }

    /// An elision keeps every message where it was and only shortens an old
    /// message, so the length and the tail check out. The child still holds
    /// the full result, and its prompt count reads as if nothing was cut: the
    /// session that called `compact` 19 times at 15% was reading that count and
    /// then summarized 20k tokens of history on its way to a 150k trigger.
    #[tokio::test]
    async fn an_elided_old_result_starts_a_new_child() {
        let _serial = SERIAL.lock().await;
        let fake = FakeClaude::signed_in();
        fake.write("call-events", "");
        fake.write("call", "{}");
        fake.write("events", EVENTS);
        let cli = Cli::find_in(Some(&fake.path()), None).expect("the fake");

        let mut messages = vec![
            ChatMessage::system("You are Wizard."),
            ChatMessage::user("a long file ".repeat(100)),
            ChatMessage::assistant("noted"),
            ChatMessage::user("two"),
        ];
        reply(&cli, &messages).await;
        messages.push(ChatMessage::assistant("Plinth."));
        messages.push(ChatMessage::user("three"));
        reply(&cli, &messages).await;
        assert_eq!(
            fake.read("starts").lines().count(),
            1,
            "an untouched history continues"
        );

        messages[1] = ChatMessage::user("[elided]");
        messages.push(ChatMessage::assistant("Plinth."));
        messages.push(ChatMessage::user("four"));
        reply(&cli, &messages).await;
        assert_eq!(
            fake.read("starts").lines().count(),
            2,
            "an edited one does not"
        );
        close_idle();
    }

    /// The main loop's child waits on a tool result while subagents run and
    /// finish. Each finished subagent parks its child too, and the main
    /// loop's, the oldest, must not be the one evicted.
    #[tokio::test]
    async fn finished_subagents_do_not_evict_a_child_waiting_on_a_result() {
        if std::process::Command::new("curl")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipped: the fake claude needs curl to reach the bridge");
            return;
        }
        let _serial = SERIAL.lock().await;
        let main = FakeClaude::signed_in();
        main.write("call-events", CALL_EVENTS);
        main.write("call", CALL);
        main.write("events", EVENTS);
        let main_cli = Cli::find_in(Some(&main.path()), None).expect("the fake");
        let sub = FakeClaude::signed_in();
        sub.write("call-events", "");
        sub.write("call", "{}");
        sub.write("events", EVENTS);
        let sub_cli = Cli::find_in(Some(&sub.path()), None).expect("the fake");

        let mut messages = vec![
            ChatMessage::system("You are Wizard."),
            ChatMessage::user("Spawn four workers."),
        ];
        let (_, last) = reply(&main_cli, &messages).await;
        let calls = last.message.expect("the tool call").take_tool_calls();
        for worker in 0..=KEPT {
            let task = [
                ChatMessage::system("You are a worker."),
                ChatMessage::user(format!("task {worker}")),
            ];
            reply(&sub_cli, &task).await;
        }
        messages.push(ChatMessage::assistant_turn("Reading.", Vec::new(), calls));
        messages.push(ChatMessage::tool_result("toolu_1", "read_file", "done"));
        let (text, _) = reply(&main_cli, &messages).await;

        assert_eq!(text, "Plinth.");
        assert_eq!(sub.read("starts").lines().count(), KEPT + 1);
        assert_eq!(
            main.read("starts").lines().count(),
            1,
            "the main child was replaced"
        );
        close_idle();
    }

    /// A tool that runs past the idle limit (a subagent, a long build) used
    /// to cost the child waiting on its result, and the next step replayed
    /// the whole conversation into a new one.
    #[tokio::test]
    async fn a_child_waiting_on_a_slow_tool_outlives_the_idle_limit() {
        if std::process::Command::new("curl")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipped: the fake claude needs curl to reach the bridge");
            return;
        }
        let _serial = SERIAL.lock().await;
        let fake = FakeClaude::signed_in();
        fake.write("call-events", CALL_EVENTS);
        fake.write("call", CALL);
        fake.write("events", EVENTS);
        let cli = Cli::find_in(Some(&fake.path()), None).expect("the fake");

        let mut messages = vec![
            ChatMessage::system("You are Wizard."),
            ChatMessage::user("Run the suite."),
        ];
        let (_, last) = reply(&cli, &messages).await;
        let calls = last.message.expect("the tool call").take_tool_calls();
        // The monotonic clock starts at boot, so a young machine has no
        // instant that long ago.
        let Some(long_ago) = Instant::now().checked_sub(IDLE_LIMIT * 2) else {
            eprintln!("skipped: booted less than half an hour ago");
            close_idle();
            return;
        };
        for session in IDLE.lock().expect("session lock").iter_mut() {
            session.used = long_ago;
        }
        let limit = IDLE
            .lock()
            .expect("session lock")
            .last()
            .map(Session::limit);
        assert_eq!(limit, Some(TOOLS_LIMIT));
        messages.push(ChatMessage::assistant_turn("Reading.", Vec::new(), calls));
        messages.push(ChatMessage::tool_result(
            "toolu_1",
            "read_file",
            "all passed",
        ));
        let (text, _) = reply(&cli, &messages).await;

        assert_eq!(text, "Plinth.");
        assert_eq!(
            fake.read("starts").lines().count(),
            1,
            "the waiting child was dropped"
        );
        close_idle();
    }

    /// The limit was only looked at on the next call, so a window left open
    /// kept its child for days.
    #[tokio::test]
    async fn an_idle_child_ends_at_its_limit_with_nothing_asked_of_it() {
        let _serial = SERIAL.lock().await;
        close_idle();
        let fake = FakeClaude::signed_in();
        fake.write("call-events", "");
        fake.write("call", "");
        fake.write("events", EVENTS);
        let cli = Cli::find_in(Some(&fake.path()), None).expect("the fake");
        let mut messages = vec![ChatMessage::user("Are you there?")];
        reply(&cli, &messages).await;
        assert_eq!(IDLE.lock().expect("session lock").len(), 1);

        tokio::time::pause();
        tokio::time::advance(IDLE_LIMIT + Duration::from_secs(1)).await;
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert!(
            IDLE.lock().expect("session lock").is_empty(),
            "the child is still there"
        );
        tokio::time::resume();

        messages.push(ChatMessage::assistant("Plinth."));
        messages.push(ChatMessage::user("Still there?"));
        let (text, _) = reply(&cli, &messages).await;
        assert_eq!(text, "Plinth.");
        assert_eq!(fake.read("starts").lines().count(), 2);
        close_idle();
    }
}

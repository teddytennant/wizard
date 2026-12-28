//! `wizard sample`: model calls for another program, JSON lines in and out,
//! many at once. The wire format is in `docs/sample.md`; the calls themselves
//! are [`crate::agent::sample`].

use std::collections::HashMap;
use std::io::Write;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;

use crate::agent::CancelHandle;
use crate::agent::sample::{Ask, Failure, Kind, Sampler, Update};
use crate::config::{Config, ReasoningEffort};
use crate::llm::{ChatMessage, ToolSpec};

/// Conversations whose model process is kept between their steps.
const CONVERSATIONS: usize = 32;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    /// Read before the rest, so a bad request can still be answered by it.
    #[serde(rename = "id")]
    _id: Value,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    provider: Option<String>,
    messages: Vec<ChatMessage>,
    #[serde(default)]
    tools: Vec<Tool>,
    #[serde(default)]
    effort: Option<ReasoningEffort>,
    #[serde(default)]
    stream: bool,
}

#[derive(Deserialize)]
struct Tool {
    name: String,
    #[serde(default)]
    description: String,
    parameters: Value,
}

/// Requests in flight, by the JSON of their id.
type Live = Arc<Mutex<HashMap<String, CancelHandle>>>;

/// Lines on their way to stdout.
#[derive(Clone)]
struct Out(std::sync::mpsc::Sender<String>);

impl Out {
    fn line(&self, id: &Value, field: &str, value: Value) {
        let mut line = serde_json::Map::new();
        line.insert("id".to_string(), id.clone());
        line.insert(field.to_string(), value);
        // Refused only once stdout is gone, and the run is ending then.
        let _ = self.0.send(Value::Object(line).to_string());
    }

    fn failure(&self, id: &Value, failure: &Failure) {
        self.line(id, "error", json!(failure));
    }
}

/// Write lines from a thread of their own, so a parent that reads slowly holds
/// up no call. The second half resolves when stdout is closed.
fn writer() -> Result<(Out, std::thread::JoinHandle<()>, oneshot::Receiver<()>)> {
    let (send, lines) = std::sync::mpsc::channel::<String>();
    let (closed, broken) = oneshot::channel();
    let thread = std::thread::Builder::new()
        .name("sample-stdout".to_string())
        .spawn(move || {
            let mut stdout = std::io::stdout().lock();
            for line in lines {
                if writeln!(stdout, "{line}")
                    .and_then(|()| stdout.flush())
                    .is_err()
                {
                    let _ = closed.send(());
                    return;
                }
            }
        })
        .context("starting the stdout writer")?;
    Ok((Out(send), thread, broken))
}

/// Resolves when the process that started this one is gone. Its stdin ending
/// does not say so: that also means "no more requests".
async fn orphaned() {
    #[cfg(unix)]
    {
        let parent = std::os::unix::process::parent_id();
        while std::os::unix::process::parent_id() == parent {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
    }
    #[cfg(not(unix))]
    std::future::pending::<()>().await;
}

/// Resolves to the exit code of a termination signal.
async fn terminated() -> i32 {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let wait = |kind: SignalKind| async move {
            match signal(kind) {
                Ok(mut stream) => {
                    stream.recv().await;
                    128 + kind.as_raw_value()
                }
                Err(_) => std::future::pending().await,
            }
        };
        tokio::select! {
            code = wait(SignalKind::terminate()) => code,
            code = wait(SignalKind::interrupt()) => code,
            code = wait(SignalKind::hangup()) => code,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
        130
    }
}

/// Serve requests until stdin ends and the last one is answered. Returning
/// drops every call still running, which kills its model process.
pub async fn run(config: Config) -> Result<i32> {
    crate::llm::providers::unattended();
    crate::llm::providers::side_by_side(CONVERSATIONS);
    let sampler = Arc::new(Sampler::new(config));
    let (out, thread, broken) = writer()?;
    let mut calls = JoinSet::new();
    let code = tokio::select! {
        served = serve(&sampler, &out, &mut calls) => {
            served?;
            drop(out);
            let _ = tokio::task::spawn_blocking(move || thread.join()).await;
            0
        }
        Ok(()) = broken => 0,
        () = orphaned() => 0,
        code = terminated() => code,
    };
    calls.shutdown().await;
    Ok(code)
}

async fn serve(sampler: &Arc<Sampler>, out: &Out, calls: &mut JoinSet<()>) -> Result<()> {
    let live = Live::default();
    let mut stdin = BufReader::new(tokio::io::stdin());
    // Kept across a cancelled read, which may have consumed part of a line.
    let mut line = Vec::new();
    loop {
        tokio::select! {
            read = stdin.read_until(b'\n', &mut line) => {
                let read = read.context("reading stdin")?;
                if !line.trim_ascii().is_empty() {
                    accept(&line, sampler, out, &live, calls);
                }
                line.clear();
                if read == 0 {
                    break;
                }
            }
            Some(done) = calls.join_next(), if !calls.is_empty() => done.context("a request panicked")?,
        }
    }
    while let Some(done) = calls.join_next().await {
        done.context("a request panicked")?;
    }
    Ok(())
}

/// Start, or cancel, what one line asks for.
fn accept(line: &[u8], sampler: &Arc<Sampler>, out: &Out, live: &Live, calls: &mut JoinSet<()>) {
    let bad = |id: &Value, why: String| out.failure(id, &Failure::request(why));
    let value: Value = match serde_json::from_slice(line) {
        Ok(value @ Value::Object(_)) => value,
        Ok(_) => return bad(&Value::Null, "each line must be a JSON object".to_string()),
        Err(err) => return bad(&Value::Null, format!("line is not JSON: {err}")),
    };
    if let Some(id) = value.get("cancel") {
        // A finished or unknown id has nothing to cancel.
        if let Some(handle) = live.lock().expect("live lock").get(&id.to_string()) {
            handle.cancel();
        }
        return;
    }
    let id = value.get("id").cloned().unwrap_or_default();
    if !(id.is_string() || id.is_number()) {
        return bad(&Value::Null, "a request needs an \"id\" string".to_string());
    }
    let request: Request = match serde_json::from_value(value) {
        Ok(request) => request,
        Err(err) => return bad(&id, format!("bad request: {err}")),
    };
    let key = id.to_string();
    let cancel = CancelHandle::default();
    {
        let mut live = live.lock().expect("live lock");
        if live.contains_key(&key) {
            return bad(
                &id,
                format!("id {key} is already in flight; use a new id or cancel it first"),
            );
        }
        live.insert(key.clone(), cancel.clone());
    }
    let (sampler, out, live) = (Arc::clone(sampler), out.clone(), Arc::clone(live));
    calls.spawn(async move {
        let answer = tokio::select! {
            biased;
            () = cancel.cancelled() => Err(Failure {
                kind: Kind::Cancelled,
                message: "cancelled".to_string(),
            }),
            answer = answer(&sampler, request, &out, &id) => answer,
        };
        // Before the last line, so the id is free once the caller reads it.
        live.lock().expect("live lock").remove(&key);
        match answer {
            Ok(done) => out.line(&id, "done", done),
            Err(failure) => out.failure(&id, &failure),
        }
    });
}

async fn answer(
    sampler: &Sampler,
    request: Request,
    out: &Out,
    id: &Value,
) -> Result<Value, Failure> {
    let ask = Ask {
        provider: request.provider,
        model: request.model,
        messages: request.messages,
        tools: request
            .tools
            .into_iter()
            .map(|tool| ToolSpec::function(tool.name, tool.description, tool.parameters))
            .collect(),
        effort: request.effort,
    };
    let (send, mut updates) = mpsc::unbounded_channel();
    let stream = request.stream;
    // Both in this task, so every delta is written before the reply that ends
    // them, and a cancel drops them together.
    let (reply, ()) = tokio::join!(sampler.sample(ask, send), async {
        while let Some(update) = updates.recv().await {
            match update {
                Update::Text(text) if stream => out.line(id, "text", json!(text)),
                Update::Thinking(text) if stream => out.line(id, "thinking", json!(text)),
                Update::Text(_) | Update::Thinking(_) => {}
                Update::Retry { in_secs, error } => {
                    out.line(id, "retry", json!({"in_secs": in_secs, "error": error}));
                }
            }
        }
    });
    Ok(json!(reply?))
}

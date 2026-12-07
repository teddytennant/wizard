//! How a `cursor-agent` child's tool calls reach the agent loop, over the
//! [`tool_bridge`](crate::llm::providers::tool_bridge).
//!
//! Cursor puts no tool use id on a call, so each one gets an id here and the
//! caller hands results back by it.
//!
//! Cursor gives up on a call after about a minute and the model then tries it
//! again, which would run a slow tool twice. So a call is held for
//! [`HOLD_LIMIT`] at most and then answered with a note that the tool is still
//! running; the bridge is [`expired`](Bridge::expired) from then on, because
//! the result the loop brings back has nowhere to go.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Result;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use crate::llm::ToolSpec;
use crate::llm::providers::tool_bridge::{self, SERVER};

const HOLD_LIMIT: Duration = Duration::from_secs(50);

const STILL_RUNNING: &str = "This tool is still running. Do not call it again; its result will \
     be sent to you in the next message. End your turn now.";

/// A `tools/call` waiting for its result.
pub struct Call {
    pub id: String,
    pub name: String,
    pub arguments: Value,
    reply: oneshot::Sender<Value>,
}

impl Call {
    /// Hand the call's result to Cursor.
    pub fn answer(self, content: Vec<Value>) {
        let _ = self.reply.send(json!({"content": content}));
    }
}

pub struct Bridge {
    server: tool_bridge::Bridge,
    expired: Arc<AtomicBool>,
    pub calls: mpsc::UnboundedReceiver<Call>,
}

impl Bridge {
    pub async fn start(tools: &[ToolSpec]) -> Result<Self> {
        Self::start_holding(tools, HOLD_LIMIT).await
    }

    async fn start_holding(tools: &[ToolSpec], hold: Duration) -> Result<Self> {
        let (sender, calls) = mpsc::unbounded_channel();
        let expired = Arc::new(AtomicBool::new(false));
        let flag = expired.clone();
        let server = tool_bridge::Bridge::start(tools, move |params: Value| {
            let (sender, flag) = (sender.clone(), flag.clone());
            async move {
                let Some(name) = params["name"].as_str() else {
                    return Err(json!({"code": -32602, "message": "the call names no tool"}));
                };
                let (reply, waiter) = oneshot::channel();
                let call = Call {
                    id: format!("call_{}", uuid::Uuid::new_v4().simple()),
                    name: name.to_string(),
                    arguments: params["arguments"].clone(),
                    reply,
                };
                sender.send(call).map_err(|_| tool_bridge::dropped())?;
                match tokio::time::timeout(hold, waiter).await {
                    Ok(result) => result.map_err(|_| tool_bridge::dropped()),
                    Err(_) => {
                        flag.store(true, Ordering::Relaxed);
                        Ok(json!({"content": [{"type": "text", "text": STILL_RUNNING}]}))
                    }
                }
            }
        })
        .await?;
        Ok(Self {
            server,
            expired,
            calls,
        })
    }

    /// Whether a call outlasted [`HOLD_LIMIT`] and was answered without its
    /// result.
    pub fn expired(&self) -> bool {
        self.expired.load(Ordering::Relaxed)
    }

    /// What goes in the workspace's `.cursor/mcp.json`.
    pub fn config(&self) -> Value {
        json!({"mcpServers": {SERVER: self.server.entry()}})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::providers::tool_bridge::post;

    fn call(id: u64, name: &str) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {
            "name": name, "arguments": {"path": "a"},
        }})
    }

    #[tokio::test]
    async fn a_call_is_held_until_the_loop_answers_it() {
        let tool = ToolSpec::function("read_file", "Read a file.", json!({"type": "object"}));
        let mut bridge = Bridge::start(&[tool]).await.expect("starts");

        let (reply, ()) = tokio::join!(post(&bridge.server, None, call(3, "read_file")), async {
            let waiting = bridge.calls.recv().await.expect("the call arrives");
            assert_eq!(waiting.name, "read_file");
            assert_eq!(waiting.arguments, json!({"path": "a"}));
            assert!(waiting.id.starts_with("call_"), "{}", waiting.id);
            tokio::time::sleep(Duration::from_millis(50)).await;
            waiting.answer(vec![json!({"type": "text", "text": "run meanwhile"})]);
        });
        assert_eq!(reply.1["id"], 3);
        assert_eq!(reply.1["result"]["content"][0]["text"], "run meanwhile");
    }

    #[tokio::test]
    async fn a_call_held_too_long_is_told_to_wait_and_marks_the_bridge_expired() {
        let tool = ToolSpec::function("run", "Run it.", json!({"type": "object"}));
        let bridge = Bridge::start_holding(&[tool], Duration::from_millis(50))
            .await
            .expect("starts");
        assert!(!bridge.expired());

        let (_, reply) = post(&bridge.server, None, call(4, "run")).await;

        assert_eq!(reply["result"]["content"][0]["text"], STILL_RUNNING);
        assert!(bridge.expired());
    }

    #[tokio::test]
    async fn the_workspace_config_names_the_server_without_a_transport_type() {
        let bridge = Bridge::start(&[]).await.expect("starts");
        let entry = &bridge.config()["mcpServers"][SERVER];
        assert!(
            entry["url"]
                .as_str()
                .expect("url")
                .starts_with("http://127.0.0.1:")
        );
        assert!(entry.get("type").is_none(), "{entry}");
    }
}

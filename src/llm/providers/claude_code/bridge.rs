//! How a `claude` child's tool calls reach the agent loop, over the
//! [`tool_bridge`](crate::llm::providers::tool_bridge).
//!
//! Claude Code names each call by the tool use id it already streamed, so the
//! loop can run the tool before Claude Code asks for the result. Whichever
//! comes first waits for the other.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::llm::ToolSpec;
use crate::llm::providers::tool_bridge;
pub use crate::llm::providers::tool_bridge::SERVER;

/// Claude Code's tools reach the model as `mcp__wizard__<name>`.
pub const TOOL_PREFIX: &str = "mcp__wizard__";

#[derive(Default)]
struct Calls {
    /// Results the agent loop has produced that Claude Code has not asked for
    /// yet. It dispatches a turn's calls one at a time.
    ready: HashMap<String, Value>,
    waiting: HashMap<String, oneshot::Sender<Value>>,
}

pub struct Bridge {
    server: tool_bridge::Bridge,
    calls: Arc<Mutex<Calls>>,
}

impl Bridge {
    pub async fn start(tools: &[ToolSpec]) -> Result<Self> {
        let calls = Arc::new(Mutex::new(Calls::default()));
        let shared = calls.clone();
        let server = tool_bridge::Bridge::start(tools, move |params: Value| {
            let calls = shared.clone();
            async move {
                let Some(id) = params["_meta"]["claudecode/toolUseId"].as_str() else {
                    return Err(
                        json!({"code": -32602, "message": "the call names no tool use id"}),
                    );
                };
                let waiter = {
                    let mut calls = calls.lock().expect("bridge lock");
                    if let Some(result) = calls.ready.remove(id) {
                        return Ok(result);
                    }
                    let (sender, waiter) = oneshot::channel();
                    calls.waiting.insert(id.to_string(), sender);
                    waiter
                };
                waiter.await.map_err(|_| tool_bridge::dropped())
            }
        })
        .await?;
        Ok(Self { server, calls })
    }

    /// What `--mcp-config` is given.
    pub fn config(&self) -> Value {
        let mut entry = self.server.entry();
        entry["type"] = json!("http");
        json!({"mcpServers": {SERVER: entry}})
    }

    /// Hand the result of tool call `id` to Claude Code, now or when it asks.
    pub fn answer(&self, id: &str, content: Vec<Value>) {
        let result = json!({"content": content});
        let mut calls = self.calls.lock().expect("bridge lock");
        match calls.waiting.remove(id) {
            Some(waiter) => {
                let _ = waiter.send(result);
            }
            None => {
                calls.ready.insert(id.to_string(), result);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::providers::tool_bridge::post;

    fn call(id: u64, tool_use: &str) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {
            "name": "read_file",
            "arguments": {"path": "a"},
            "_meta": {"claudecode/toolUseId": tool_use},
        }})
    }

    #[tokio::test]
    async fn a_call_waits_for_the_result_whichever_comes_first() {
        let tool = ToolSpec::function("read_file", "Read a file.", json!({"type": "object"}));
        let bridge = Bridge::start(&[tool]).await.expect("starts");
        let text = |text: &str| vec![json!({"type": "text", "text": text})];

        bridge.answer("early", text("already run"));
        let (_, reply) = post(&bridge.server, None, call(2, "early")).await;
        assert_eq!(reply["result"]["content"][0]["text"], "already run");

        let (reply, ()) = tokio::join!(post(&bridge.server, None, call(3, "late")), async {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            bridge.answer("late", text("run meanwhile"));
        });
        assert_eq!(reply.1["id"], 3);
        assert_eq!(reply.1["result"]["content"][0]["text"], "run meanwhile");
    }

    #[tokio::test]
    async fn the_mcp_config_says_http() {
        let bridge = Bridge::start(&[]).await.expect("starts");
        let entry = &bridge.config()["mcpServers"][SERVER];
        assert_eq!(entry["type"], "http");
        assert!(
            entry["headers"]["Authorization"]
                .as_str()
                .expect("auth")
                .starts_with("Bearer ")
        );
    }
}

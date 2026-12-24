//! The loopback MCP server a `claude` or `cursor-agent` child calls Wizard's
//! tools through.
//!
//! Both CLIs only let a model call tools they know how to run, and with their
//! own denied, the only ones left are what an MCP server offers. So Wizard
//! offers its own: `tools/list` answers with the request's tool specs, and a
//! `tools/call` goes to the provider, which holds it open until the agent loop
//! has run the tool itself and come back with the result. Nothing is executed
//! here.
//!
//! Plain HTTP on `127.0.0.1`, one JSON-RPC message per POST, behind a bearer
//! token only the child is given.

use std::future::Future;
use std::sync::Arc;

use anyhow::{Context, Result};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

use crate::agent::{CONTEXT_PRESSURE_HEADING, TOOL_IMAGES_PREFIX, budget::TIME_BUDGET_HEADING};
use crate::llm::{ChatMessage, Role, ToolSpec};
use crate::platform::minihttp::{read_request, respond};

/// The name the child knows the server by.
pub const SERVER: &str = "wizard";

/// A JSON-RPC result, or the error object to send instead.
pub type Reply = Result<Value, Value>;

/// Whether this is something the model should listen to, and not the loop's
/// note on the step or the images a tool returned.
pub fn said_by_user(message: &ChatMessage) -> bool {
    let text = message.text();
    message.role == Role::User
        && ![
            CONTEXT_PRESSURE_HEADING,
            TIME_BUDGET_HEADING,
            TOOL_IMAGES_PREFIX,
        ]
        .iter()
        .any(|heading| text.starts_with(heading))
}

pub struct Bridge {
    port: u16,
    token: String,
    server: JoinHandle<()>,
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.server.abort();
    }
}

struct Shared<F> {
    authorization: String,
    tools: Value,
    call: F,
}

impl Bridge {
    /// Serve `tools`, handing the params of every `tools/call` to `call`.
    pub async fn start<F, Fut>(tools: &[ToolSpec], call: F) -> Result<Self>
    where
        F: Fn(Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Reply> + Send + 'static,
    {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .context("opening the tool bridge")?;
        let port = listener.local_addr()?.port();
        let token = uuid::Uuid::new_v4().simple().to_string();
        let shared = Arc::new(Shared {
            authorization: format!("Bearer {token}"),
            tools: json!({"tools": tools.iter().map(describe).collect::<Vec<_>>()}),
            call,
        });
        let server = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let shared = shared.clone();
                tokio::spawn(async move {
                    let _ = serve(stream, &shared).await;
                });
            }
        });
        Ok(Self {
            port,
            token,
            server,
        })
    }

    /// This server's entry in an `mcpServers` map.
    pub fn entry(&self) -> Value {
        json!({
            "url": format!("http://127.0.0.1:{}/mcp", self.port),
            "headers": {"Authorization": format!("Bearer {}", self.token)},
        })
    }
}

fn describe(tool: &ToolSpec) -> Value {
    json!({
        "name": tool.function.name,
        "description": tool.function.description,
        "inputSchema": tool.function.parameters,
    })
}

async fn serve<F, Fut>(mut stream: TcpStream, shared: &Shared<F>) -> std::io::Result<()>
where
    F: Fn(Value) -> Fut,
    Fut: Future<Output = Reply>,
{
    let request = match read_request(&mut stream).await {
        Ok(Some(request)) => request,
        Ok(None) => return Ok(()),
        Err(_) => return respond(&mut stream, 400, "application/json", b"").await,
    };
    let (status, reply) = if request.header("authorization") != Some(&shared.authorization) {
        (403, String::new())
    } else if request.method != "POST" {
        // No server-to-client stream is offered.
        (405, String::new())
    } else {
        match serde_json::from_slice::<Value>(&request.body) {
            Ok(message) if message.get("id").is_some() => {
                let mut reply = json!({"jsonrpc": "2.0", "id": message["id"]});
                match handle(&message, shared).await {
                    Ok(result) => reply["result"] = result,
                    Err(error) => reply["error"] = error,
                }
                (200, reply.to_string())
            }
            Ok(_) => (202, String::new()),
            Err(_) => (400, String::new()),
        }
    };
    respond(&mut stream, status, "application/json", reply.as_bytes()).await
}

async fn handle<F, Fut>(message: &Value, shared: &Shared<F>) -> Reply
where
    F: Fn(Value) -> Fut,
    Fut: Future<Output = Reply>,
{
    let params = &message["params"];
    match message["method"].as_str() {
        Some("initialize") => Ok(json!({
            "protocolVersion": params["protocolVersion"],
            "capabilities": {"tools": {}},
            "serverInfo": {"name": SERVER, "version": env!("CARGO_PKG_VERSION")},
        })),
        Some("tools/list") => Ok(shared.tools.clone()),
        Some("tools/call") => (shared.call)(params.clone()).await,
        Some("ping") => Ok(json!({})),
        _ => Err(json!({"code": -32601, "message": "method not found"})),
    }
}

/// The error a `tools/call` gets when the loop went away without answering.
pub fn dropped() -> Value {
    json!({"code": -32603, "message": "Wizard dropped the call"})
}

/// POST one JSON-RPC message to `bridge` with `token`, or with the bridge's own
/// when it is `None`.
#[cfg(test)]
pub async fn post(bridge: &Bridge, token: Option<&str>, body: Value) -> (u16, Value) {
    let token = token.unwrap_or(&bridge.token);
    let response = reqwest::Client::new()
        .post(bridge.entry()["url"].as_str().expect("url"))
        .header("Authorization", format!("Bearer {token}"))
        .body(body.to_string())
        .send()
        .await
        .expect("the bridge answers");
    let status = response.status().as_u16();
    (status, response.json().await.unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn bridge() -> Bridge {
        let tool = ToolSpec::function("read_file", "Read a file.", json!({"type": "object"}));
        Bridge::start(&[tool], |params: Value| async move {
            Ok(json!({"content": [{"type": "text", "text": params["name"]}]}))
        })
        .await
        .expect("starts")
    }

    #[tokio::test]
    async fn it_lists_the_requests_tools_to_whoever_holds_the_token() {
        let bridge = bridge().await;
        let list = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"});

        let (status, reply) = post(&bridge, None, list.clone()).await;
        assert_eq!(status, 200);
        assert_eq!(
            reply["result"]["tools"],
            json!([{
                "name": "read_file",
                "description": "Read a file.",
                "inputSchema": {"type": "object"},
            }])
        );

        let (status, _) = post(&bridge, Some("not-the-token"), list).await;
        assert_eq!(status, 403);
    }

    #[tokio::test]
    async fn a_call_goes_to_the_provider_with_its_params() {
        let bridge = bridge().await;
        let call = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {"name": "read_file", "arguments": {}}});
        let (_, reply) = post(&bridge, None, call).await;
        assert_eq!(reply["id"], 2);
        assert_eq!(reply["result"]["content"][0]["text"], "read_file");
    }

    #[tokio::test]
    async fn a_notification_is_accepted_and_an_unknown_method_is_an_error() {
        let bridge = bridge().await;
        let note = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        assert_eq!(post(&bridge, None, note).await.0, 202);

        let probe = json!({"jsonrpc": "2.0", "id": "p", "method": "server/discover"});
        let (_, reply) = post(&bridge, None, probe).await;
        assert_eq!(reply["error"]["code"], -32601);
    }
}

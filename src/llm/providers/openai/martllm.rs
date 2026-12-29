//! MartLLM (`https://martllm.com`): chat models from many makers behind one
//! OpenAI-compatible Chat Completions endpoint and one API key.
//!
//! The wire protocol is handled by [`crate::llm::wire::OpenAiProvider`]; this
//! module supplies `kind = "martllm"`, the `X-Title` header, and the two
//! requests that differ from the rest of the family. The model list is open to
//! everyone and lists chat models only, so both the picker and the tool probe
//! use it without the key. To check the key, [`LlmProvider::health`] asks
//! `/balance`. The defaults are in `llm::registry::defaults`.

use std::cmp::Reverse;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tokio::sync::OnceCell;

use crate::llm::provider::LlmProvider;
use crate::llm::registry::defaults::MARTLLM_KEY_ENV as DEFAULT_KEY_ENV;
use crate::llm::registry::{Credentials, ProviderDescriptor, ProviderKind};
use crate::llm::wire::{OpenAiProvider, StaticToken};
use crate::llm::{ChatRequest, ChatStream};

/// `X-Title` header value (identifies Wizard to MartLLM).
const ATTRIBUTION_TITLE: &str = "Wizard";

/// The public list: chat models only, each with `supports_tools`.
const MODELS_PATH: &str = "/models";

/// Answers 401 to a key that is wrong or missing.
const KEY_PATH: &str = "/balance";

#[derive(Debug, Deserialize)]
struct Catalog {
    data: Vec<Model>,
}

#[derive(Debug, Deserialize)]
struct Model {
    id: String,
    created: Option<i64>,
    // Missing or malformed fields must not hide other models.
    #[serde(default)]
    supports_tools: serde_json::Value,
    /// `false` while no seller serves the model; such rows are left out.
    #[serde(default)]
    available: serde_json::Value,
}

/// A client for one MartLLM key.
#[derive(Debug)]
pub struct MartLlm {
    chat: OpenAiProvider,
    /// The same endpoint with no key, for the open model list.
    open: OpenAiProvider,
    catalog: OnceCell<Catalog>,
}

/// Build a fully-configured MartLLM client: vendor `martllm` (so the label is
/// `martllm:<model>`) with the `X-Title` header attached.
pub fn provider(base_url: &str, model: &str, api_key: String) -> MartLlm {
    let client = |key: String| {
        OpenAiProvider::with_token_source(
            base_url,
            model,
            Arc::new(StaticToken::new(key)),
            "martllm",
        )
        .with_headers(&[("X-Title", ATTRIBUTION_TITLE)])
    };
    MartLlm {
        chat: client(api_key),
        open: client(String::new()),
        catalog: OnceCell::new(),
    }
}

impl MartLlm {
    /// Startup probes tools first; a model switch lists first. Share one
    /// successful response either way, but let a failed request be retried.
    async fn catalog(&self) -> anyhow::Result<&Catalog> {
        self.catalog
            .get_or_try_init(|| async {
                let mut catalog: Catalog = self.open.models_at(MODELS_PATH).await?;
                catalog
                    .data
                    .retain(|m| m.available.as_bool() != Some(false));
                catalog.data.sort_by_key(|m| Reverse(m.created));
                Ok(catalog)
            })
            .await
    }
}

#[async_trait::async_trait]
impl LlmProvider for MartLlm {
    async fn health(&self) -> anyhow::Result<()> {
        self.chat.probe(KEY_PATH).await
    }

    async fn supports_native_tools(&self, model: &str) -> anyhow::Result<bool> {
        // Don't hold up startup for the full chat timeout on a failed probe.
        let catalog = tokio::time::timeout(Duration::from_secs(5), self.catalog()).await??;
        Ok(catalog
            .data
            .iter()
            .find(|m| m.id == model)
            .is_some_and(|m| m.supports_tools.as_bool() == Some(true)))
    }

    async fn list_models(&self) -> anyhow::Result<Vec<String>> {
        let catalog = self.catalog().await?;
        Ok(catalog.data.iter().map(|m| m.id.clone()).collect())
    }

    async fn chat_stream(&self, request: ChatRequest) -> anyhow::Result<ChatStream> {
        self.chat.chat_stream(request).await
    }

    async fn context_window(&self, model: &str) -> Option<u32> {
        self.chat.context_window(model).await
    }

    fn label(&self) -> String {
        self.chat.label()
    }
}

/// How `kind = "martllm"` is registered.
///
/// No missing-key warning: MartLLM answers a keyless request with a usable
/// error of its own.
pub fn descriptor() -> ProviderDescriptor {
    ProviderDescriptor::new(
        ProviderKind::MARTLLM,
        "MartLLM",
        Credentials::ApiKey {
            default_env: Some(DEFAULT_KEY_ENV.to_string()),
        },
        |config| {
            Ok(Arc::new(provider(
                &config.base_url,
                &config.model,
                config.api_key(),
            )))
        },
    )
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    use super::*;

    /// Answer one request with `status` and `body`; returns the address and a
    /// task that ends with the request's head.
    async fn serve_once(
        status: &'static str,
        body: &'static str,
    ) -> (String, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
        let base_url = format!("http://{}/v1", listener.local_addr().expect("addr"));
        let request = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(socket.read_u8().await.expect("request head"));
            }
            let answer = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\n\
                 content-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(answer.as_bytes()).await.expect("answer");
            String::from_utf8(head).expect("ascii head").to_lowercase()
        });
        (base_url, request)
    }

    #[test]
    fn label_uses_the_martllm_vendor_prefix() {
        let provider = provider(
            crate::llm::registry::defaults::MARTLLM_BASE_URL,
            crate::llm::registry::defaults::MARTLLM_MODEL,
            "mart_test".to_string(),
        );
        assert_eq!(
            provider.label(),
            format!("martllm:{}", crate::llm::registry::defaults::MARTLLM_MODEL)
        );
    }

    fn assert_public_request(head: &str) {
        assert!(head.starts_with("get /v1/models "), "{head}");
        assert!(!head.contains("authorization"), "{head}");
        assert!(head.contains("x-title: wizard\r\n"), "{head}");
    }

    #[tokio::test]
    async fn the_open_model_list_is_asked_for_without_the_key() {
        let (base_url, request) = serve_once(
            "200 OK",
            r#"{"data":[
                {"id":"vendor/older","created":1,"supports_tools":false},
                {"id":"vendor/undated","supports_tools":true},
                {"id":"vendor/newer","created":2,"supports_tools":true,"available":true},
                {"id":"vendor/gone","created":3,"supports_tools":true,"available":false},
                {"id":"vendor/odd","supports_tools":"yes","available":null}
            ]}"#,
        )
        .await;
        let provider = provider(&base_url, "vendor/older", "mart_test".to_string());
        assert_eq!(
            provider.list_models().await.expect("models"),
            [
                "vendor/newer",
                "vendor/older",
                "vendor/undated",
                "vendor/odd"
            ]
        );
        assert_public_request(&request.await.expect("one request"));

        // The picker has already fetched the tools for every model.
        assert!(
            provider
                .supports_native_tools("vendor/newer")
                .await
                .unwrap()
        );
        assert!(
            provider
                .supports_native_tools("vendor/undated")
                .await
                .unwrap()
        );
        for id in [
            "vendor/older",
            "vendor/gone",
            "vendor/odd",
            "vendor/unknown",
        ] {
            assert!(!provider.supports_native_tools(id).await.unwrap(), "{id}");
        }
    }

    #[tokio::test]
    async fn a_failed_tool_probe_does_not_cache_an_empty_list() {
        let (base_url, request) = serve_once("503 Service Unavailable", "unavailable").await;
        let provider = provider(&base_url, "m", "mart_test".to_string());
        let err = provider.supports_native_tools("m").await.expect_err("503");
        assert_eq!(crate::config::providers::status_of(&err), Some(503));
        assert!(provider.catalog.get().is_none());
        assert_public_request(&request.await.expect("one request"));
    }

    #[tokio::test]
    async fn a_wrong_key_fails_the_health_check() {
        let (base_url, request) = serve_once(
            "401 Unauthorized",
            r#"{"error":{"message":"Invalid, revoked, or expired API key.","type":"authentication_error","code":"invalid_api_key"}}"#,
        )
        .await;
        let provider = provider(&base_url, "m", "mart_test".to_string());
        let err = provider.health().await.expect_err("401 is not healthy");
        assert_eq!(crate::config::providers::status_of(&err), Some(401));
        assert!(
            err.to_string()
                .contains("Invalid, revoked, or expired API key"),
            "{err:#}"
        );

        let head = request.await.expect("one request");
        assert!(head.starts_with("get /v1/balance "), "{head}");
        assert!(
            head.contains("authorization: bearer mart_test\r\n"),
            "{head}"
        );
    }

    #[tokio::test]
    async fn a_good_key_passes_the_health_check() {
        let (base_url, request) = serve_once(
            "200 OK",
            r#"{"balance_usd":5.0,"held_usd":0.0,"available_usd":5.0}"#,
        )
        .await;
        let provider = provider(&base_url, "m", "mart_test".to_string());
        provider.health().await.expect("healthy");
        request.await.expect("one request");
    }
}

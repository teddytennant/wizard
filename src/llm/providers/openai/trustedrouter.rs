//! TrustedRouter (`https://trustedrouter.com`): hosted models behind one
//! OpenAI-compatible Chat Completions endpoint and one API key, served through
//! attested gateways.
//!
//! The wire protocol is handled by [`crate::llm::wire::OpenAiProvider`]; this
//! module supplies `kind = "trustedrouter"`, the `X-Title` header, and the two
//! requests that differ from the rest of the family. The model list is open to
//! everyone, so both the picker and the tool probe use it without the key.
//! To check the key, [`LlmProvider::health`] asks `/key`. The defaults are in
//! `llm::registry::defaults`.

use std::cmp::Reverse;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tokio::sync::OnceCell;

use crate::llm::provider::LlmProvider;
use crate::llm::registry::defaults::TRUSTEDROUTER_KEY_ENV as DEFAULT_KEY_ENV;
use crate::llm::registry::{Credentials, ProviderDescriptor, ProviderKind};
use crate::llm::wire::{OpenAiProvider, StaticToken};
use crate::llm::{ChatRequest, ChatStream};

/// `X-Title` header value (identifies Wizard to TrustedRouter).
const ATTRIBUTION_TITLE: &str = "Wizard";

/// The list also names image, speech and video models, which cannot run a
/// turn. `compact` leaves out the per-host details.
const MODELS_PATH: &str = "/models?output_modalities=text&view=compact";

/// Answers 401 to a key that is wrong or missing.
const KEY_PATH: &str = "/key";

/// Prefix of the models that are TrustedRouter's own routes.
const OWN_ROUTES: &str = "trustedrouter/";

#[derive(Debug, Deserialize)]
struct Catalog {
    data: Vec<Model>,
}

#[derive(Debug, Deserialize)]
struct Model {
    id: String,
    created: Option<i64>,
    // Missing or malformed capabilities must not hide other models.
    #[serde(default)]
    supported_parameters: serde_json::Value,
}

/// A client for one TrustedRouter key.
#[derive(Debug)]
pub struct TrustedRouter {
    chat: OpenAiProvider,
    /// The same endpoint with no key, for the open model list.
    open: OpenAiProvider,
    catalog: OnceCell<Catalog>,
}

/// Build a fully-configured TrustedRouter client: vendor `trustedrouter` (so
/// the label is `trustedrouter:<model>`) with the `X-Title` header attached.
pub fn provider(base_url: &str, model: &str, api_key: String) -> TrustedRouter {
    let client = |key: String| {
        OpenAiProvider::with_token_source(
            base_url,
            model,
            Arc::new(StaticToken::new(key)),
            "trustedrouter",
        )
        .with_headers(&[("X-Title", ATTRIBUTION_TITLE)])
    };
    TrustedRouter {
        chat: client(api_key),
        open: client(String::new()),
        catalog: OnceCell::new(),
    }
}

impl TrustedRouter {
    /// Startup probes tools first; a model switch lists first. Share one
    /// successful response either way, but let a failed request be retried.
    async fn catalog(&self) -> anyhow::Result<&Catalog> {
        self.catalog
            .get_or_try_init(|| async {
                let mut catalog: Catalog = self.open.models_at(MODELS_PATH).await?;
                // Newest first, but keep the router's own routes from filling
                // the picker's limited number of rows.
                catalog
                    .data
                    .sort_by_key(|m| (m.id.starts_with(OWN_ROUTES), Reverse(m.created)));
                Ok(catalog)
            })
            .await
    }
}

#[async_trait::async_trait]
impl LlmProvider for TrustedRouter {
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
            .and_then(|m| m.supported_parameters.as_array())
            .is_some_and(|params| params.iter().any(|p| p == "tools")))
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

/// How `kind = "trustedrouter"` is registered.
///
/// No missing-key warning: TrustedRouter answers a keyless request with a
/// usable error of its own.
pub fn descriptor() -> ProviderDescriptor {
    ProviderDescriptor::new(
        ProviderKind::TRUSTEDROUTER,
        "TrustedRouter",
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
    fn label_uses_the_trustedrouter_vendor_prefix() {
        let provider = provider(
            crate::llm::registry::defaults::TRUSTEDROUTER_BASE_URL,
            "anthropic/claude-sonnet-5.6",
            "sk-tr-test".to_string(),
        );
        assert_eq!(
            provider.label(),
            "trustedrouter:anthropic/claude-sonnet-5.6"
        );
    }

    fn assert_public_request(head: &str) {
        assert!(
            head.starts_with("get /v1/models?output_modalities=text&view=compact "),
            "{head}"
        );
        assert!(!head.contains("authorization"), "{head}");
        assert!(head.contains("x-title: wizard\r\n"), "{head}");
    }

    #[tokio::test]
    async fn the_open_model_list_is_asked_for_without_the_key() {
        let (base_url, request) = serve_once(
            "200 OK",
            r#"{"data":[
                {"id":"trustedrouter/auto","created":3,"supported_parameters":["tools"]},
                {"id":"vendor/older","created":1,"supported_parameters":["max_tokens"]},
                {"id":"vendor/undated"},
                {"id":"vendor/newer","created":2},
                {"id":"vendor/also-undated","supported_parameters":null}
            ]}"#,
        )
        .await;
        let provider = provider(&base_url, "vendor/older", "sk-tr-test".to_string());
        assert_eq!(
            provider.list_models().await.expect("models"),
            [
                "vendor/newer",
                "vendor/older",
                "vendor/undated",
                "vendor/also-undated",
                "trustedrouter/auto"
            ]
        );
        assert_public_request(&request.await.expect("one request"));

        // The picker has already fetched the tools for every model.
        assert!(
            provider
                .supports_native_tools("trustedrouter/auto")
                .await
                .unwrap()
        );
        for id in [
            "vendor/older",
            "vendor/undated",
            "vendor/also-undated",
            "vendor/unknown",
        ] {
            assert!(!provider.supports_native_tools(id).await.unwrap(), "{id}");
        }
    }

    #[tokio::test]
    async fn tools_are_probed_per_model_even_before_listing() {
        let (base_url, request) = serve_once(
            "200 OK",
            r#"{"data":[
                {"id":"vendor/a","supported_parameters":["max_tokens"]},
                {"id":"vendor/b","supported_parameters":["max_tokens","tools"]},
                {"id":"vendor/c","supported_parameters":"tools"}
            ]}"#,
        )
        .await;
        let provider = provider(&base_url, "vendor/b", "sk-tr-test".to_string());
        assert!(!provider.supports_native_tools("vendor/a").await.unwrap());
        assert_public_request(&request.await.expect("one request"));
        assert!(provider.supports_native_tools("vendor/b").await.unwrap());
        assert!(!provider.supports_native_tools("vendor/c").await.unwrap());
        assert_eq!(
            provider.list_models().await.unwrap(),
            ["vendor/a", "vendor/b", "vendor/c"]
        );
    }

    #[tokio::test]
    async fn a_failed_tool_probe_does_not_cache_an_empty_list() {
        let (base_url, request) = serve_once("503 Service Unavailable", "unavailable").await;
        let provider = provider(&base_url, "m", "sk-tr-test".to_string());
        let err = provider.supports_native_tools("m").await.expect_err("503");
        assert_eq!(crate::config::providers::status_of(&err), Some(503));
        assert!(provider.catalog.get().is_none());
        assert_public_request(&request.await.expect("one request"));
    }

    #[tokio::test]
    async fn a_wrong_key_fails_the_health_check() {
        let (base_url, request) = serve_once(
            "401 Unauthorized",
            r#"{"error":{"code":"unauthorized","message":"Invalid API key"}}"#,
        )
        .await;
        let provider = provider(&base_url, "m", "sk-tr-test".to_string());
        let err = provider.health().await.expect_err("401 is not healthy");
        assert_eq!(crate::config::providers::status_of(&err), Some(401));
        assert!(err.to_string().contains("Invalid API key"), "{err:#}");

        let head = request.await.expect("one request");
        assert!(head.starts_with("get /v1/key "), "{head}");
        assert!(
            head.contains("authorization: bearer sk-tr-test\r\n"),
            "{head}"
        );
    }

    #[tokio::test]
    async fn a_good_key_passes_the_health_check() {
        let (base_url, request) = serve_once("200 OK", r#"{"data":{}}"#).await;
        let provider = provider(&base_url, "m", "sk-tr-test".to_string());
        provider.health().await.expect("healthy");
        request.await.expect("one request");
    }
}

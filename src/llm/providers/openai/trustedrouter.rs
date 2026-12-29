//! TrustedRouter (`https://trustedrouter.com`): hosted models behind one
//! OpenAI-compatible Chat Completions endpoint and one API key, served through
//! attested gateways.
//!
//! The wire protocol is handled by [`crate::llm::wire::OpenAiProvider`]; this
//! module supplies `kind = "trustedrouter"`, the `X-Title` header, and the two
//! requests that differ from the rest of the family. The model list is open to
//! everyone, so it is asked for without the key, and it cannot say whether a
//! key is good, so [`LlmProvider::health`] asks `/key`. The defaults are in
//! `llm::registry::defaults`.

use std::sync::Arc;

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

/// A client for one TrustedRouter key.
#[derive(Debug)]
pub struct TrustedRouter {
    chat: OpenAiProvider,
    /// The same endpoint with no key, for the open model list.
    open: OpenAiProvider,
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
    }
}

#[async_trait::async_trait]
impl LlmProvider for TrustedRouter {
    async fn health(&self) -> anyhow::Result<()> {
        self.chat.probe(KEY_PATH).await
    }

    async fn supports_native_tools(&self, model: &str) -> anyhow::Result<bool> {
        self.chat.supports_native_tools(model).await
    }

    /// The list opens with TrustedRouter's own routes, more of them than
    /// `ProviderConfig::model_list_cap` lets a picker show, so they go last.
    async fn list_models(&self) -> anyhow::Result<Vec<String>> {
        let mut models = self.open.list_models_at(MODELS_PATH).await?;
        models.sort_by_key(|id| id.starts_with(OWN_ROUTES));
        Ok(models)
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

    #[tokio::test]
    async fn the_open_model_list_is_asked_for_without_the_key() {
        // The second entry has none of the optional fields.
        let (base_url, request) = serve_once(
            "200 OK",
            r#"{"data":[{"id":"trustedrouter/auto","created":0},
                {"id":"anthropic/claude-sonnet-5.6"},{"id":"openai/gpt-6.3-astra","created":0}]}"#,
        )
        .await;
        let provider = provider(&base_url, "m", "sk-tr-test".to_string());
        let mut models = provider.list_models().await.expect("models");
        // Its own routes come after everybody else's models.
        assert_eq!(models.pop().as_deref(), Some("trustedrouter/auto"));
        models.sort();
        assert_eq!(
            models,
            ["anthropic/claude-sonnet-5.6", "openai/gpt-6.3-astra"]
        );

        let head = request.await.expect("one request");
        assert!(
            head.starts_with("get /v1/models?output_modalities=text&view=compact "),
            "{head}"
        );
        assert!(!head.contains("authorization"), "{head}");
        assert!(head.contains("x-title: wizard\r\n"), "{head}");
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

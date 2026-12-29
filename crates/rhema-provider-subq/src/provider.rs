//! The [`SubQProvider`]: SubQ Savant's chat-completions transport and
//! model catalog.

use std::time::Duration;

use async_trait::async_trait;
use rhema_core::event::EventSink;
use rhema_core::output::ModelOutput;
use rhema_core::provider::{ModelProvider, ProviderError};
use rhema_core::request::ModelRequest;
use rhema_provider::{ModelCard, ModelListing};
use rhema_provider_openai_compatible::provider::{OpenAiCompatibleProvider, network_error};
use rhema_provider_openai_compatible::wire::{
    Dialect, PromptCacheKeyRoute, no_cache_control, reasoning_effort_value,
};
use serde_json::Value;

use crate::wire::normalize_models;

/// The production SubQ API base, version segment included. SubQ plans
/// spend the same organization balance through this same base and key.
pub const DEFAULT_BASE_URL: &str = "https://api.subq.ai/v1";

/// The client identification SubQ's edge sees.
pub const SUBQ_USER_AGENT: &str = concat!("rhema/", env!("CARGO_PKG_VERSION"));

/// SubQ Savant's deviations from the generic OpenAI chat-completions
/// shape: reasoning is opaque and replays under `reasoning`, the cache
/// routing key rides the chat body, and the effort key is the standard
/// `reasoning_effort`.
const SUBQ: Dialect = Dialect {
    args_key: "_subq_args_text",
    assistant_reasoning_key: Some("reasoning"),
    reasoning_is_opaque: true,
    replays_reasoning_as_thinking: false,
    effort_key: "reasoning_effort",
    sends_stream_options: true,
    sends_session_id: false,
    sends_prompt_cache_key: PromptCacheKeyRoute::Chat,
    reasoning_effort: reasoning_effort_value,
    automatic_cache_control: no_cache_control,
    upstream_field: rhema_provider_openai_compatible::wire::UpstreamField::Provider,
};

/// The HTTP client every instance uses: bounded connects and name
/// lookups, with the shared stream stall guard.
pub fn http_client() -> reqwest::Client {
    rhema_provider::http::client_builder()
        .user_agent(SUBQ_USER_AGENT)
        .build()
        .expect("the shared client builder is valid")
}

/// SubQ Savant, speaking the shared OpenAI-compatible chat-completions
/// core with SubQ's dialect.
pub struct SubQProvider {
    base_url: String,
    api_key: String,
    http: reqwest::Client,
    transport: OpenAiCompatibleProvider,
}

impl std::fmt::Debug for SubQProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The key never prints; the plain data does.
        f.debug_struct("SubQProvider")
            .field("base_url", &self.base_url)
            .field("api_key", &"<redacted>")
            .field("http", &self.http)
            .finish()
    }
}

impl SubQProvider {
    /// A provider authenticating with `api_key` against
    /// [`DEFAULT_BASE_URL`]. The same key serves pay-as-you-go API
    /// credits and SubQ's Explorer/Adventurer subscription plans.
    pub fn new(api_key: impl Into<String>) -> Self {
        let api_key = api_key.into();
        Self {
            base_url: DEFAULT_BASE_URL.to_owned(),
            transport: transport_for(DEFAULT_BASE_URL, &api_key),
            api_key,
            http: http_client(),
        }
    }

    /// Targets `base_url`, the full versioned base used verbatim with
    /// `/chat/completions` and `/models` appended; trailing slashes are
    /// trimmed. This is how a stored instance reaches a mock server.
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into().trim_end_matches('/').to_owned();
        self.transport = transport_for(&self.base_url, &self.api_key);
        self
    }

    /// The Savant models the key can use (`GET {base}/models`), with
    /// context, vision, and prices filled by the model-facts decorator
    /// where the API listing leaves them blank. Snap models are dropped.
    async fn fetch_models(&self) -> Result<Vec<ModelCard>, ProviderError> {
        let response = self
            .http
            .get(format!("{}/models", self.base_url))
            .bearer_auth_if_present(&self.api_key)
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .map_err(network_error)?;
        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            return Err(api_error(status, &text));
        }
        // Read the body as text: a deployment answering an HTML error
        // page with a 200 must say what came back instead of only
        // "expected value at line 1 column 1".
        let body = response.text().await.map_err(network_error)?;
        let body = body.trim_start_matches('\u{feff}').trim();
        let page: Value = serde_json::from_str(body).map_err(|err| {
            let head: String = body.chars().take(180).collect();
            ProviderError::Api {
                message: format!("malformed models page: {err}; response begins {head:?}"),
                status: None,
            }
        })?;
        Ok(normalize_models(&page))
    }
}

/// The dialect-core transport for one base: the client name and the
/// bearer key when present.
fn transport_for(base_url: &str, api_key: &str) -> OpenAiCompatibleProvider {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::USER_AGENT,
        reqwest::header::HeaderValue::from_static(SUBQ_USER_AGENT),
    );
    OpenAiCompatibleProvider::new(api_key)
        .with_base_url(base_url)
        .with_dialect(SUBQ)
        .with_extra_headers(headers)
}

/// Maps a non-2xx body onto [`ProviderError::Api`], keeping SubQ's
/// OpenAI-shaped `error.message` when present.
pub fn api_error(status: reqwest::StatusCode, raw: &str) -> ProviderError {
    let parsed: Value = serde_json::from_str(raw).unwrap_or_default();
    let message = parsed
        .get("error")
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str)
        .unwrap_or(raw);
    ProviderError::Api {
        message: format!("subq api error (HTTP {}): {message}", status.as_u16()),
        status: Some(status.as_u16()),
    }
}

/// Attaches the bearer header when a key is configured; an empty key
/// means an anonymous catalog request.
trait BearerIfPresent {
    fn bearer_auth_if_present(self, api_key: &str) -> Self;
}

impl BearerIfPresent for reqwest::RequestBuilder {
    fn bearer_auth_if_present(self, api_key: &str) -> Self {
        if api_key.is_empty() {
            self
        } else {
            self.bearer_auth(api_key)
        }
    }
}

#[async_trait]
impl ModelListing for SubQProvider {
    /// The account's Savant models (`GET {base}/models`), normalized to
    /// [`ModelCard`] rows. Snap models are filtered out.
    async fn list_models(&self) -> Result<Vec<ModelCard>, ProviderError> {
        self.fetch_models().await
    }
}

#[async_trait]
impl ModelProvider for SubQProvider {
    /// # Errors
    ///
    /// Fails with [`ProviderError::Network`]/[`ProviderError::Timeout`]
    /// when the transport fails, [`ProviderError::Api`] with the HTTP
    /// status on a non-2xx response, and [`ProviderError::Api`] without
    /// one on a malformed stream chunk or a mid-stream error chunk.
    async fn complete(
        &self,
        req: ModelRequest,
        sink: &mut dyn EventSink,
    ) -> Result<ModelOutput, ProviderError> {
        let mut req = req;
        // Savant always samples at temperature 1 and rejects any other
        // value with a 400. Omit an unset temperature; clamp a set one
        // to the only value the API accepts.
        req.params.temperature = req.params.temperature.map(|_| 1.0);
        self.transport.complete(req, sink).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_prints_presence_never_the_key() {
        let provider = SubQProvider::new("sk-live-secret");
        let printed = format!("{provider:?}");
        assert!(!printed.contains("sk-live-secret"), "{printed}");
        assert!(printed.contains("<redacted>"), "{printed}");
        assert!(printed.contains("base_url"), "{printed}");
    }

    #[test]
    fn the_error_message_reads_subqs_shape() {
        let status = reqwest::StatusCode::UNAUTHORIZED;
        let parsed = api_error(
            status,
            r#"{"error":{"message":"Invalid API key","type":"authentication_error","code":"invalid_api_key"}}"#,
        );
        assert!(parsed.to_string().contains("Invalid API key"), "{parsed}");
        let raw = api_error(status, "not json");
        assert!(raw.to_string().contains("not json"), "{raw}");
    }
}

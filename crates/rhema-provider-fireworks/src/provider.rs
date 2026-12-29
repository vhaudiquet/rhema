//! The [`FireworksProvider`]: Fireworks.ai's Responses and
//! chat-completions transports and its serverless model catalog.

use std::time::Duration;

use async_trait::async_trait;
use rhema_core::event::EventSink;
use rhema_core::output::ModelOutput;
use rhema_core::provider::{ModelProvider, ProviderError};
use rhema_core::request::{ModelRequest, ThinkingEffort};
use rhema_provider::{ModelCard, ModelListing};
use rhema_provider_openai_compatible::provider::{OpenAiCompatibleProvider, network_error};
use rhema_provider_openai_compatible::wire::{
    Dialect, PromptCacheKeyRoute, no_cache_control, reasoning_effort_value,
};
use serde_json::Value;

use crate::wire::{WireCatalogPage, merge_pages, normalize_catalog_page, normalize_proxy_models};

/// The production Fireworks API base, version segment included.
pub const DEFAULT_BASE_URL: &str = "https://api.fireworks.ai/inference/v1";

/// The model a fresh Fireworks login runs when neither the user nor the
/// frontend names one: a current serverless chat model.
pub const DEFAULT_MODEL: &str = "accounts/fireworks/models/glm-5p3-flash";

/// The client identification Fireworks' edge sees.
pub const FIREWORKS_USER_AGENT: &str = concat!("rhema/", env!("CARGO_PKG_VERSION"));

/// Fireworks' deviations from the generic OpenAI shape: reasoning
/// streams in `reasoning_content` and replays there on assistant
/// tool-call turns; effort rides in `reasoning_effort`; prompt caching
/// is automatic and takes the conversation id as `prompt_cache_key` on
/// both request shapes.
const FIREWORKS: Dialect = Dialect {
    args_key: "_fireworks_args_text",
    assistant_reasoning_key: Some("reasoning_content"),
    reasoning_is_opaque: false,
    replays_reasoning_as_thinking: false,
    effort_key: "reasoning_effort",
    sends_stream_options: true,
    sends_session_id: false,
    sends_prompt_cache_key: PromptCacheKeyRoute::Both,
    reasoning_effort: reasoning_effort_value,
    automatic_cache_control: no_cache_control,
    upstream_field: rhema_provider_openai_compatible::wire::UpstreamField::Provider,
};

/// The HTTP client every instance uses: bounded connects and name
/// lookups, with the shared stream stall guard.
pub fn http_client() -> reqwest::Client {
    rhema_provider::http::client_builder()
        .user_agent(FIREWORKS_USER_AGENT)
        .build()
        .expect("the shared client builder is valid")
}

/// Fireworks.ai, speaking the shared OpenAI-compatible core with the
/// Fireworks dialect. Turns default to the Responses API, the documented
/// OpenAI-compatible route (`POST {base}/responses`); [`Self::with_api`]
/// flips the same transport to chat completions.
pub struct FireworksProvider {
    base_url: String,
    api_key: String,
    http: reqwest::Client,
    transport: OpenAiCompatibleProvider,
    /// The request shape `complete` speaks: Responses by default.
    api: rhema_provider_openai_compatible::Api,
}

impl std::fmt::Debug for FireworksProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The key never prints; the plain data does.
        f.debug_struct("FireworksProvider")
            .field("base_url", &self.base_url)
            .field("api_key", &"<redacted>")
            .field("api", &self.api)
            .field("http", &self.http)
            .finish()
    }
}

impl FireworksProvider {
    /// A provider authenticating with `api_key` against
    /// [`DEFAULT_BASE_URL`], speaking the Responses API by default.
    pub fn new(api_key: impl Into<String>) -> Self {
        let api_key = api_key.into();
        let api = rhema_provider_openai_compatible::Api::Responses;
        Self {
            base_url: DEFAULT_BASE_URL.to_owned(),
            transport: transport_for(DEFAULT_BASE_URL, &api_key, api),
            api,
            api_key,
            http: http_client(),
        }
    }

    /// Targets `base_url`, the full versioned base used verbatim with
    /// `/responses`, `/chat/completions`, and the catalog route; trailing
    /// slashes are trimmed. This is how a stored instance reaches a
    /// regional endpoint, a proxy, or a mock server.
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into().trim_end_matches('/').to_owned();
        self.transport = transport_for(&self.base_url, &self.api_key, self.api);
        self
    }

    /// Chooses the request shape `complete` speaks: the Responses API by
    /// default, or the chat-completions dialect the instance's `api: chat`
    /// pins. Both share the same base, key, and model ids.
    pub fn with_api(mut self, api: rhema_provider_openai_compatible::Api) -> Self {
        self.api = api;
        self.transport = transport_for(&self.base_url, &self.api_key, self.api);
        self
    }

    /// Fetches the chat models the key can run. On Fireworks' own
    /// `/inference/v1` route the documented control-plane catalog
    /// (`GET {root}/v1/accounts/fireworks/models?filter=supports_serverless=true`)
    /// is paginated and normalized here; any other base override reads
    /// the plain OpenAI-compatible `GET {base}/models` page instead.
    async fn fetch_models(&self) -> Result<Vec<ModelCard>, ProviderError> {
        if let Some(root) = self.base_url.strip_suffix("/inference/v1") {
            self.fetch_public_models(root).await
        } else {
            self.fetch_proxy_models().await
        }
    }

    /// Reads every page of the control-plane serverless catalog.
    async fn fetch_public_models(&self, root: &str) -> Result<Vec<ModelCard>, ProviderError> {
        let url = format!("{root}/v1/accounts/fireworks/models");
        let mut pages: Vec<Vec<ModelCard>> = Vec::new();
        let mut page_token: Option<String> = None;
        for _ in 0..50 {
            let mut query: Vec<(&str, String)> = vec![
                ("filter", "supports_serverless=true".to_owned()),
                ("pageSize", "200".to_owned()),
            ];
            if let Some(token) = page_token.as_deref() {
                query.push(("pageToken", token.to_owned()));
            }
            let response = self
                .http
                .get(&url)
                .query(&query)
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
            let body = response.text().await.map_err(network_error)?;
            let body = body.trim_start_matches('\u{feff}').trim();
            let page: WireCatalogPage = serde_json::from_str(body).map_err(|err| {
                let head: String = body.chars().take(180).collect();
                ProviderError::Api {
                    message: format!("malformed models page: {err}; response begins {head:?}"),
                    status: None,
                }
            })?;
            pages.push(normalize_catalog_page(&page));
            let next = page
                .next_page_token
                .map(|token| token.trim().to_owned())
                .filter(|token| !token.is_empty());
            match next {
                Some(token) if Some(token.as_str()) != page_token.as_deref() => {
                    page_token = Some(token);
                }
                _ => break,
            }
        }
        Ok(merge_pages(pages))
    }

    /// Reads the generic OpenAI-shaped models page a base override
    /// points at.
    async fn fetch_proxy_models(&self) -> Result<Vec<ModelCard>, ProviderError> {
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
        let body = response.text().await.map_err(network_error)?;
        let body = body.trim_start_matches('\u{feff}').trim();
        let page: Value = serde_json::from_str(body).map_err(|err| {
            let head: String = body.chars().take(180).collect();
            ProviderError::Api {
                message: format!("malformed models page: {err}; response begins {head:?}"),
                status: None,
            }
        })?;
        if page.get("data").is_some() {
            Ok(normalize_proxy_models(&page))
        } else if page.get("models").is_some() {
            let page: WireCatalogPage =
                serde_json::from_value(page).map_err(|err| ProviderError::Api {
                    message: format!("malformed models page: {err}"),
                    status: None,
                })?;
            Ok(normalize_catalog_page(&page))
        } else {
            Err(ProviderError::Api {
                message: "malformed models page: expected a `data` or `models` array".to_owned(),
                status: None,
            })
        }
    }
}

/// The dialect-core transport for one base: the client name, the bearer
/// key when present, and the chosen request shape.
fn transport_for(
    base_url: &str,
    api_key: &str,
    api: rhema_provider_openai_compatible::Api,
) -> OpenAiCompatibleProvider {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::USER_AGENT,
        reqwest::header::HeaderValue::from_static(FIREWORKS_USER_AGENT),
    );
    OpenAiCompatibleProvider::new(api_key)
        .with_base_url(base_url)
        .with_dialect(FIREWORKS)
        .with_api(api)
        .with_extra_headers(headers)
}

/// Maps a non-2xx body onto [`ProviderError::Api`], keeping Fireworks'
/// OpenAI-shaped `error.message` when present.
pub fn api_error(status: reqwest::StatusCode, raw: &str) -> ProviderError {
    let parsed: Value = serde_json::from_str(raw).unwrap_or_default();
    let message = parsed
        .get("error")
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str)
        .or_else(|| parsed.get("detail").and_then(Value::as_str))
        .or_else(|| parsed.get("message").and_then(Value::as_str))
        .unwrap_or(raw);
    ProviderError::Api {
        message: format!("fireworks api error (HTTP {}): {message}", status.as_u16()),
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
impl ModelListing for FireworksProvider {
    /// The serverless chat models the key can run, normalized to
    /// [`ModelCard`] rows with their context windows and image-input
    /// capability. Published prices and remaining facts are filled by
    /// the shared model-facts decorator.
    async fn list_models(&self) -> Result<Vec<ModelCard>, ProviderError> {
        self.fetch_models().await
    }
}

#[async_trait]
impl ModelProvider for FireworksProvider {
    /// # Errors
    ///
    /// Fails with [`ProviderError::Network`]/[`ProviderError::Timeout`]
    /// when the transport fails, [`ProviderError::Api`] with the HTTP
    /// status on a non-2xx response, and [`ProviderError::Api`] without
    /// one on a malformed stream chunk or a mid-stream error chunk.
    async fn complete(
        &self,
        mut req: ModelRequest,
        sink: &mut dyn EventSink,
    ) -> Result<ModelOutput, ProviderError> {
        // Fireworks' documented effort tiers start at `low`; the
        // interface's `minimal` maps onto the nearest one.
        if req.params.thinking == ThinkingEffort::Minimal {
            req.params.thinking = ThinkingEffort::Low;
        }
        self.transport.complete(req, sink).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_prints_presence_never_the_key() {
        let provider = FireworksProvider::new("sk-live-secret");
        let printed = format!("{provider:?}");
        assert!(!printed.contains("sk-live-secret"), "{printed}");
        assert!(printed.contains("<redacted>"), "{printed}");
        assert!(printed.contains("base_url"), "{printed}");
        assert!(printed.contains("api"), "{printed}");
    }

    #[test]
    fn the_error_message_reads_fireworks_shapes() {
        let status = reqwest::StatusCode::UNAUTHORIZED;
        let err = api_error(
            status,
            r#"{"error":{"message":"The API key you provided is invalid.","code":"UNAUTHORIZED"}}"#,
        );
        assert!(
            err.to_string()
                .contains("The API key you provided is invalid"),
            "{err}"
        );
        assert!(err.to_string().contains("fireworks api error"), "{err}");
        let raw = api_error(status, "not json");
        assert!(raw.to_string().contains("not json"), "{raw}");
    }

    #[test]
    fn the_default_base_and_model_are_fireworks_routes() {
        assert_eq!(DEFAULT_BASE_URL, "https://api.fireworks.ai/inference/v1");
        assert!(DEFAULT_MODEL.starts_with("accounts/fireworks/models/"));
    }
}

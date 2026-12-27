//! The [`QEngineProvider`]: HTTP and SSE transport for QEngine's
//! OpenAI-compatible API.
//!
//! One `POST {base}/v1/chat/completions` with `stream: true` per exchange;
//! the optional API key rides in the `Authorization: Bearer` header, never
//! a query parameter, so it never lands in URLs or access logs. Transport
//! failures map onto [`ProviderError`]: timeouts to
//! [`ProviderError::Timeout`], other network failures to
//! [`ProviderError::Network`], non-2xx responses (with the body's
//! `error.message` when present) to [`ProviderError::Api`] with the HTTP
//! status, and unparseable stream chunks and mid-stream error chunks to
//! [`ProviderError::Api`] without one.

use async_trait::async_trait;
use rhema_core::event::EventSink;
use rhema_core::output::ModelOutput;
use rhema_core::provider::{ModelProvider, ProviderError};
use rhema_core::request::ModelRequest;
use rhema_provider::{ModelCard, ModelListing};
use rhema_provider_openai_compatible::provider::{
    OpenAiCompatibleProvider, network_error as dialect_network_error,
};
use rhema_provider_openai_compatible::wire::WireErrorBody;

use crate::wire::QENGINE;

/// QEngine's default listen address on Linux and Docker. The Windows
/// installer serves on port 9292 instead; a stored URL or `QENGINE_URL`
/// overrides either default.
pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:8080";

/// QEngine server backend, speaking its OpenAI-compatible
/// chat-completions API through the shared dialect core.
pub struct QEngineProvider {
    base_url: String,
    api_key: Option<String>,
    http: reqwest::Client,
    /// The dialect-core transport carrying QEngine's dialect; every
    /// completion goes through it.
    transport: OpenAiCompatibleProvider,
}

impl std::fmt::Debug for QEngineProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The key never prints; the plain data does.
        f.debug_struct("QEngineProvider")
            .field("base_url", &self.base_url)
            .field("api_key", &"<redacted>")
            .field("http", &self.http)
            .finish()
    }
}

impl QEngineProvider {
    /// A provider against `base_url` (trailing slashes trimmed) with no
    /// authentication, the default open QEngine setup.
    pub fn new(base_url: impl Into<String>) -> Self {
        let base_url = base_url.into().trim_end_matches('/').to_owned();
        Self {
            transport: transport_for(&base_url, None),
            api_key: None,
            base_url,
            // A dead server must fail fast: connects and name lookups
            // cap at 10s, and a stream that stops producing bytes for
            // 90s is dead too. Streaming calls get no total timeout,
            // generations can run for minutes.
            http: rhema_provider::http::client_builder()
                .build()
                .expect("the shared client builder is valid"),
        }
    }

    /// Authenticates with an `Authorization: Bearer` header, for servers
    /// behind a proxy that checks one. Header only: the key never goes
    /// in a URL.
    pub fn with_api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self.transport = transport_for(&self.base_url, self.api_key.as_deref());
        self
    }

    /// The server's runtime properties. QEngine serves one model, so no
    /// model query is needed; `default_generation_settings.n_ctx` and
    /// `max_model_len` carry the same context.
    async fn props(&self) -> Result<Option<u64>, ProviderError> {
        let response = self
            .http
            .get(format!("{}/props", self.base_url))
            .authorized(&self.api_key)
            .timeout(std::time::Duration::from_secs(20))
            .send()
            .await
            .map_err(network_error)?;
        let status = response.status();
        if !status.is_success() {
            return Ok(None);
        }
        let props: serde_json::Value = response.json().await.map_err(|err| ProviderError::Api {
            message: format!("malformed props: {err}"),
            status: None,
        })?;
        Ok(crate::wire::context_from_props(&props))
    }
}

/// Attaches the bearer header when a key is configured.
trait Authorized {
    fn authorized(self, api_key: &Option<String>) -> reqwest::RequestBuilder;
}

impl Authorized for reqwest::RequestBuilder {
    fn authorized(self, api_key: &Option<String>) -> reqwest::RequestBuilder {
        match api_key {
            Some(key) => self.bearer_auth(key),
            None => self,
        }
    }
}

/// Maps a non-2xx body onto [`ProviderError::Api`], keeping the OpenAI
/// error shape's `error.message` when the body has it, and carrying the
/// HTTP status structurally for [`ProviderError::is_retryable`].
fn api_error(status: reqwest::StatusCode, raw: &str) -> ProviderError {
    let parsed: WireErrorBody = serde_json::from_str(raw).unwrap_or_default();
    ProviderError::Api {
        // The listing-side prefix names the server, not the dialect.
        message: format!(
            "qengine api error (HTTP {}): {}",
            status.as_u16(),
            parsed.message(raw)
        ),
        status: Some(status.as_u16()),
    }
}

/// Maps a transport failure onto [`ProviderError`]; reqwest errors cannot be
/// carried in [`ProviderError`] directly (it is `Clone + Eq`).
fn network_error(err: reqwest::Error) -> ProviderError {
    dialect_network_error(err)
}

/// The dialect-core transport for one QEngine server: its `/v1` base, its
/// dialect, its optional bearer key.
fn transport_for(base_url: &str, api_key: Option<&str>) -> OpenAiCompatibleProvider {
    OpenAiCompatibleProvider::new(api_key.unwrap_or_default())
        .with_base_url(format!("{base_url}/v1"))
        .with_dialect(QENGINE)
}

#[async_trait]
impl ModelListing for QEngineProvider {
    /// The model the server can serve, normalized into the shared
    /// [`ModelCard`] row (`GET /v1/models`; QEngine lists the loaded
    /// model under its served name). A listing without a context falls
    /// back to `/props`.
    ///
    /// # Errors
    ///
    /// Fails with [`ProviderError::Network`]/[`ProviderError::Timeout`]
    /// when the transport fails, [`ProviderError::Api`] with the HTTP
    /// status on a non-2xx listing, and [`ProviderError::Api`] without
    /// one on a malformed listing or props body.
    async fn list_models(&self) -> Result<Vec<ModelCard>, ProviderError> {
        let response = self
            .http
            .get(format!("{}/v1/models", self.base_url))
            .authorized(&self.api_key)
            .timeout(std::time::Duration::from_secs(20))
            .send()
            .await
            .map_err(network_error)?;
        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            return Err(api_error(status, &text));
        }
        let page: serde_json::Value = response.json().await.map_err(|err| ProviderError::Api {
            message: format!("malformed models page: {err}"),
            status: None,
        })?;
        let mut models = crate::wire::normalize_models(&page);

        if models.len() == 1
            && models[0].context_length.is_none()
            && let Some(n_ctx) = self.props().await?
        {
            models[0].context_length = Some(n_ctx);
        }
        Ok(models.into_iter().map(ModelCard::from).collect())
    }
}

#[async_trait]
impl ModelProvider for QEngineProvider {
    /// # Errors
    ///
    /// Fails exactly as the shared dialect core completes: transport
    /// failures map to [`ProviderError::Network`]/[`ProviderError::Timeout`],
    /// non-2xx responses (with the body's `error.message` when present)
    /// to [`ProviderError::Api`] with the HTTP status, and malformed
    /// stream chunks or mid-stream error chunks to [`ProviderError::Api`]
    /// without one.
    async fn complete(
        &self,
        req: ModelRequest,
        sink: &mut dyn EventSink,
    ) -> Result<ModelOutput, ProviderError> {
        self.transport.complete(req, sink).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_prints_presence_never_the_key() {
        let provider =
            QEngineProvider::new("http://127.0.0.1:8080").with_api_key("sk-local-secret");
        let printed = format!("{provider:?}");
        assert!(!printed.contains("sk-local-secret"), "{printed}");
        assert!(printed.contains("<redacted>"), "{printed}");
        // The plain data stays visible.
        assert!(printed.contains("base_url"), "{printed}");
    }
}

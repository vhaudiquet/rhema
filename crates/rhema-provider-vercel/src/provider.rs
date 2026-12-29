//! The [`VercelProvider`]: HTTP transport for the AI Gateway's catalog
//! and credits endpoints, with completions driven through the shared
//! dialect core ([`rhema_provider_openai_compatible`]) speaking chat
//! completions (`POST {base}/chat/completions`).
//!
//! The gateway documents the Responses API beside chat completions;
//! chat completions is the default here because it is the surface
//! every gateway model takes, the one the Token Pass routing and its
//! coding-agent references spell, and the one whose effort parameter
//! (`reasoning_effort`) the shared dialect sends as-is. Auth is by API
//! key in the `Authorization: Bearer` header, never a query parameter,
//! so the key never lands in URLs or access logs. Transport failures
//! map onto [`ProviderError`] exactly as the shared core completes:
//! timeouts to [`ProviderError::Timeout`], other network failures to
//! [`ProviderError::Network`], non-2xx responses (with the body's
//! `error.message` when present) to [`ProviderError::Api`], unparseable
//! stream chunks and mid-stream error chunks to [`ProviderError::Api`]
//! too.
//!
//! Timeouts are layered: the client bounds connection setup (10s) and
//! each stream read (90s, a stall guard, not a duration cap, because a
//! long generation is legitimate), and non-streaming calls (the models
//! list, the credits check) carry a 20s overall request timeout.
//! Streaming calls get no total timeout for the same reason.

use std::time::Duration;

use async_trait::async_trait;
use rhema_core::event::EventSink;
use rhema_core::output::ModelOutput;
use rhema_core::provider::{ModelProvider, ProviderError};
use rhema_core::request::ModelRequest;
use rhema_provider::{Allowance, ModelCard, ModelListing};
use rhema_provider_openai_compatible::provider::{
    OpenAiCompatibleProvider, network_error as dialect_network_error,
};
use rhema_provider_openai_compatible::wire::WireErrorBody;
use serde::de::DeserializeOwned;

use crate::wire::{VERCEL, WireCredits, WireModelsPage, featured_models, normalize_models};

/// The production AI Gateway base, version segment included.
pub const DEFAULT_BASE_URL: &str = "https://ai-gateway.vercel.sh/v1";

/// A Vercel AI Gateway backend, pay-as-you-go credit or the Token Pass
/// subscription. The two share one endpoint, one key, and one wire;
/// [`Self::token_pass`] pins every request to the pass.
pub struct VercelProvider {
    base_url: String,
    api_key: String,
    http: reqwest::Client,
    /// Whether the requests draw the Token Pass allowance: the routing
    /// pin rides the body and the listing offers the featured models
    /// only. `false` is the gateway itself, metered and free-routing.
    pass: bool,
    /// The dialect-core transport carrying the gateway's dialect and
    /// the routing pin; every completion goes through it.
    transport: OpenAiCompatibleProvider,
}

impl std::fmt::Debug for VercelProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The key never prints; the plain data does.
        f.debug_struct("VercelProvider")
            .field("base_url", &self.base_url)
            .field("api_key", &"<redacted>")
            .field("pass", &self.pass)
            .finish()
    }
}

impl VercelProvider {
    /// The gateway itself, authenticating with `api_key` against
    /// [`DEFAULT_BASE_URL`]: every model the catalog lists, billed to
    /// the team's credit balance, the gateway free to route and fail
    /// over as it likes.
    ///
    /// An empty key is accepted but useless for completions: the header
    /// is omitted and the gateway answers 401. Listing models works
    /// without one, the catalog is public.
    pub fn new(api_key: impl Into<String>) -> Self {
        Self::plan(api_key, false)
    }

    /// The Token Pass subscription, authenticating with `api_key`
    /// against [`DEFAULT_BASE_URL`]: the featured open-weight models
    /// only, every request pinned to the pass's `token-pass` provider
    /// so usage draws the monthly allowance and runs out loudly
    /// (`429` on the 5-hour window, `403` on the monthly credit)
    /// instead of falling through to the credit balance.
    pub fn token_pass(api_key: impl Into<String>) -> Self {
        Self::plan(api_key, true)
    }

    /// One plan's construction, the two differing only in the pin and
    /// the listing filter.
    fn plan(api_key: impl Into<String>, pass: bool) -> Self {
        let api_key = api_key.into();
        Self {
            base_url: DEFAULT_BASE_URL.to_owned(),
            api_key: api_key.clone(),
            http: http_client(),
            pass,
            transport: transport_for(DEFAULT_BASE_URL, &api_key, pass),
        }
    }

    /// Targets `base_url`, the full versioned base used verbatim with
    /// `/chat/completions`, `/models`, and `/credits` appended;
    /// trailing slashes are trimmed. This is how a stored instance
    /// reaches a mock server.
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into().trim_end_matches('/').to_owned();
        self.transport = transport_for(&self.base_url, &self.api_key, self.pass);
        self
    }

    /// The plan's allowance: the team's prepaid credit balance on the
    /// gateway, the pass's remaining monthly credit in pass mode.
    /// `GET {base}/credits` answers both; a pass mode call on a team
    /// with no active Token Pass fails, the badge's absence over a
    /// wrong figure.
    ///
    /// # Errors
    ///
    /// Fails on a transport error, a non-2xx response, or a body
    /// without the figure the plan reads.
    pub async fn allowance(&self) -> Result<Allowance, ProviderError> {
        let credits: WireCredits = self.get_json("/credits").await?;
        let figure = if self.pass {
            crate::wire::token_pass_allowance(&credits)
        } else {
            crate::wire::gateway_allowance(&credits)
        };
        figure.ok_or_else(|| ProviderError::Api {
            message: if self.pass {
                "credit response carries no Token Pass figure; the team has no active Token Pass"
                    .to_owned()
            } else {
                "credit response carries no balance".to_owned()
            },
            status: None,
        })
    }

    /// GETs one authenticated JSON body off the base URL, under the
    /// listing-style 20s overall timeout.
    async fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T, ProviderError> {
        let response = self
            .http
            .get(format!("{}{path}", self.base_url))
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
        response.json().await.map_err(|err| ProviderError::Api {
            message: format!("malformed {path} response: {err}"),
            status: None,
        })
    }

    /// The gateway's public catalog (`GET {base}/models`), normalized
    /// to [`ModelCard`] rows. The Token Pass plan reduces the result to
    /// the featured set, the only ids the pass serves.
    async fn fetch_models(&self) -> Result<Vec<ModelCard>, ProviderError> {
        let page: WireModelsPage = self.get_json("/models").await?;
        let models = normalize_models(&page);
        Ok(if self.pass {
            featured_models(models)
        } else {
            models
        })
    }
}

/// The HTTP client every instance uses: bounded connects and name
/// lookups, with the shared stream stall guard.
pub fn http_client() -> reqwest::Client {
    rhema_provider::http::client_builder()
        .build()
        .expect("the shared client builder is valid")
}

/// The dialect-core transport for one base: the gateway's dialect, the
/// bearer key when present, and the Token Pass pin when the plan is
/// the pass.
fn transport_for(base_url: &str, api_key: &str, pass: bool) -> OpenAiCompatibleProvider {
    let mut provider = OpenAiCompatibleProvider::new(api_key)
        .with_base_url(base_url)
        .with_dialect(VERCEL);
    if pass {
        provider = provider.with_upstream(Some(crate::wire::token_pass_pin()));
    }
    provider
}

/// Attaches the bearer header when a key is configured; an empty key
/// means an anonymous catalog request.
trait BearerIfPresent {
    /// The request with or without the `Authorization` header.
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

/// Maps a non-2xx body onto [`ProviderError::Api`], keeping the
/// gateway's OpenAI-shaped `error.message` when the body has it.
fn api_error(status: reqwest::StatusCode, raw: &str) -> ProviderError {
    let parsed: WireErrorBody = serde_json::from_str(raw).unwrap_or_default();
    ProviderError::Api {
        message: format!(
            "vercel api gateway error (HTTP {}): {}",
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

#[async_trait]
impl ModelListing for VercelProvider {
    /// The plan's models: the whole catalog on the gateway, the
    /// featured set in Token Pass mode, prices and facts as the
    /// gateway publishes them.
    async fn list_models(&self) -> Result<Vec<ModelCard>, ProviderError> {
        self.fetch_models().await
    }
}

#[async_trait]
impl ModelProvider for VercelProvider {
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
        self.transport.complete(req, sink).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_prints_presence_never_the_key() {
        for provider in [
            VercelProvider::new("gw-secret"),
            VercelProvider::token_pass("gw-secret"),
        ] {
            let printed = format!("{provider:?}");
            assert!(!printed.contains("gw-secret"), "{printed}");
            assert!(printed.contains("<redacted>"), "{printed}");
        }
    }

    #[test]
    fn the_plans_differ_only_in_the_pin() {
        let gateway = VercelProvider::new("k");
        let pass = VercelProvider::token_pass("k");
        assert!(!gateway.pass);
        assert!(pass.pass);
    }

    #[test]
    fn the_error_message_reads_the_gateway_shape() {
        let status = reqwest::StatusCode::FORBIDDEN;
        let parsed = api_error(
            status,
            r#"{"error":{"message":"This API key is scoped to Vercel Token Pass and can only be used with Token Pass models.","type":"no_providers_available"}}"#,
        );
        assert!(
            parsed.to_string().contains("scoped to Vercel Token Pass"),
            "{parsed}"
        );
        assert!(parsed.to_string().contains("HTTP 403"), "{parsed}");
        let raw = api_error(status, "not json");
        assert!(raw.to_string().contains("not json"), "{raw}");
    }
}

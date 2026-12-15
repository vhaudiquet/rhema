//! The [`ChatGptProvider`]: the ChatGPT backend's HTTP and SSE
//! transport, and the access token's refresh.
//!
//! The caller hands the constructor one credential string, the login
//! flow's JSON, or a bare access token (see
//! [`ChatGptCredential::parse`]). The provider calls
//! `POST {api}/responses` with the bearer token. The access token
//! authenticates the request; the issued client id belongs to the OAuth
//! refresh. There is no workspace header and no client-attribution
//! header on this route. A
//! token inside the refresh margin is refreshed before the call; a 401
//! mid-turn refreshes once and retries, because a cached token can
//! expire between the margin check and the request. With a
//! [`ChatGptCredentialStore`] attached, a refresh reloads the latest
//! record under an exclusive lock, then saves the rotated access,
//! refresh, expiry, and scopes together before using them.
//!
//! Timeouts follow the sibling adapters: connect capped (10s), stream
//! reads stall-guarded at 90s, which bounds stalls and not duration, and
//! the non-streaming calls (refresh, models list) under a 20s overall
//! timeout. Streaming calls get no total timeout.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt;
use rhema_core::event::EventSink;
use rhema_core::output::ModelOutput;
use rhema_core::provider::{ModelProvider, ProviderError};
use rhema_core::request::ModelRequest;
use rhema_provider::{ModelCard, ModelListing, SseDecoder};
use serde_json::Value;
use tokio::sync::Mutex as AsyncMutex;

use crate::credential::{ChatGptCredential, ChatGptCredentialStore, TokenResponse, now_epoch};
use crate::login::{DEFAULT_RESOURCE, DEFAULT_TOKEN_URL};
use crate::wire::{StreamAssembler, normalize_models, request_body};

/// The OpenAI API base every Responses call and model listing uses.
pub const DEFAULT_API_BASE: &str = "https://api.openai.com/v1";

/// The HTTP client every instance shares: bounded connects and name
/// lookups, stream reads stall-guarded, never total-time capped.
fn http_client() -> reqwest::Client {
    rhema_provider::http::client_builder()
        .build()
        .expect("the shared client builder is valid")
}

/// The ChatGPT subscription backend, driven by an OAuth access token
/// the provider refreshes as needed.
pub struct ChatGptProvider {
    credential: AsyncMutex<CredentialState>,
    /// Where rotated credentials are written back, when a frontend
    /// keeps them in protected storage.
    store: Option<Arc<dyn ChatGptCredentialStore>>,
    http: reqwest::Client,
    api_base: String,
    token_url: String,
    /// Stable for the provider's lifetime: one conversation's turns
    /// share a prompt cache.
    prompt_cache_key: String,
}

/// The live credential and whether the store still needs its latest
/// version. A failed write leaves the record dirty, so the next token
/// use retries the save before sending a request.
struct CredentialState {
    credential: ChatGptCredential,
    dirty: bool,
}

impl std::fmt::Debug for ChatGptProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The credential authenticates; it never prints.
        f.debug_struct("ChatGptProvider")
            .field("credential", &"<redacted>")
            .field("store", &self.store.as_ref().map(|_| "<configured>"))
            .field("http", &self.http)
            .field("api_base", &self.api_base)
            .field("token_url", &self.token_url)
            .field("prompt_cache_key", &self.prompt_cache_key)
            .finish()
    }
}

impl ChatGptProvider {
    /// A provider on `credential`, which is the login flow's `Completed` JSON,
    /// or a bare access token.
    pub fn new(credential: impl Into<String>) -> Self {
        Self {
            credential: AsyncMutex::new(CredentialState {
                credential: ChatGptCredential::parse(&credential.into()),
                dirty: false,
            }),
            store: None,
            http: http_client(),
            api_base: DEFAULT_API_BASE.to_owned(),
            token_url: DEFAULT_TOKEN_URL.to_owned(),
            prompt_cache_key: crate::login::random_token(),
        }
    }

    /// Writes refreshed credentials back to `store` and reloads the
    /// latest record before each refresh. The provider takes the
    /// store's refresh lock across the exchange, so concurrent
    /// providers and processes serialize rotating-token refreshes.
    pub fn with_credential_store(mut self, store: Arc<dyn ChatGptCredentialStore>) -> Self {
        self.store = Some(store);
        self
    }

    /// Answers calls at `api_base` instead of [`DEFAULT_API_BASE`]
    /// (trailing slashes trimmed). A test seam: production code never
    /// calls this.
    pub fn with_api_base(mut self, api_base: impl Into<String>) -> Self {
        self.api_base = api_base.into().trim_end_matches('/').to_owned();
        self
    }

    /// Refreshes at `token_url` instead of the issuer's
    /// [`DEFAULT_TOKEN_URL`]. A test seam: production code never calls
    /// this.
    pub fn with_token_url(mut self, token_url: impl Into<String>) -> Self {
        self.token_url = token_url.into().trim_end_matches('/').to_owned();
        self
    }

    /// The bearer token to use, refreshing proactively when the token
    /// is inside the expiry margin. `force` asks for a refresh after a
    /// 401; a newer token loaded from the store satisfies it without
    /// another exchange.
    async fn token(&self, force: bool) -> Result<String, ProviderError> {
        let mut state = self.credential.lock().await;
        self.flush_pending_save(&mut state).await?;
        let expired = state.credential.needs_refresh(now_epoch());
        if !(force || expired) || state.credential.refresh_token.is_none() {
            return Ok(state.credential.access_token.clone());
        }
        let previous_access = state.credential.access_token.clone();
        let _guard = match &self.store {
            Some(store) => Some(store.lock_refresh().await.map_err(store_error)?),
            None => None,
        };
        if let Some(store) = &self.store {
            let latest = store.load().await.map_err(store_error)?;
            if let Some(raw) = latest {
                let latest = ChatGptCredential::parse(&raw);
                if !latest.access_token.is_empty() && latest != state.credential {
                    state.credential = latest;
                    state.dirty = false;
                }
            }
            // Another process may have rotated the token while this
            // provider held the old one; reuse the fresh replacement.
            if state.credential.access_token != previous_access
                && !state.credential.needs_refresh(now_epoch())
            {
                return Ok(state.credential.access_token.clone());
            }
        }
        let expired = state.credential.needs_refresh(now_epoch());
        if !force && !expired {
            return Ok(state.credential.access_token.clone());
        }
        if state.credential.refresh_token.is_none() {
            return Ok(state.credential.access_token.clone());
        }
        let refreshed = self.refresh(&state.credential).await?;
        state.credential = refreshed;
        state.dirty = true;
        self.flush_pending_save(&mut state).await?;
        Ok(state.credential.access_token.clone())
    }

    /// Saves the in-memory credential when a previous write failed.
    async fn flush_pending_save(&self, state: &mut CredentialState) -> Result<(), ProviderError> {
        if !state.dirty {
            return Ok(());
        }
        if let Some(store) = &self.store {
            store
                .save(state.credential.to_json())
                .await
                .map_err(store_error)?;
        }
        state.dirty = false;
        Ok(())
    }

    /// Whether a refresh token is available for a 401 retry.
    async fn can_refresh(&self) -> bool {
        self.credential
            .lock()
            .await
            .credential
            .refresh_token
            .is_some()
    }

    /// Exchanges the refresh token for a fresh access token. Callers
    /// hold the credential lock across this, which serializes
    /// refreshes.
    async fn refresh(
        &self,
        credential: &ChatGptCredential,
    ) -> Result<ChatGptCredential, ProviderError> {
        let Some(refresh_token) = credential.refresh_token.as_deref() else {
            return Err(ProviderError::Api {
                message: "chatgpt credential carries no refresh token; sign in again".to_owned(),
                status: None,
            });
        };
        let Some(client_id) = credential.client_id.as_deref() else {
            return Err(ProviderError::Api {
                message: "the chatgpt credential carries no issued client id; sign in again"
                    .to_owned(),
                status: None,
            });
        };
        let response = self
            .http
            .post(&self.token_url)
            .header(reqwest::header::ACCEPT, "application/json")
            .form(&[
                ("grant_type", "refresh_token"),
                ("client_id", client_id),
                ("refresh_token", refresh_token),
                ("resource", DEFAULT_RESOURCE),
            ])
            // A bounded exchange, not a stream.
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .map_err(network_error)?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(api_error(status, &text));
        }
        let parsed: TokenResponse =
            serde_json::from_str(&text).map_err(|err| ProviderError::Api {
                message: format!("malformed chatgpt refresh response: {err}"),
                status: None,
            })?;
        if parsed.access_token.is_empty() {
            return Err(ProviderError::Api {
                message: "the chatgpt refresh response carries no access token".to_owned(),
                status: None,
            });
        }
        let refresh_token = parsed
            .refresh_token
            .filter(|token| !token.is_empty())
            .or_else(|| credential.refresh_token.clone());
        let scopes: Vec<String> = parsed
            .scope
            .as_deref()
            .unwrap_or_default()
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        let mut refreshed = ChatGptCredential::from_tokens(
            parsed.access_token,
            refresh_token,
            parsed.id_token,
            parsed.expires_in,
        );
        // A refresh may omit the ID token and the registration facts;
        // carry them over so the next refresh and reauth still work.
        refreshed.id_token = refreshed.id_token.or_else(|| credential.id_token.clone());
        refreshed.client_id = credential.client_id.clone();
        refreshed.ext_agent_host_id = credential.ext_agent_host_id.clone();
        refreshed.issuer = credential.issuer.clone();
        refreshed.subject = credential.subject.clone();
        refreshed.scopes = if scopes.is_empty() {
            credential.scopes.clone()
        } else {
            scopes
        };
        refreshed.saved_at = Some(now_epoch());
        refreshed.email = refreshed.email.or_else(|| credential.email.clone());
        Ok(refreshed)
    }

    /// Sends one Responses request.
    async fn post(
        &self,
        access_token: &str,
        body: &crate::wire::ResponsesRequest,
    ) -> Result<reqwest::Response, ProviderError> {
        self.http
            .post(format!("{}/responses", self.api_base))
            .bearer_auth(access_token)
            .header(reqwest::header::ACCEPT, "text/event-stream")
            .header(reqwest::header::USER_AGENT, user_agent())
            .json(body)
            .send()
            .await
            .map_err(network_error)
    }

    /// Sends one models request.
    async fn get_models(&self, access_token: &str) -> Result<reqwest::Response, ProviderError> {
        self.http
            .get(format!("{}/models", self.api_base))
            .bearer_auth(access_token)
            .header(reqwest::header::ACCEPT, "application/json")
            .header(reqwest::header::USER_AGENT, user_agent())
            // A bounded listing call, not a stream.
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .map_err(network_error)
    }
}

/// The `User-Agent` every call carries.
fn user_agent() -> String {
    format!("rhema/{}", env!("CARGO_PKG_VERSION"))
}

/// Drains one Responses SSE response to its terminal event,
/// assembling the output and emitting streaming events on the way.
/// The bytes running out without a terminal event is a truncated
/// stream: the drain fails as a retryable network error, never a
/// silent stop.
async fn drain_response(
    response: reqwest::Response,
    sink: &mut dyn EventSink,
) -> Result<ModelOutput, ProviderError> {
    let mut stream = response.bytes_stream();
    let mut decoder = SseDecoder::new();
    let mut assembler = StreamAssembler::new();
    while let Some(item) = stream.next().await {
        let bytes = item.map_err(network_error)?;
        for payload in decoder.push(&bytes) {
            assembler.push(&payload, sink)?;
        }
        if let Some(err) = decoder.take_error() {
            return Err(ProviderError::Network(err));
        }
    }
    for payload in decoder.finish() {
        assembler.push(&payload, sink)?;
    }
    if let Some(err) = decoder.take_error() {
        return Err(ProviderError::Network(err));
    }
    // The terminal event is this wire's proof the exchange ended on
    // the server's own terms: the bytes running out without one is a
    // truncated stream, and standing it up as a clean stop would
    // commit the half answer. The retry ladder sees a retryable
    // network failure and re-issues instead.
    if !assembler.was_completed() {
        return Err(ProviderError::Network(
            "the responses stream ended without its terminal event".to_owned(),
        ));
    }
    Ok(assembler.finish())
}

#[async_trait]
impl ModelListing for ChatGptProvider {
    /// The plan's visible chat models (`GET {api}/models`), normalized
    /// by [`normalize_models`]. A 401 refreshes the token and retries
    /// once, the same recovery a turn gets.
    async fn list_models(&self) -> Result<Vec<ModelCard>, ProviderError> {
        let access = self.token(false).await?;
        let mut response = self.get_models(&access).await?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED && self.can_refresh().await {
            let access = self.token(true).await?;
            response = self.get_models(&access).await?;
        }
        let status = response.status();
        if !status.is_success() {
            let headers = response.headers().clone();
            let text = response.text().await.unwrap_or_default();
            return Err(response_error(status, &headers, &text));
        }
        let page: Value = response.json().await.map_err(|err| ProviderError::Api {
            message: format!("malformed chatgpt models page: {err}"),
            status: None,
        })?;
        Ok(normalize_models(&page))
    }
}

#[async_trait]
impl ModelProvider for ChatGptProvider {
    /// # Errors
    ///
    /// Fails with [`ProviderError::Network`]/[`ProviderError::Timeout`]
    /// when the transport fails or the stream closes before its
    /// terminal event, [`ProviderError::Api`] with the HTTP
    /// status on a non-2xx response (one 401-driven refresh and retry
    /// included; a 429 that names its reset is
    /// [`ProviderError::RateLimited`] instead), and
    /// [`ProviderError::Api`] without one on a malformed
    /// stream event, a mid-stream error, or a failed response.
    async fn complete(
        &self,
        req: ModelRequest,
        sink: &mut dyn EventSink,
    ) -> Result<ModelOutput, ProviderError> {
        let req = req.normalized();
        let mut body = request_body(&req);
        body.prompt_cache_key = Some(self.prompt_cache_key.clone());
        let access = self.token(false).await?;
        let mut response = self.post(&access, &body).await?;

        // A 401 mid-turn means the access token died between the margin
        // check and the call, so it forces one refresh and retry. A second
        // failure is the server's answer, not a refresh problem.
        if response.status() == reqwest::StatusCode::UNAUTHORIZED && self.can_refresh().await {
            let access = self.token(true).await?;
            response = self.post(&access, &body).await?;
        }

        let status = response.status();
        if !status.is_success() {
            let headers = response.headers().clone();
            let text = response.text().await.unwrap_or_default();
            return Err(response_error(status, &headers, &text));
        }
        drain_response(response, sink).await
    }
}

/// Maps a non-2xx body onto [`ProviderError::Api`], keeping the
/// OpenAI error shape's `error.message` (or a plain `detail`/`message`)
/// and carrying the HTTP status structurally for
/// [`ProviderError::is_retryable`].
fn api_error(status: reqwest::StatusCode, raw: &str) -> ProviderError {
    ProviderError::Api {
        message: format!(
            "chatgpt api error (HTTP {}): {}",
            status.as_u16(),
            error_message(raw)
        ),
        status: Some(status.as_u16()),
    }
}

/// Maps a non-2xx response onto [`ProviderError`]: [`api_error`], except
/// a 429 that names its reset becomes [`ProviderError::RateLimited`],
/// so the retry ladder can wait out a per-minute window instead of
/// failing the turn.
fn response_error(
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
    raw: &str,
) -> ProviderError {
    let err = api_error(status, raw);
    if status != reqwest::StatusCode::TOO_MANY_REQUESTS {
        return err;
    }
    match rate_limit_wait(headers) {
        Some(retry_after) => ProviderError::RateLimited {
            message: err.to_string(),
            retry_after,
        },
        None => err,
    }
}

/// The wait a 429 names, read from the most precise header first:
/// `retry-after-ms`, then `retry-after` in seconds (an HTTP date is
/// not read), the same sources and order the openai-compatible
/// adapter reads. No wait named means the plain api error stands: a
/// rate limit that cannot be metered is not one to sleep on.
fn rate_limit_wait(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    if let Some(ms) = header("retry-after-ms").and_then(|v| v.trim().parse::<f64>().ok()) {
        return seconds(ms / 1000.0);
    }
    header("retry-after")
        .and_then(|v| v.trim().parse::<f64>().ok())
        .and_then(seconds)
}

/// A non-negative, finite number of seconds as a [`Duration`], the same
/// safety the sibling adapters apply: a negative or absurd value reads
/// as no wait.
fn seconds(secs: f64) -> Option<Duration> {
    Duration::try_from_secs_f64(secs).ok()
}

/// The message an error body carries, in the shapes this backend and
/// its OAuth endpoints use; the raw body when none is recognizable.
fn error_message(raw: &str) -> String {
    let fallback = raw.trim();
    let Ok(value) = serde_json::from_str::<Value>(fallback) else {
        return if fallback.is_empty() {
            "empty error body".to_owned()
        } else {
            shorten_error(fallback)
        };
    };
    let message = value
        .pointer("/error/message")
        .and_then(Value::as_str)
        .or_else(|| value.get("error").and_then(Value::as_str))
        .or_else(|| value.get("detail").and_then(Value::as_str))
        .or_else(|| value.get("message").and_then(Value::as_str))
        .filter(|message| !message.is_empty())
        .unwrap_or(fallback);
    shorten_error(message)
}

/// Keeps an error short enough to render: an HTML error page from an
/// edge proxy would otherwise fill the screen.
fn shorten_error(message: &str) -> String {
    const MAX_CHARS: usize = 512;
    if message.chars().count() <= MAX_CHARS {
        return message.to_owned();
    }
    let mut shortened: String = message.chars().take(MAX_CHARS).collect();
    shortened.push_str("...");
    shortened
}

/// Maps a credential-store failure onto [`ProviderError`].
fn store_error(err: String) -> ProviderError {
    ProviderError::Api {
        message: format!("ChatGPT credential store: {err}"),
        status: None,
    }
}

/// Maps a transport failure onto [`ProviderError`]; reqwest errors
/// cannot be carried in [`ProviderError`] directly (it is `Clone + Eq`).
fn network_error(err: reqwest::Error) -> ProviderError {
    if err.is_timeout() {
        ProviderError::Timeout
    } else {
        ProviderError::Network(err.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::login::DEFAULT_ISSUER;

    #[test]
    fn error_bodies_map_their_message_in_every_shape() {
        assert_eq!(
            error_message(r#"{"error":{"message":"quota exhausted"}}"#),
            "quota exhausted"
        );
        assert_eq!(
            error_message(r#"{"detail":"Unauthorized"}"#),
            "Unauthorized"
        );
        assert_eq!(
            error_message(r#"{"error":"invalid_grant"}"#),
            "invalid_grant"
        );
        assert_eq!(error_message("plain text"), "plain text");
        assert_eq!(error_message(""), "empty error body");
    }

    #[test]
    fn debug_prints_neither_the_access_nor_the_refresh_token() {
        let provider = ChatGptProvider::new(
            ChatGptCredential {
                access_token: "access-secret".into(),
                refresh_token: Some("refresh-secret".into()),
                ..ChatGptCredential::default()
            }
            .to_json(),
        );
        let printed = format!("{provider:?}");
        assert!(!printed.contains("access-secret"), "{printed}");
        assert!(!printed.contains("refresh-secret"), "{printed}");
        assert!(printed.contains("<redacted>"), "{printed}");
        assert!(printed.contains(DEFAULT_API_BASE), "{printed}");
    }

    #[test]
    fn the_default_issuer_token_url_is_the_one_refreshes_use() {
        assert_eq!(
            DEFAULT_TOKEN_URL,
            format!("{DEFAULT_ISSUER}/api/accounts/oauth/token")
        );
    }
}

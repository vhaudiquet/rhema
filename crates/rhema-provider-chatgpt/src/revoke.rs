//! Revoking a ChatGPT sign-in's renewable session.
//!
//! Signing out posts the saved refresh token, the `refresh_token` hint,
//! and the issued client id to the issuer's `revocation_endpoint`. The
//! endpoint is read from `{issuer}/.well-known/openid-configuration`
//! rather than assumed. A network failure or `5xx` retries with
//! exponential backoff; a `4xx` and a malformed answer stop at once.
//! The request never carries a token in a URL.

use std::time::Duration;

use reqwest::Url;
use serde::Deserialize;

use crate::credential::ChatGptCredential;
use crate::login::DEFAULT_ISSUER;

/// Attempts made before giving up on a revocable session: the initial
/// request and four retries, with backoff from 250ms to 4s.
const ATTEMPTS: u32 = 5;

/// The first retry delay; each later retry doubles it.
const RETRY_BASE: Duration = Duration::from_millis(250);

/// A bounded HTTP call for discovery and revocation.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

/// Revokes the renewable session recorded by a ChatGPT credential.
#[derive(Debug)]
pub struct ChatGptRevocation {
    http: reqwest::Client,
    attempts: u32,
    retry_delay: Duration,
}

impl ChatGptRevocation {
    /// A revoker using the shared bounded HTTP client.
    pub fn new() -> Self {
        Self {
            http: rhema_provider::http::client_builder()
                .user_agent(format!("rhema/{}", env!("CARGO_PKG_VERSION")))
                .build()
                .expect("the shared client builder is valid"),
            attempts: ATTEMPTS,
            retry_delay: RETRY_BASE,
        }
    }

    /// Shortens the exponential backoff. A test seam: production code
    /// never calls this.
    pub fn with_retry_delay(mut self, delay: Duration) -> Self {
        self.retry_delay = delay;
        self
    }

    /// Revokes `credential`'s renewable session. A credential without a
    /// refresh token has no renewable session, so the call succeeds
    /// without a request.
    ///
    /// # Errors
    ///
    /// Names the failed step after the retries are spent, or at once
    /// on a `4xx` or malformed discovery document. The token itself is
    /// never included in the message.
    pub async fn revoke(&self, credential: &ChatGptCredential) -> Result<(), String> {
        let Some(refresh_token) = credential.refresh_token.as_deref() else {
            return Ok(());
        };
        let Some(client_id) = credential.client_id.as_deref() else {
            return Err("the credential carries no issued client id".to_owned());
        };
        let issuer = credential
            .issuer
            .as_deref()
            .unwrap_or(DEFAULT_ISSUER)
            .trim_end_matches('/');
        let discovery_url = format!("{issuer}/.well-known/openid-configuration");
        let endpoint = self.discover(&discovery_url).await?;
        for attempt in 0..self.attempts {
            match self
                .revoke_attempt(&endpoint, refresh_token, client_id)
                .await
            {
                Ok(()) => return Ok(()),
                Err(AttemptError::Permanent(message)) => return Err(message),
                Err(AttemptError::Retryable(message)) if attempt + 1 == self.attempts => {
                    return Err(message);
                }
                Err(AttemptError::Retryable(_)) => {
                    self.backoff(attempt).await;
                }
            }
        }
        unreachable!("the loop returns on its last attempt")
    }

    /// Reads the revocation endpoint, retrying discovery network
    /// failures and `5xx` answers.
    async fn discover(&self, discovery_url: &str) -> Result<String, String> {
        for attempt in 0..self.attempts {
            let discovery = self
                .http
                .get(discovery_url)
                .header(reqwest::header::ACCEPT, "application/json")
                .timeout(REQUEST_TIMEOUT)
                .send()
                .await
                .map_err(|err| AttemptError::Retryable(format!("discovery failed: {err}")));
            let result = match discovery {
                Ok(response) => {
                    let status = response.status();
                    let text = response.text().await.unwrap_or_default();
                    if !status.is_success() {
                        let message = format!("discovery returned HTTP {}", status.as_u16());
                        Err(if status.is_server_error() {
                            AttemptError::Retryable(message)
                        } else {
                            AttemptError::Permanent(message)
                        })
                    } else {
                        match serde_json::from_str::<Discovery>(&text) {
                            Ok(document) => document
                                .revocation_endpoint
                                .filter(|endpoint| Url::parse(endpoint).is_ok())
                                .ok_or_else(|| {
                                    AttemptError::Permanent(
                                        "discovery names no valid revocation endpoint".to_owned(),
                                    )
                                }),
                            Err(err) => Err(AttemptError::Permanent(format!(
                                "malformed discovery document: {err}"
                            ))),
                        }
                    }
                }
                Err(err) => Err(err),
            };
            match result {
                Ok(endpoint) => return Ok(endpoint),
                Err(AttemptError::Permanent(message)) => return Err(message),
                Err(AttemptError::Retryable(message)) if attempt + 1 == self.attempts => {
                    return Err(message);
                }
                Err(AttemptError::Retryable(_)) => self.backoff(attempt).await,
            }
        }
        unreachable!("the loop returns on its last attempt")
    }

    /// One revocation POST. Only a `2xx` confirms the session ended.
    async fn revoke_attempt(
        &self,
        endpoint: &str,
        refresh_token: &str,
        client_id: &str,
    ) -> Result<(), AttemptError> {
        let response = self
            .http
            .post(endpoint)
            .header(reqwest::header::ACCEPT, "application/json")
            .form(&[
                ("token", refresh_token),
                ("token_type_hint", "refresh_token"),
                ("client_id", client_id),
            ])
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .map_err(|err| AttemptError::Retryable(format!("revocation failed: {err}")))?;
        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        let message = format!("revocation returned HTTP {}", status.as_u16());
        Err(if status.is_server_error() {
            AttemptError::Retryable(message)
        } else {
            AttemptError::Permanent(message)
        })
    }

    /// Waits before retry number `attempt + 1`.
    async fn backoff(&self, attempt: u32) {
        let delay = self
            .retry_delay
            .saturating_mul(1u32.checked_shl(attempt).unwrap_or(u32::MAX));
        tokio::time::sleep(delay).await;
    }
}

impl Default for ChatGptRevocation {
    fn default() -> Self {
        Self::new()
    }
}

/// The fields the issuer's discovery document must carry for this
/// flow.
#[derive(Debug, Deserialize)]
struct Discovery {
    /// The endpoint that accepts a refresh token revocation.
    #[serde(default)]
    revocation_endpoint: Option<String>,
}

/// Whether an attempt may be retried.
#[derive(Debug)]
enum AttemptError {
    /// A network failure or `5xx`, retried while attempts remain.
    Retryable(String),
    /// A `4xx` or malformed answer.
    Permanent(String),
}

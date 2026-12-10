//! The model seam: the only boundary to a provider.
//!
//! Transport, auth, retries, and provider wire formats all live behind this
//! trait (future `rhema-provider-*` crates). The engine only ever sees
//! [`ModelRequest`] in and [`ModelOutput`] plus streamed
//! [`Event`](crate::Event)s out.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use crate::event::EventSink;
use crate::output::ModelOutput;
use crate::request::ModelRequest;

/// Why a model call failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ProviderError {
    /// The provider rejected or failed the call (HTTP error, bad key, ...).
    /// The HTTP status rides structurally, not in the message text: `Some`
    /// when the adapter read one off the response, `None` for a malformed
    /// body or a mid-stream protocol error.
    #[error("provider api error: {message}")]
    Api {
        /// Human-readable description of the failure.
        message: String,
        /// The HTTP status the failure carried, when one was read.
        status: Option<u16>,
    },
    /// A 429 whose response said when to come back. Only a short wait is
    /// retryable (see [`ProviderError::is_retryable`]): a per-minute
    /// token or request window clears in seconds, a usage quota does
    /// not.
    #[error("provider rate limited: {message}")]
    RateLimited {
        /// Human-readable description of the failure.
        message: String,
        /// How long the provider asked the caller to wait.
        retry_after: Duration,
    },
    /// The transport failed before an HTTP status was readable: a connect
    /// failure, a reset, a DNS miss.
    #[error("network error: {0}")]
    Network(String),
    /// The request is malformed before it reaches the wire.
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    /// The call did not finish in time.
    #[error("provider request timed out")]
    Timeout,
    /// A scripted provider (the `mock` feature) had no reply left for
    /// the call.
    #[error("mock provider script exhausted")]
    Exhausted,
    /// Anything else.
    #[error("{0}")]
    Other(String),
}

/// A provider refusing a call for its own capacity: the account, the
/// key, or the endpoint had no room for one more request right now.
///
/// Distinct from [`ProviderError::is_retryable`], which asks whether
/// re-issuing the request could work at all. A capacity wall answers
/// yes eventually, but not necessarily inside a turn's ladder, which is
/// why a background runner meets this class with a backoff of its own
/// and the step keeps its work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapacityRefusal {
    /// How long the provider asked the caller to wait, when it said so.
    /// `None` leaves the backoff to the caller.
    pub retry_after: Option<Duration>,
}

impl ProviderError {
    /// Whether re-issuing the same request could succeed: a transport
    /// timeout, a network failure, or a server-side status worth asking
    /// again (408 request timeout, any 5xx), read from the status the
    /// adapter carries on [`ProviderError::Api`], never from the message
    /// text. An `Api` without a status is a malformed body or a
    /// mid-stream protocol error, and the other variants are request
    /// defects: none of those a retry fixes.
    ///
    /// A bare 429 is deliberately absent: its wall is a quota window,
    /// not a hiccup, and the retry ladder waits seconds, a 5-hour usage
    /// limit does not clear inside it, so the retries only burn turns
    /// and tokens. The caller sees the error at once (with the
    /// provider's own reset time, where the adapter could read one) and
    /// decides when to come back (a background job reads the same wall
    /// through [`Self::capacity`] and waits it out). The exception is a
    /// [`ProviderError::RateLimited`] whose wait is at most
    /// [`MAX_RATE_LIMIT_WAIT`]: the per-minute windows OpenAI-style
    /// servers enforce, which clear before a retry would be wasted.
    pub fn is_retryable(&self) -> bool {
        match self {
            ProviderError::Timeout | ProviderError::Network(_) => true,
            ProviderError::RateLimited { retry_after, .. } => *retry_after <= MAX_RATE_LIMIT_WAIT,
            ProviderError::Api {
                status: Some(status),
                ..
            } => matches!(status, 408 | 500..=599),
            ProviderError::Api { status: None, .. }
            | ProviderError::InvalidRequest(_)
            | ProviderError::Exhausted
            | ProviderError::Other(_) => false,
        }
    }

    /// The capacity wall this error reports, when it reports one. A
    /// bare 429 fails [`is_retryable`](Self::is_retryable) because a
    /// turn cannot outwait a quota window; a caller that can wait, a
    /// background job, reads the same wall here and backs off instead
    /// of dying.
    ///
    /// Read from structure where the wire carries any: a rate limit, or
    /// a 429, 503, or 529 status. Some gateways report a concurrency
    /// ceiling under another status (a 400 or 403 naming the limit in
    /// its body), so a 4xx or a status-less body naming the wall in its
    /// own words counts too. That word list is narrow on purpose: a
    /// hard quota, "exceeded your current quota", is not a wall a wait
    /// clears, and it stays outside this class.
    pub fn capacity(&self) -> Option<CapacityRefusal> {
        let refused = match self {
            ProviderError::RateLimited { .. } => true,
            ProviderError::Api { message, .. } if names_spent_plan(message) => false,
            ProviderError::Api {
                status: Some(429 | 503 | 529),
                ..
            } => true,
            ProviderError::Api { status, message } => {
                status.is_none_or(|status| (400..500).contains(&status)) && names_capacity(message)
            }
            _ => false,
        };
        refused.then_some(CapacityRefusal {
            retry_after: match self {
                ProviderError::RateLimited { retry_after, .. } => Some(*retry_after),
                _ => None,
            },
        })
    }
}

/// The words a gateway uses when it reports no room for another request
/// under a status that does not say so. Matching is case-insensitive on
/// the lowercased message.
fn names_capacity(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    const PHRASES: &[&str] = &[
        "concurrency",
        "concurrent request",
        "too many requests",
        "rate limit",
        "rate-limit",
        "overloaded",
        "at capacity",
    ];
    PHRASES.iter().any(|phrase| message.contains(phrase))
}

/// The words a gateway uses when the wall is a spent plan rather than a
/// busy endpoint: no wait inside a turn clears it, so it stays outside
/// the capacity class even under a 429.
fn names_spent_plan(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    const PHRASES: &[&str] = &[
        "insufficient_quota",
        "exceeded your current quota",
        "billing hard limit",
        "credit balance is too low",
        "insufficient credits",
    ];
    PHRASES.iter().any(|phrase| message.contains(phrase))
}

/// The longest provider-requested wait a rate limit may ask for and
/// still count as retryable: a minute's window plus slack. Anything
/// longer is a quota, surfaced at once.
pub const MAX_RATE_LIMIT_WAIT: Duration = Duration::from_secs(90);

/// A model backend: assembles [`ModelOutput`] from one exchange and streams
/// its deltas to `sink` as they arrive.
#[async_trait]
pub trait ModelProvider: Send + Sync {
    /// Stream deltas to `sink`; return the assembled final output.
    async fn complete(
        &self,
        req: ModelRequest,
        sink: &mut dyn EventSink,
    ) -> Result<ModelOutput, ProviderError>;
}

/// A shared provider is a provider: the blanket impl lets a caller
/// holding an `Arc<dyn ModelProvider>` pass it wherever an
/// `impl ModelProvider` is accepted, instead of unwrapping it first.
#[async_trait]
impl<T: ModelProvider + ?Sized> ModelProvider for Arc<T> {
    async fn complete(
        &self,
        req: ModelRequest,
        sink: &mut dyn EventSink,
    ) -> Result<ModelOutput, ProviderError> {
        (**self).complete(req, sink).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transport_and_server_failures_are_retryable() {
        assert!(ProviderError::Timeout.is_retryable());
        assert!(ProviderError::Network("connection reset".into()).is_retryable());
        for status in [408, 500, 503, 529] {
            let err = ProviderError::Api {
                message: "gemini api error: overloaded".into(),
                status: Some(status),
            };
            assert!(err.is_retryable(), "{status} retries");
        }
    }

    #[test]
    fn a_short_rate_limit_retries_and_a_long_one_does_not() {
        let short = ProviderError::RateLimited {
            message: "tokens per min".into(),
            retry_after: Duration::from_secs(2),
        };
        assert!(short.is_retryable());
        let long = ProviderError::RateLimited {
            message: "daily quota".into(),
            retry_after: Duration::from_secs(3600),
        };
        assert!(!long.is_retryable());
    }

    #[test]
    fn a_rate_limit_fails_fast() {
        // A quota wall outlives the retry ladder: a 5-hour usage limit
        // does not clear inside a two-second backoff, so the retries
        // would only burn turns and tokens. The caller decides when to
        // come back.
        let err = ProviderError::Api {
            message: "anthropic api error (HTTP 429): rate_limit_error".into(),
            status: Some(429),
        };
        assert!(!err.is_retryable(), "429 does not retry");
    }

    #[test]
    fn a_capacity_wall_is_its_own_class() {
        // A rate limit names the class and, when the wire carried one,
        // the wait.
        let limited = ProviderError::RateLimited {
            message: "tokens per min".into(),
            retry_after: Duration::from_secs(2),
        };
        assert_eq!(
            limited.capacity(),
            Some(CapacityRefusal {
                retry_after: Some(Duration::from_secs(2)),
            })
        );
        // A bare 429 is a capacity wall that named no wait and that
        // `is_retryable` still refuses: the step fails fast, a
        // background runner backs off.
        let bare = ProviderError::Api {
            message: "anthropic api error (HTTP 429): rate_limit_error".into(),
            status: Some(429),
        };
        assert_eq!(bare.capacity(), Some(CapacityRefusal { retry_after: None }));
        assert!(!bare.is_retryable(), "the two questions differ");
        for status in [503, 529] {
            let err = ProviderError::Api {
                message: "overloaded".into(),
                status: Some(status),
            };
            assert!(err.capacity().is_some(), "{status} is capacity");
        }
    }

    #[test]
    fn a_gateway_reacts_to_the_words_its_status_hides() {
        // The same wall under a status that does not announce it.
        for message in [
            "openai-compatible api error (HTTP 400): concurrency limit exceeded",
            "zai api error: too many concurrent requests",
            "provider says the model is at capacity",
            "rate limit reached for requests",
        ] {
            let err = ProviderError::Api {
                message: message.into(),
                status: None,
            };
            assert!(err.capacity().is_some(), "{message} is capacity");
        }
        // A hard quota is not a wall a wait clears, even under the 429
        // OpenAI answers it with.
        for message in [
            "openai api error (HTTP 429): exceeded your current quota, please check your plan",
            "openai api error: insufficient_quota",
            "openai-compatible api error: billing hard limit reached",
        ] {
            let err = ProviderError::Api {
                message: message.into(),
                status: Some(429),
            };
            assert!(err.capacity().is_none(), "{message} is a spent plan");
        }
        // Structure wins over words: a 5xx naming something rate-limit
        // shaped is not in the class unless its status is one of the
        // overloads, and a network failure never is.
        for message in ["internal error: rate limit bookkeeping failed", "bad key"] {
            let err = ProviderError::Api {
                message: message.into(),
                status: Some(500),
            };
            assert!(err.capacity().is_none(), "{message}");
        }
        assert!(
            ProviderError::Api {
                message: "internal error: rate limit bookkeeping failed".into(),
                status: Some(500),
            }
            .capacity()
            .is_none()
        );
        assert!(
            ProviderError::Network("dead link".into())
                .capacity()
                .is_none()
        );
        assert!(ProviderError::Timeout.capacity().is_none());
    }

    #[test]
    fn request_and_policy_failures_are_not() {
        assert!(!ProviderError::InvalidRequest("no model".into()).is_retryable());
        // Client errors repeat identically; a retry only pays for them.
        for status in [400, 401, 403, 404] {
            let err = ProviderError::Api {
                message: "openai-compatible api error: bad key".into(),
                status: Some(status),
            };
            assert!(!err.is_retryable(), "{status} does not retry");
        }
        // No status carried: a malformed body or a mid-stream protocol
        // error, classified honestly as not retryable.
        assert!(
            !ProviderError::Api {
                message: "malformed SSE chunk: expected `id`".into(),
                status: None,
            }
            .is_retryable()
        );
        assert!(!ProviderError::Exhausted.is_retryable());
        assert!(!ProviderError::Other("wire shape changed".into()).is_retryable());
    }
}

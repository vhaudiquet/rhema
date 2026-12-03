//! The failure classes every adapter reports, and the one check that
//! keeps a batch usable.

use crate::id::ModelId;

/// Why an embedding call failed. One enum for every dialect: the
/// adapter maps its vendor's status and body onto these, and the
/// caller decides whether to retry, fall back, or surface it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum EmbedError {
    /// No backend is configured, or the configured one is off.
    #[error("embeddings are not configured")]
    Unconfigured,
    /// The key or plan was refused: 401 or 403 from the vendor.
    #[error("the key or plan was refused")]
    Auth,
    /// The vendor throttled the call: 429.
    #[error("rate limited")]
    RateLimited,
    /// Any other non-2xx status, with the body's head for context.
    #[error("HTTP {status}: {body}")]
    Http {
        /// The status code the vendor returned.
        status: u16,
        /// The first bytes of the body, whitespace-trimmed, newlines
        /// dropped: context, never a whole error page.
        body: String,
    },
    /// The call's budget blew before the vendor answered.
    #[error("timed out")]
    Timeout,
    /// The request never reached a status: DNS, connect, reset.
    #[error("transport: {0}")]
    Transport(String),
    /// The response was not the documented shape.
    #[error("unexpected response: {0}")]
    Parse(String),
    /// The vendor answered a different number of vectors than asked.
    #[error("asked for {asked} vectors, got {returned}")]
    Count {
        /// How many inputs the batch held.
        asked: usize,
        /// How many vectors came back.
        returned: usize,
    },
    /// One vector's length is not the model id's `dim`.
    #[error("expected {expected} dimensions, got {got}")]
    Dim {
        /// The length the model id declares.
        expected: usize,
        /// The length this vector actually has.
        got: usize,
    },
    /// A vector holds NaN or infinity, which cannot be normalized or
    /// compared, so it never reaches an index.
    #[error("a vector contains a non-finite value")]
    NonFinite,
}

impl EmbedError {
    /// Maps a vendor status to its class, the one mapping every
    /// adapter repeats. `body_head` is the response body's head; the
    /// helper keeps one line of it so an HTML error page stays one
    /// line.
    pub fn from_status(status: u16, body_head: &str) -> Self {
        let one_line: String = body_head
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .chars()
            .take(200)
            .collect();
        match status {
            401 | 403 => Self::Auth,
            429 => Self::RateLimited,
            _ => Self::Http {
                status,
                body: one_line,
            },
        }
    }

    /// Checks a batch against the model id it was asked for: one
    /// vector per input, each of `id.dim` finite values. Adapters call
    /// this before returning, so a malformed response is a typed error
    /// here rather than a corrupt index later.
    pub fn check_batch(id: &ModelId, asked: usize, vectors: &[Vec<f32>]) -> Result<(), EmbedError> {
        if vectors.len() != asked {
            return Err(Self::Count {
                asked,
                returned: vectors.len(),
            });
        }
        for vector in vectors {
            if vector.len() != id.dim {
                return Err(Self::Dim {
                    expected: id.dim,
                    got: vector.len(),
                });
            }
            if vector.iter().any(|value| !value.is_finite()) {
                return Err(Self::NonFinite);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id() -> ModelId {
        ModelId::new("mock", "mock-hash", 3, "1")
    }

    #[test]
    fn a_short_batch_is_a_count_error() {
        let error = EmbedError::check_batch(&id(), 2, &[vec![0.0; 3]]).unwrap_err();
        assert_eq!(
            error,
            EmbedError::Count {
                asked: 2,
                returned: 1
            }
        );
    }

    #[test]
    fn a_short_vector_is_a_dim_error() {
        let error = EmbedError::check_batch(&id(), 1, &[vec![0.0; 2]]).unwrap_err();
        assert_eq!(
            error,
            EmbedError::Dim {
                expected: 3,
                got: 2
            }
        );
    }

    #[test]
    fn a_non_finite_value_never_reaches_an_index() {
        let error = EmbedError::check_batch(&id(), 1, &[vec![0.0, f32::NAN, 1.0]]).unwrap_err();
        assert_eq!(error, EmbedError::NonFinite);
    }

    #[test]
    fn a_good_batch_passes() {
        assert_eq!(
            EmbedError::check_batch(&id(), 1, &[vec![1.0, 0.0, -1.0]]),
            Ok(())
        );
    }

    #[test]
    fn statuses_map_to_classes() {
        assert_eq!(EmbedError::from_status(401, ""), EmbedError::Auth);
        assert_eq!(EmbedError::from_status(403, ""), EmbedError::Auth);
        assert_eq!(EmbedError::from_status(429, ""), EmbedError::RateLimited);
        assert_eq!(
            EmbedError::from_status(500, "boom\nstack trace"),
            EmbedError::Http {
                status: 500,
                body: "boom".to_owned()
            }
        );
    }
}

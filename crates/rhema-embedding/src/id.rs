//! What a vector was made with.

use serde::{Deserialize, Serialize};

/// The identity of one embedding model and one configuration of it.
///
/// Vectors from two ids are not comparable, so every index, cache, and
/// stored vector is keyed by this. `provider`, `model`, and `dim`
/// describe the model; `revision` covers the config fields that change
/// the output without changing the name, such as a query prefix, a
/// `dimensions` parameter, or a pooling change. A config edit makes a
/// new id and therefore a new index, instead of mixing incompatible
/// vectors in one file.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ModelId {
    /// The backend instance kind that served the model, for example
    /// `openai`.
    pub provider: String,
    /// The model name as the API spells it, for example `bge-m3`.
    pub model: String,
    /// The vector length, written by the settings test route rather
    /// than typed by hand.
    pub dim: usize,
    /// A short hash of the config fields that affect the output. The
    /// adapter computes it; nothing else needs to understand it.
    pub revision: String,
}

impl ModelId {
    /// An id from its four fields.
    pub fn new(
        provider: impl Into<String>,
        model: impl Into<String>,
        dim: usize,
        revision: impl Into<String>,
    ) -> Self {
        Self {
            provider: provider.into(),
            model: model.into(),
            dim,
            revision: revision.into(),
        }
    }

    /// The filename- and cache-safe spelling: provider, model, dim, and
    /// revision joined by dashes, with every character a filename
    /// cannot hold replaced by a dash. Stable across runs, because an
    /// index file is found by exactly this string.
    pub fn key(&self) -> String {
        format!(
            "{}-{}-{}-{}",
            slug(&self.provider),
            slug(&self.model),
            self.dim,
            slug(&self.revision)
        )
    }
}

fn slug(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_carries_every_field_and_stays_a_filename() {
        let id = ModelId::new("openai/azure", "text/embedding 3", 1536, "ab/cd");
        assert_eq!(id.key(), "openai-azure-text-embedding-3-1536-ab-cd");
        assert!(
            id.key()
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-')
        );
    }

    #[test]
    fn a_different_revision_is_a_different_key() {
        let first = ModelId::new("openai", "bge-m3", 1024, "a1");
        let second = ModelId::new("openai", "bge-m3", 1024, "b2");
        assert_ne!(first.key(), second.key());
    }
}

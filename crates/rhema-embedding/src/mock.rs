//! The deterministic provider: what the ranker's tests and a
//! frontend's offline tests drive instead of a vendor. A feature
//! (`mock`), not a dev-dependency, because consumers of this crate
//! need it in their own test graphs; production code never names it.
//!
//! The vectors are a fixed token hash, not an approximation of any
//! model: two texts that share a word are closer than two that share
//! none, which is all a ranking test needs. Hashes are FNV-1a over
//! bytes, so the same text embeds to the same vector on every platform.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;

use crate::error::EmbedError;
use crate::id::ModelId;
use crate::provider::{EmbedRole, EmbeddingProvider};

/// A provider that maps words into dimensions with a fixed hash. It
/// normalizes its vectors, records the last role it was asked for, and
/// can be told to fail every call.
pub struct MockEmbedder {
    id: ModelId,
    failure: Option<EmbedError>,
    calls: AtomicUsize,
    last_role: Mutex<Option<EmbedRole>>,
}

impl MockEmbedder {
    /// A working provider of `dim` dimensions. The model id is
    /// `mock/mock-hash/dim/1`, fixed so a test can name the index file.
    pub fn new(dim: usize) -> Self {
        Self {
            id: ModelId::new("mock", "mock-hash", dim, "1"),
            failure: None,
            calls: AtomicUsize::new(0),
            last_role: Mutex::new(None),
        }
    }

    /// A provider that fails every call with `error`, for the fallback
    /// and negative-cache tests.
    pub fn failing(dim: usize, error: EmbedError) -> Self {
        Self {
            failure: Some(error),
            ..Self::new(dim)
        }
    }

    /// How many non-empty batches this provider was asked for.
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::Relaxed)
    }

    /// The role of the last non-empty batch, `None` before the first.
    pub fn last_role(&self) -> Option<EmbedRole> {
        *self.last_role.lock().unwrap()
    }
}

#[async_trait]
impl EmbeddingProvider for MockEmbedder {
    fn id(&self) -> ModelId {
        self.id.clone()
    }

    async fn embed(&self, role: EmbedRole, batch: &[String]) -> Result<Vec<Vec<f32>>, EmbedError> {
        if batch.is_empty() {
            return Ok(Vec::new());
        }
        self.calls.fetch_add(1, Ordering::Relaxed);
        *self.last_role.lock().unwrap() = Some(role);
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        let vectors: Vec<Vec<f32>> = batch
            .iter()
            .map(|text| embed_text(&self.id, text))
            .collect();
        EmbedError::check_batch(&self.id, batch.len(), &vectors)?;
        Ok(vectors)
    }
}

/// One text's vector: each token adds a signed one to two buckets,
/// then the vector is scaled to unit length. A text with no
/// alphanumeric token is the zero vector, which the ranker refuses to
/// score.
fn embed_text(id: &ModelId, text: &str) -> Vec<f32> {
    let mut vector = vec![0.0f32; id.dim];
    if id.dim == 0 {
        return vector;
    }
    let lowered = text.to_lowercase();
    for token in lowered
        .split(|c: char| !c.is_alphanumeric())
        .filter(|token| !token.is_empty())
    {
        let hash = fnv1a(token.as_bytes());
        let first = (hash % id.dim as u64) as usize;
        let second = ((hash >> 32) % id.dim as u64) as usize;
        let sign = if (hash >> 63) & 1 == 0 { 1.0 } else { -1.0 };
        vector[first] += sign;
        if second != first {
            vector[second] -= sign;
        }
    }
    let norm = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
    if norm > 0.0 {
        for value in &mut vector {
            *value /= norm;
        }
    }
    vector
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cosine(a: &[f32], b: &[f32]) -> f32 {
        a.iter().zip(b).map(|(x, y)| x * y).sum()
    }

    #[tokio::test]
    async fn the_same_text_embeds_the_same_way() {
        let provider = MockEmbedder::new(64);
        let batch = vec!["the house in Toulouse".to_owned()];
        let first = provider.embed(EmbedRole::Document, &batch).await.unwrap();
        let second = provider.embed(EmbedRole::Document, &batch).await.unwrap();
        assert_eq!(first, second);
    }

    #[tokio::test]
    async fn shared_words_are_closer_than_none() {
        let provider = MockEmbedder::new(256);
        let batch = vec![
            "already bought the house in Toulouse".to_owned(),
            "did he buy the house yet".to_owned(),
            "the git account pushes to github".to_owned(),
        ];
        let vectors = provider.embed(EmbedRole::Document, &batch).await.unwrap();
        let overlapping = cosine(&vectors[0], &vectors[1]);
        let unrelated = cosine(&vectors[0], &vectors[2]);
        assert!(overlapping > 0.0, "the shared word must count");
        assert!(overlapping > unrelated, "{overlapping} > {unrelated}");
    }

    #[tokio::test]
    async fn the_role_reaches_the_provider() {
        let provider = MockEmbedder::new(8);
        provider
            .embed(EmbedRole::Query, &["apartment".to_owned()])
            .await
            .unwrap();
        assert_eq!(provider.last_role(), Some(EmbedRole::Query));
    }

    #[tokio::test]
    async fn an_empty_batch_costs_nothing() {
        let provider = MockEmbedder::new(8);
        let vectors = provider.embed(EmbedRole::Query, &[]).await.unwrap();
        assert!(vectors.is_empty());
        assert_eq!(provider.calls(), 0);
        assert_eq!(provider.last_role(), None);
    }

    #[tokio::test]
    async fn a_failing_provider_reports_its_class() {
        let provider = MockEmbedder::failing(8, EmbedError::Timeout);
        let error = provider
            .embed(EmbedRole::Query, &["apartment".to_owned()])
            .await
            .unwrap_err();
        assert_eq!(error, EmbedError::Timeout);
        assert_eq!(provider.calls(), 1, "the attempt still counted");
    }
}

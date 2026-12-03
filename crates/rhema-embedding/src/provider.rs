//! The seam: one model, one role, one batch.

use async_trait::async_trait;

use crate::error::EmbedError;
use crate::id::ModelId;

/// Which side of a retrieval pair a text belongs to.
///
/// Retrieval models are trained with different instructions for each
/// side: Cohere wants `search_query` or `search_document`, Gemini wants
/// `RETRIEVAL_QUERY` or `RETRIEVAL_DOCUMENT`, and a local e5 or nomic
/// config prefixes `query: ` or `passage: `. An OpenAI-shaped server
/// ignores the role, but the trait carries it so the other dialects
/// can be implemented without guessing, and so a local model is used
/// the way it was trained.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum EmbedRole {
    /// A search text: a memory query, a question.
    Query,
    /// A stored text: a memory record, a document.
    #[default]
    Document,
}

impl EmbedRole {
    /// The spelling an adapter or a log line uses.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Query => "query",
            Self::Document => "document",
        }
    }
}

/// One embedding backend behind one method. The semantic ranker holds
/// `Arc<dyn EmbeddingProvider>`; the warm job and the settings test
/// route call it directly.
///
/// The trait is async because every network seam in this tree is. The
/// bridge back into a synchronous search lives in the ranker, which
/// imposes its own deadline.
#[async_trait]
pub trait EmbeddingProvider: Send + Sync {
    /// The model and configuration that produced every vector this
    /// provider returns.
    fn id(&self) -> ModelId;

    /// Embeds `batch`, one vector per input in order, each `id().dim`
    /// values. An empty batch is `Ok(vec![])` and costs no call.
    ///
    /// Every failure is one of [`EmbedError`]'s classes. Implementations
    /// call [`EmbedError::check_batch`] before returning, so a vendor
    /// that answers the wrong count or a truncated vector is a typed
    /// error, not a corrupt index.
    async fn embed(&self, role: EmbedRole, batch: &[String]) -> Result<Vec<Vec<f32>>, EmbedError>;
}

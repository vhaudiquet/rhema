//! What opening or writing an index can fail with.

use std::io;

/// An index failure. Ranking never returns one: a search falls back to
/// the keyword ranker and says so, while opening and warming surface
/// these to the settings card.
#[derive(Debug, thiserror::Error)]
pub enum SemanticError {
    /// The index file could not be read or written.
    #[error("the index: {0}")]
    Io(#[from] io::Error),
    /// A vector's length is not the model id's `dim`.
    #[error("expected {expected} dimensions, got {got}")]
    Dim {
        /// The length the model id declares.
        expected: usize,
        /// The length the vector actually has.
        got: usize,
    },
    /// The record store failed during [`crate::SemanticRanker::refresh`].
    #[error("the store: {0}")]
    Memory(#[from] rhema_memory::MemoryError),
    /// The provider failed during [`crate::SemanticRanker::warm_once`].
    #[error(transparent)]
    Embed(#[from] rhema_embedding::EmbedError),
}

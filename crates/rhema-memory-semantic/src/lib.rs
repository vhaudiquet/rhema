//! `rhema-memory-semantic`, recall by meaning instead of by shared
//! words: a vector index beside the memory records, a
//! [`rhema_memory::Ranker`] implementation over it, and the one bridge
//! between a synchronous search and an asynchronous provider.
//!
//! Composition is one line: `FileMemoryStore::with_ranker(Box::new(
//! Arc::clone(&ranker)))`. Visibility and validity stay the store's;
//! this crate only changes the score. See `specs/rhema-embedding.md`.
//!
//! Layout:
//! - [`SemanticRanker`]: the policy, `Ranker` over a store
//! - [`SemanticConfig`]: the query budget, the failure cooldown, the
//!   query cache size
//! - [`IndexStatus`]: how much of the index is current
//! - `embed_text`: what gets embedded for a record
//! - `index`: the sidecar file
//! - `bridge`: the query thread
//! - `cache`: query vectors and the last failure

#![forbid(unsafe_code)]

mod bridge;
mod cache;
mod error;
mod index;
mod ranker;

pub use error::SemanticError;
pub use ranker::{IndexStatus, SemanticConfig, SemanticRanker, embed_text};

/// blake3 of the text an entry was made from.
pub(crate) fn hash_text(text: &str) -> [u8; 32] {
    *blake3::hash(text.as_bytes()).as_bytes()
}

/// The query cache key: the first eight bytes of the text's hash.
pub(crate) fn hash_key(text: &str) -> u64 {
    let hash = blake3::hash(text.as_bytes());
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&hash.as_bytes()[..8]);
    u64::from_le_bytes(bytes)
}

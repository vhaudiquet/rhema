//! `rhema-embedding`, vectors as a provider family: the trait every
//! adapter implements, the model identity that keys an index, the
//! role a text is embedded in, and the failure classes.
//!
//! No HTTP, no credentials, and no memory types live here. An adapter
//! crate depends on this and on nothing else of ours; the semantic
//! ranker depends on this and on `rhema-memory`, never on an adapter.
//! See `specs/rhema-embedding.md`.
//!
//! Layout:
//! - [`id`]: [`ModelId`], the provider/model/dim/revision tuple
//! - [`error`]: [`EmbedError`] and the batch check
//! - [`provider`]: [`EmbedRole`] and [`EmbeddingProvider`]
//! - `mock`: [`MockEmbedder`], behind the `mock` feature

#![forbid(unsafe_code)]

pub mod error;
pub mod id;
pub mod provider;

#[cfg(feature = "mock")]
pub mod mock;

pub use error::EmbedError;
pub use id::ModelId;
#[cfg(feature = "mock")]
pub use mock::MockEmbedder;
pub use provider::{EmbedRole, EmbeddingProvider};

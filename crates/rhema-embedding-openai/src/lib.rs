//! `rhema-embedding-openai`, the OpenAI embeddings shape behind the
//! [`rhema_embedding::EmbeddingProvider`] seam.
//!
//! One adapter covers every server that answers
//! `POST {base}/embeddings` with `{model, input: [...]}`: OpenAI, the
//! opencode inference gateway, Mistral, llama.cpp, TEI, vLLM, LM Studio.
//! A dialect that differs in shape or in how it marks the query side
//! (Cohere, Gemini, Voyage) gets its own crate; this one ignores
//! [`rhema_embedding::EmbedRole`] except for the configured prefixes.
//!
//! The base URL is the versioned root the vendor documents, for
//! example `https://api.openai.com/v1`; the adapter appends
//! `/embeddings`.

#![forbid(unsafe_code)]

mod provider;
mod wire;

pub use provider::{OpenAiEmbeddings, PATH, TIMEOUT, USER_AGENT};

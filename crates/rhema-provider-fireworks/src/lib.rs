//! `rhema-provider-fireworks` adapts Fireworks.ai to rhema-core's
//! [`ModelProvider`](rhema_core::provider::ModelProvider) seam.
//!
//! Fireworks serves an OpenAI-compatible Responses API at
//! [`DEFAULT_BASE_URL`] (`POST {base}/responses`) beside the
//! chat-completions route (`POST {base}/chat/completions`). The adapter
//! defaults to Responses and [`FireworksProvider::with_api`] flips the
//! same transport onto chat completions.
//!
//! The Fireworks dialect rides the shared OpenAI-compatible core with
//! these deviations:
//! - the Responses API is the default request shape, with
//!   `store: false` so no conversation data is persisted server-side;
//! - reasoning arrives as `reasoning_content` on chat completions (or
//!   `reasoning_summary_text` deltas on Responses) and is replayed on
//!   assistant tool-call turns;
//! - `reasoning_effort` takes `low`, `medium`, `high`, or `max`; the
//!   interface's `minimal` maps to `low`;
//! - prompt caching is automatic; the conversation id rides as
//!   `prompt_cache_key` on both request shapes;
//! - the model picker lists the serverless chat models from Fireworks'
//!   control-plane catalog, with context and vision facts from the
//!   listing and prices from the shared model-facts decorator.
//!
//! Layout:
//! - [`provider`]: the transport, catalog fetch, and `ModelProvider`
//!   implementation
//! - [`wire`]: the Fireworks catalog wire shape and normalization

#![forbid(unsafe_code)]

pub mod provider;
pub mod wire;

pub use provider::{DEFAULT_BASE_URL, DEFAULT_MODEL, FIREWORKS_USER_AGENT, FireworksProvider};
pub use wire::{normalize_catalog_page, normalize_proxy_models};

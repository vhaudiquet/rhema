//! `rhema-provider-strata`, the Strata adapter for rhema-core's
//! [`ModelProvider`](rhema_core::ModelProvider) seam.
//!
//! Strata is a local model server that speaks the OpenAI-compatible
//! chat-completions API on `http://127.0.0.1:8080` by default, with an
//! optional API key in the `Authorization: Bearer` header. It sits
//! alongside the llama.cpp adapter: the same local-server shape, with
//! Strata's own metadata and reasoning dialect.
//!
//! The dialect has a few deviations the shared OpenAI-compatible core
//! carries:
//! - thinking levels ride in `reasoning_effort` (`minimal`, `low`,
//!   `medium`, `high`, `max`), which Strata accepts and maps to its
//!   model families' levels;
//! - `reasoning_content` streams as [`Event::ThinkingDelta`](rhema_core::Event::ThinkingDelta) and is
//!   replayed on assistant tool-call messages when the model wants its
//!   chain of thought back;
//! - a malformed streamed arguments payload wraps as
//!   `{"_strata_args_text": <raw>}` so the call still round-trips.
//!
//! The model listing reads Strata's `/v1/models` metadata: context under
//! `max_model_len`/`context_length`/`max_context_length`/`meta.n_ctx`,
//! the answer cap under `limit.output` or
//! `meta.llamaswap.max_output_tokens`, input modalities for vision, and
//! the load status. Image-only entries are left out of the chat picker.
//! A server whose listing has no context falls back to `/props`, the
//! same as the llama.cpp adapter.
//!
//! Layout:
//! - [`wire`]: Strata's [`Dialect`](rhema_provider_openai_compatible::Dialect),
//!   the models-page normalization, and the `/props` context lookup
//! - [`provider`]: the HTTP transport (models, props) and the
//!   [`ModelProvider`](rhema_core::ModelProvider) implementation,
//!   completing through the shared dialect core

#![forbid(unsafe_code)]

pub mod provider;
pub mod wire;

pub use provider::{DEFAULT_BASE_URL, StrataProvider};
pub use wire::{STRATA, StrataModel, context_from_props, normalize_models};

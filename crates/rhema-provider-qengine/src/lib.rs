//! `rhema-provider-qengine`, the QEngine adapter for rhema-core's
//! [`ModelProvider`](rhema_core::ModelProvider) seam.
//!
//! QEngine is a local model server for NVIDIA RTX cards that speaks the
//! OpenAI-compatible chat-completions API on `http://127.0.0.1:8080` by
//! default (port 9292 on Windows). The server checks no API key: clients
//! send any value, so the bearer header is optional and meant for a
//! proxy in front of the server.
//!
//! The dialect rides the shared OpenAI-compatible core with these
//! deviations:
//! - `reasoning_content` streams as
//!   [`Event::ThinkingDelta`](rhema_core::Event::ThinkingDelta) and is
//!   replayed on assistant tool-call turns;
//! - thinking levels ride in `reasoning_effort`; QEngine accepts
//!   `minimal`, `low`, `medium`, `high`, and `max` and maps them to its
//!   model families' levels;
//! - a malformed streamed arguments payload wraps as
//!   `{"_qengine_args_text": <raw>}` so the call still round-trips.
//!
//! The model listing reads QEngine's `/v1/models` metadata: the context
//! under `max_model_len`, input modalities for vision, and the answer
//! cap under `max_output_tokens` (null when the reply may fill the
//! context). A listing without a context falls back to `/props`, the
//! same as the llama.cpp adapter.
//!
//! Layout:
//! - [`wire`]: QEngine's [`Dialect`](rhema_provider_openai_compatible::Dialect),
//!   the models-page normalization, and the `/props` context lookup
//! - [`provider`]: the HTTP transport (models, props) and the
//!   [`ModelProvider`](rhema_core::ModelProvider) implementation,
//!   completing through the shared dialect core

#![forbid(unsafe_code)]

pub mod provider;
pub mod wire;

pub use provider::{DEFAULT_BASE_URL, QEngineProvider};
pub use wire::{QENGINE, QEngineModel, context_from_props, normalize_models};

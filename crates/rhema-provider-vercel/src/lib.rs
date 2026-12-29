//! `rhema-provider-vercel` adapts Vercel's AI Gateway to rhema-core's
//! [`ModelProvider`](rhema_core::provider::ModelProvider) seam, in the
//! two plans the gateway sells: pay-as-you-go credit and the Token
//! Pass subscription.
//!
//! AI Gateway (ai-gateway.vercel.sh) aggregates hosted models behind
//! an OpenAI-compatible chat-completions API: one streaming `POST
//! {base}/chat/completions` per exchange, the API key in the
//! `Authorization: Bearer` header, model ids spelled
//! `creator/model` (`zai/glm-5.3`). The SSE stream decodes through the
//! shared dialect core; the gateway's effort spelling is the standard
//! `reasoning_effort`. `GET {base}/models` lists the public catalog
//! with per-token pricing, context windows, modalities, and reasoning
//! controls, all mapped onto [`ModelCard`](rhema_provider::ModelCard)
//! rows; `GET {base}/credits` reports the team's remaining balance and
//! Token Pass credit.
//!
//! The two plans share one endpoint, one key, and one wire; they
//! differ in what a request draws on:
//!
//! - [`VercelProvider::new`] is the gateway itself, metered: any model
//!   the catalog lists, billed to the team's AI Gateway credit
//!   balance, the gateway free to route and fail over as it likes.
//! - [`VercelProvider::token_pass`] is the Token Pass subscription: a
//!   monthly allowance covering the featured open-weight models only.
//!   Every request pins the gateway's `token-pass` provider
//!   (`providerOptions.gateway.only`), so usage draws the pass while
//!   credit remains and fails with the gateway's own `429`/`403` when
//!   it runs out, never silently billing the credit balance behind the
//!   user's back; the listing offers the featured models only, the set
//!   the pass covers.
//!
//! Layout:
//! - [`wire`]: the gateway dialect, the catalog mapping, the featured
//!   set, and the credits parsing
//! - [`provider`]: the HTTP transport and the
//!   [`ModelProvider`](rhema_core::provider::ModelProvider)
//!   implementation

#![forbid(unsafe_code)]

pub mod provider;
pub mod wire;

pub use provider::{DEFAULT_BASE_URL, VercelProvider};
pub use wire::{FEATURED_MODELS, VERCEL, normalize_models, token_pass_pin};

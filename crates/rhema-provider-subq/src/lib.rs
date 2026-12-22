//! `rhema-provider-subq` adapts the SubQ API to rhema-core's
//! [`ModelProvider`](rhema_core::provider::ModelProvider) seam.
//!
//! SubQ's Savant model speaks the OpenAI-compatible chat-completions
//! API at [`DEFAULT_BASE_URL`]. SubQ's plans (Explorer and Adventurer)
//! add credit to the same organization balance and use the same API key
//! and endpoint as pay-as-you-go API access, so one adapter serves both
//! the API and the subscription.
//!
//! The Savant dialect has a few deviations the shared OpenAI-compatible
//! core carries:
//! - `temperature` is fixed at `1`; the adapter omits any other value;
//! - reasoning comes back as an opaque encrypted `reasoning` string,
//!   meant only to be replayed unchanged on later assistant messages.
//!   It is never shown in the transcript, and the dialect replays it
//!   under `reasoning`;
//! - only Savant models are listed: Snap is the decision model and is
//!   filtered out of the model picker.
//!
//! Layout:
//! - [`provider`]: the transport, catalog fetch, and
//!   [`ModelProvider`](rhema_core::provider::ModelProvider) implementation
//! - [`wire`]: the Savant catalog filter

#![forbid(unsafe_code)]

pub mod provider;
pub mod wire;

pub use provider::{DEFAULT_BASE_URL, SUBQ_USER_AGENT, SubQProvider};
pub use wire::{is_savant, normalize_models};

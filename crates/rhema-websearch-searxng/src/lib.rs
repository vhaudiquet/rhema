//! The SearXNG adapter: a self-hosted (or borrowed) meta-search's
//! answer to the [`WebSearchProvider`](rhema_websearch::WebSearchProvider)
//! seam.
//!
//! SearXNG has no vendor API and no key. It is a Python service that
//! queries the engines it is configured with and merges their
//! answers, so this adapter talks to one instance's JSON output
//! (`format=json`, enabled in the instance's `settings.yml`). Three
//! shapes this adapter pins (SearXNG's own docs are the source of
//! truth, `specs/rhema-websearch.md` §4):
//!
//! - the base URL is required: there is no trustworthy default
//!   public instance, and a default would point every user at
//!   someone else's rate limit.
//! - `categories=general` (or `news` for the news flag) and
//!   `language=en` keep the engines on one index and one locale.
//! - a 200 whose `results` is empty while `unresponsive_engines`
//!   names engines reads as a [`SearchError::Parse`](rhema_websearch::SearchError::Parse), not zero
//!   results: SearXNG answers 200 when Google served a captcha, and
//!   an empty success would stop the chain at a search that never
//!   ran.
//!
//! Layout: the [`wire`] types and the pure mapping (always compiled),
//! and the [`SearxngProvider`] over reqwest (feature `native`).

#![forbid(unsafe_code)]

pub mod wire;

#[cfg(feature = "native")]
pub mod provider;

#[cfg(feature = "native")]
pub use provider::{SEARCH_PATH, SearxngProvider, USER_AGENT};

pub use wire::{SearxngResponse, SearxngResult, results_from_response};

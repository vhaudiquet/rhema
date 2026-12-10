//! The provider: a SearXNG instance's JSON route over reqwest,
//! feature `native`.

use async_trait::async_trait;
use reqwest::Client;
use std::time::Duration;

use rhema_websearch::{SearchError, SearchQuery, SearchResult, WebSearchProvider};

use crate::wire::{SearxngResponse, results_from_response};

/// The search route every instance serves.
pub const SEARCH_PATH: &str = "/search";
/// The user agent the provider sends, the house spelling.
pub const USER_AGENT: &str = concat!("rhema/", env!("CARGO_PKG_VERSION"));

/// SearXNG behind the [`WebSearchProvider`] seam. SearXNG is a
/// meta-search the user hosts (or borrows): there is no vendor API and
/// no default instance, so the base URL is the constructor's argument.
/// One client per provider, built in the constructor: reqwest pools
/// connections, and the chain holds providers for the process's life.
/// No request timeout here, the chain's budgets own the clock
/// (`specs/rhema-websearch.md` §5); the client keeps only the connect
/// timeout, so a dead network fails fast instead of hanging the
/// attempt's slot.
pub struct SearxngProvider {
    base_url: String,
    api_key: Option<String>,
    http: Client,
}

impl SearxngProvider {
    /// A provider against the instance at `base_url`, keyless: a
    /// self-hosted instance usually is. Trailing slashes trimmed.
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            api_key: None,
            http: Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .user_agent(USER_AGENT)
                .build()
                .expect("a client builder with only timeouts cannot fail"),
        }
    }

    /// Authenticates with a bearer token, for an instance behind a
    /// reverse proxy that checks one. Most instances need none.
    pub fn with_api_key(mut self, api_key: impl Into<String>) -> Self {
        self.api_key = Some(api_key.into());
        self
    }
}

#[async_trait]
impl WebSearchProvider for SearxngProvider {
    fn kind(&self) -> &'static str {
        "searxng"
    }

    async fn search(&self, query: &SearchQuery) -> Result<Vec<SearchResult>, SearchError> {
        // The JSON output is the instance's `formats` setting; the
        // categories select the index, the language keeps the engines
        // from mixing locales.
        let categories = if query.news { "news" } else { "general" };
        let mut request = self
            .http
            .get(format!("{}{SEARCH_PATH}", self.base_url))
            .query(&[
                ("q", query.text.as_str()),
                ("format", "json"),
                ("categories", categories),
                ("language", "en"),
            ])
            .header(reqwest::header::ACCEPT, "application/json");
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        let response = request.send().await.map_err(|err| {
            if err.is_timeout() {
                SearchError::Timeout
            } else {
                SearchError::Transport(err.to_string())
            }
        })?;
        let status = response.status().as_u16();
        if !response.status().is_success() {
            let head = response.text().await.unwrap_or_default();
            return Err(SearchError::from_status(status, &head));
        }
        // An instance whose limiter or antibot answered HTML instead
        // of JSON lands here as a Parse error: the chain falls through
        // instead of the model reading a captcha page as results.
        let body: SearxngResponse = response
            .json()
            .await
            .map_err(|err| SearchError::Parse(err.to_string()))?;
        let mut results = results_from_response(&body)?;
        results.truncate(usize::from(query.max_results));
        Ok(results)
    }
}

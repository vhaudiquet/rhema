//! The response's serde shape and the pure mapping onto the seam's
//! results. Always compiled: a host without sockets maps its own HTTP
//! through [`results_from_response`].

use rhema_websearch::{SearchError, SearchResult};
use serde::Deserialize;

/// The JSON a SearXNG instance returns for `format=json`. `query`,
/// `number_of_results`, `answers`, `infoboxes` and the rest fall out of
/// the deserialization; the hits and the engine report are the seam's
/// business.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SearxngResponse {
    /// The hits, in SearXNG's merged ranking order. Absent on a 200:
    /// zero results, an honest answer.
    #[serde(default)]
    pub results: Vec<SearxngResult>,
    /// The engines that did not answer, as `[engine, reason]` pairs
    /// (`[["google", "CAPTCHA"]]`). A list whose engines all failed is
    /// not an honest empty answer: the search never ran.
    #[serde(default)]
    pub unresponsive_engines: Vec<(String, String)>,
}

/// One hit, as SearXNG reports it. Every field is `Option`: the
/// mapping drops a hit missing the one it cannot do without (a url to
/// link) rather than fail the whole response over one row.
#[derive(Debug, Clone, Deserialize)]
pub struct SearxngResult {
    /// The page's title.
    pub title: Option<String>,
    /// The page's absolute url.
    pub url: Option<String>,
    /// The engine's snippet, plain text.
    pub content: Option<String>,
}

/// Maps a response onto the seam's results, in SearXNG's order, hits
/// missing a url dropped, missing titles filled with the url, content
/// carried as the snippet verbatim (the renderer trims).
///
/// # Errors
///
/// [`SearchError::Parse`] when the instance answered with no hits and
/// reported unresponsive engines: SearXNG returns 200 with an empty
/// list when the engines it asked were captcha'd or throttled, and the
/// chain must fall through to a provider that can answer instead of
/// stopping at an empty success.
pub fn results_from_response(response: &SearxngResponse) -> Result<Vec<SearchResult>, SearchError> {
    let results: Vec<SearchResult> = response
        .results
        .iter()
        .filter_map(|result| {
            let url = result.url.as_deref()?.to_owned();
            let title = result.title.clone().unwrap_or_else(|| url.clone());
            let snippet = result.content.clone().unwrap_or_default();
            Some(SearchResult::new(title, url, snippet))
        })
        .collect();
    if results.is_empty() && !response.unresponsive_engines.is_empty() {
        let engines = response
            .unresponsive_engines
            .iter()
            .map(|(engine, reason)| format!("{engine}: {reason}"))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(SearchError::Parse(format!(
            "every engine was unresponsive: {engines}"
        )));
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_results_map_in_instance_order() {
        let response: SearxngResponse = serde_json::from_str(
            r#"{
                "query": "q",
                "number_of_results": 2,
                "results": [
                    {"title": "First", "url": "https://a", "content": "one", "engine": "google"},
                    {"title": "Second", "url": "https://b", "content": "two", "engine": "bing"}
                ],
                "unresponsive_engines": []
            }"#,
        )
        .unwrap();
        let results = results_from_response(&response).unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].title, "First");
        assert_eq!(results[1].url, "https://b");
    }

    #[test]
    fn a_hit_without_a_url_is_dropped_and_a_missing_title_is_the_url() {
        let response: SearxngResponse = serde_json::from_str(
            r#"{"results": [
                {"title": "No link", "content": "dropped"},
                {"url": "https://a", "content": "kept"}
            ]}"#,
        )
        .unwrap();
        let results = results_from_response(&response).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].title, "https://a");
    }

    #[test]
    fn an_honest_empty_answer_is_ok() {
        let response: SearxngResponse =
            serde_json::from_str(r#"{"results": [], "unresponsive_engines": []}"#).unwrap();
        assert_eq!(results_from_response(&response).unwrap(), vec![]);
    }

    #[test]
    fn an_empty_list_with_unresponsive_engines_is_an_error() {
        let response: SearxngResponse = serde_json::from_str(
            r#"{"results": [], "unresponsive_engines": [["google", "CAPTCHA"], ["bing", "timeout"]]}"#,
        )
        .unwrap();
        let err = results_from_response(&response).unwrap_err();
        let SearchError::Parse(message) = err else {
            panic!("expected Parse, got {err:?}");
        };
        assert!(message.contains("google: CAPTCHA"), "{message}");
        assert!(message.contains("bing: timeout"), "{message}");
    }

    #[test]
    fn hits_win_over_a_suspended_engine() {
        // One engine captcha'd, another answered: the results are the
        // answer, the chain stops here as it should.
        let response: SearxngResponse = serde_json::from_str(
            r#"{"results": [{"title": "T", "url": "https://a", "content": "c"}],
                "unresponsive_engines": [["google", "CAPTCHA"]]}"#,
        )
        .unwrap();
        assert_eq!(results_from_response(&response).unwrap().len(), 1);
    }
}

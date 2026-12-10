//! Offline integration tests: the provider against an in-process
//! wiremock server. Zero network.

use rhema_websearch::{SearchError, SearchQuery, WebSearchProvider};
use rhema_websearch_searxng::SearxngProvider;
use serde_json::json;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn the_search_route_asks_for_json_on_the_general_index() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .and(query_param("q", "rust async"))
        .and(query_param("format", "json"))
        .and(query_param("categories", "general"))
        .and(query_param("language", "en"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "query": "rust async",
            "results": [
                {"title": "Async Book", "url": "https://rust-lang.github.io/async-book/",
                 "content": "Getting started", "engine": "google"}
            ],
            "unresponsive_engines": []
        })))
        .mount(&server)
        .await;

    let provider = SearxngProvider::new(server.uri());
    let results = provider
        .search(&SearchQuery::new("rust async"))
        .await
        .expect("the call succeeds");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].title, "Async Book");
    assert_eq!(results[0].snippet, "Getting started");
}

#[tokio::test]
async fn the_news_flag_selects_the_news_category() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .and(query_param("categories", "news"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [{"title": "Rust 1.90", "url": "https://blog.rust-lang.org", "content": "released"}]
        })))
        .mount(&server)
        .await;

    let provider = SearxngProvider::new(server.uri());
    let results = provider
        .search(&SearchQuery::new("rust release").with_news(true))
        .await
        .expect("the call succeeds");
    assert_eq!(results.len(), 1);
}

#[tokio::test]
async fn a_keyed_instance_gets_the_bearer_header() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(header("Authorization", "Bearer proxy-token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results": []})))
        .mount(&server)
        .await;

    let provider = SearxngProvider::new(server.uri()).with_api_key("proxy-token");
    provider
        .search(&SearchQuery::new("q"))
        .await
        .expect("the call succeeds");
}

#[tokio::test]
async fn the_max_results_is_a_client_side_truncation() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [
                {"title": "A", "url": "https://a"},
                {"title": "B", "url": "https://b"},
                {"title": "C", "url": "https://c"}
            ]
        })))
        .mount(&server)
        .await;

    let provider = SearxngProvider::new(server.uri());
    let results = provider
        .search(&SearchQuery::new("q").with_max_results(2))
        .await
        .unwrap();
    assert_eq!(results.len(), 2);
}

#[tokio::test]
async fn rate_limits_map_to_the_rate_limited_class() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429).set_body_string("Too Many Requests"))
        .mount(&server)
        .await;
    let provider = SearxngProvider::new(server.uri());
    assert_eq!(
        provider.search(&SearchQuery::new("q")).await,
        Err(SearchError::RateLimited)
    );
}

#[tokio::test]
async fn an_antibot_html_page_is_a_parse_error_the_chain_falls_through_on() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string("<html><h1>Checking your browser</h1></html>"),
        )
        .mount(&server)
        .await;
    let provider = SearxngProvider::new(server.uri());
    let err = provider
        .search(&SearchQuery::new("q"))
        .await
        .expect_err("html is not the documented shape");
    assert!(matches!(err, SearchError::Parse(_)), "{err:?}");
}

#[tokio::test]
async fn an_empty_list_with_unresponsive_engines_is_not_an_honest_empty_answer() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [],
            "unresponsive_engines": [["google", "CAPTCHA"]]
        })))
        .mount(&server)
        .await;
    let provider = SearxngProvider::new(server.uri());
    let err = provider
        .search(&SearchQuery::new("q"))
        .await
        .expect_err("the search never ran");
    assert!(matches!(err, SearchError::Parse(_)), "{err:?}");
}

#[tokio::test]
async fn a_200_without_results_is_an_honest_empty_answer() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"query": "q"})))
        .mount(&server)
        .await;
    let provider = SearxngProvider::new(server.uri());
    assert!(
        provider
            .search(&SearchQuery::new("q"))
            .await
            .unwrap()
            .is_empty(),
        "not a Parse error: the chain would bill a second vendor"
    );
}

#[tokio::test]
async fn a_transport_failure_is_the_transport_class() {
    let provider = SearxngProvider::new("http://127.0.0.1:9");
    let err = provider
        .search(&SearchQuery::new("q"))
        .await
        .expect_err("nothing is listening");
    assert!(matches!(err, SearchError::Transport(_)), "{err:?}");
}

#[test]
fn the_kind_names_the_config_spelling() {
    assert_eq!(
        SearxngProvider::new("http://localhost:8080").kind(),
        "searxng"
    );
}

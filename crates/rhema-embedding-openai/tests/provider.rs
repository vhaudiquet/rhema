//! Offline integration tests: the adapter against an in-process
//! wiremock server. Zero network.

use std::time::Duration;

use rhema_embedding::{EmbedError, EmbedRole, EmbeddingProvider};
use rhema_embedding_openai::OpenAiEmbeddings;
use serde_json::json;
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn body(vectors: &[Vec<f32>]) -> serde_json::Value {
    let data: Vec<serde_json::Value> = vectors
        .iter()
        .enumerate()
        .map(|(index, vector)| json!({"index": index, "embedding": vector}))
        .collect();
    json!({"data": data, "model": "test", "usage": {"prompt_tokens": 3}})
}

#[tokio::test]
async fn the_request_and_the_vectors_are_the_openai_shape() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .and(header("authorization", "Bearer test-key"))
        .and(header("accept", "application/json"))
        .and(body_json(json!({
            "model": "text-embedding-3-small",
            "input": ["the house", "the git account"],
        })))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(body(&[vec![1.0, 0.0], vec![0.0, 1.0]])),
        )
        .mount(&server)
        .await;

    let provider = OpenAiEmbeddings::new(
        format!("{}/v1", server.uri()),
        "test-key",
        "text-embedding-3-small",
        2,
    );
    let vectors = provider
        .embed(
            EmbedRole::Document,
            &["the house".to_owned(), "the git account".to_owned()],
        )
        .await
        .expect("the call succeeds");
    assert_eq!(vectors, [vec![1.0, 0.0], vec![0.0, 1.0]]);
}

#[tokio::test]
async fn an_out_of_order_response_is_reordered_by_index() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [
                {"index": 1, "embedding": [0.0, 1.0]},
                {"index": 0, "embedding": [1.0, 0.0]}
            ]
        })))
        .mount(&server)
        .await;
    let provider = OpenAiEmbeddings::new(format!("{}/v1", server.uri()), "", "test", 2);
    let vectors = provider
        .embed(
            EmbedRole::Document,
            &["first".to_owned(), "second".to_owned()],
        )
        .await
        .unwrap();
    assert_eq!(vectors[0], vec![1.0, 0.0]);
    assert_eq!(vectors[1], vec![0.0, 1.0]);
}

#[tokio::test]
async fn the_role_prefixes_reach_the_server() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/embeddings"))
        .and(body_json(json!({
            "model": "e5-small",
            "input": ["query: apartment"],
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(body(&[vec![1.0, 0.0]])))
        .mount(&server)
        .await;

    let provider = OpenAiEmbeddings::new(server.uri(), "", "e5-small", 2)
        .with_prefixes("query: ", "passage: ");
    provider
        .embed(EmbedRole::Query, &["apartment".to_owned()])
        .await
        .unwrap();
}

#[tokio::test]
async fn dimensions_reach_the_server_when_set() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/embeddings"))
        .and(body_json(json!({
            "model": "text-embedding-3-small",
            "input": ["x"],
            "dimensions": 2,
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(body(&[vec![1.0, 0.0]])))
        .mount(&server)
        .await;
    let provider =
        OpenAiEmbeddings::new(server.uri(), "", "text-embedding-3-small", 2).with_dimensions(2);
    provider
        .embed(EmbedRole::Document, &["x".to_owned()])
        .await
        .unwrap();
}

#[tokio::test]
async fn an_empty_key_sends_no_authorization_header() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/embeddings"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body(&[vec![1.0, 0.0]])))
        .mount(&server)
        .await;
    let provider = OpenAiEmbeddings::new(server.uri(), "", "local", 2);
    provider
        .embed(EmbedRole::Document, &["x".to_owned()])
        .await
        .unwrap();
    let requests = server.received_requests().await.unwrap();
    assert!(requests[0].headers.get("authorization").is_none());
}

#[tokio::test]
async fn statuses_map_to_classes() {
    for (status, expected) in [
        (401, EmbedError::Auth),
        (403, EmbedError::Auth),
        (429, EmbedError::RateLimited),
        (
            500,
            EmbedError::Http {
                status: 500,
                body: "boom".to_owned(),
            },
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/embeddings"))
            .respond_with(ResponseTemplate::new(status).set_body_string("boom\nstack trace"))
            .mount(&server)
            .await;
        let provider = OpenAiEmbeddings::new(server.uri(), "", "test", 2);
        let error = provider
            .embed(EmbedRole::Document, &["x".to_owned()])
            .await
            .unwrap_err();
        assert_eq!(error, expected, "status {status}");
    }
}

#[tokio::test]
async fn a_short_response_is_a_count_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/embeddings"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body(&[vec![1.0, 0.0]])))
        .mount(&server)
        .await;
    let provider = OpenAiEmbeddings::new(server.uri(), "", "test", 2);
    let error = provider
        .embed(EmbedRole::Document, &["a".to_owned(), "b".to_owned()])
        .await
        .unwrap_err();
    assert_eq!(
        error,
        EmbedError::Count {
            asked: 2,
            returned: 1
        }
    );
}

#[tokio::test]
async fn a_short_vector_is_a_dim_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/embeddings"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body(&[vec![1.0]])))
        .mount(&server)
        .await;
    let provider = OpenAiEmbeddings::new(server.uri(), "", "test", 2);
    let error = provider
        .embed(EmbedRole::Document, &["x".to_owned()])
        .await
        .unwrap_err();
    assert_eq!(
        error,
        EmbedError::Dim {
            expected: 2,
            got: 1
        }
    );
}

#[tokio::test]
async fn a_slow_server_is_a_timeout() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/embeddings"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_millis(300))
                .set_body_json(body(&[vec![1.0, 0.0]])),
        )
        .mount(&server)
        .await;
    let provider =
        OpenAiEmbeddings::new(server.uri(), "", "test", 2).with_timeout(Duration::from_millis(20));
    let error = provider
        .embed(EmbedRole::Document, &["x".to_owned()])
        .await
        .unwrap_err();
    assert_eq!(error, EmbedError::Timeout);
}

#[test]
fn the_model_id_carries_the_config_that_changes_vectors() {
    let base = OpenAiEmbeddings::new("https://example.test/v1", "", "bge-m3", 1024)
        .with_provider("opencode");
    let same = OpenAiEmbeddings::new("https://example.test/v1", "", "bge-m3", 1024)
        .with_provider("opencode");
    assert_eq!(base.id(), same.id());

    let prefixed = OpenAiEmbeddings::new("https://example.test/v1", "", "bge-m3", 1024)
        .with_provider("opencode")
        .with_prefixes("query: ", "passage: ");
    assert_ne!(
        base.id().revision,
        prefixed.id().revision,
        "a prefix change is a different vector space"
    );
    assert_eq!(base.id().provider, "opencode");
    assert_eq!(base.id().dim, 1024);
}

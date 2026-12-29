//! Offline integration tests: the provider against an in-process
//! wiremock server. Zero network.

use rhema_core::{ChatParams, Message, ModelProvider, ModelRequest, Role};
use rhema_provider::ModelListing;
use rhema_provider_vercel::{DEFAULT_BASE_URL, VercelProvider};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn request(model: &str) -> ModelRequest {
    ModelRequest {
        system: None,
        messages: vec![Message::text(Role::User, "hi")],
        tools: vec![],
        params: ChatParams::new(model),
    }
}

/// The minimal SSE stream the shared dialect assembles: one content
/// chunk and the final usage chunk.
fn sse_body() -> String {
    [
        r#"data: {"id":"c1","choices":[{"index":0,"delta":{"content":"ok","role":"assistant"},"finish_reason":"stop"}]}"#,
        "",
        r#"data: {"choices":[],"usage":{"prompt_tokens":3,"completion_tokens":1,"total_tokens":4}}"#,
        "",
        "data: [DONE]",
        "",
    ]
    .join("\n")
}

/// The captured request body of the one POST the server saw, if it saw
/// one.
async fn captured_body(server: &MockServer) -> Value {
    let requests = server.received_requests().await.expect("requests recorded");
    assert_eq!(requests.len(), 1, "one request");
    serde_json::from_slice(&requests[0].body).expect("a JSON body")
}

#[tokio::test]
async fn a_token_pass_request_pins_the_pass_and_never_the_bare_provider() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body()),
        )
        .mount(&server)
        .await;

    let pass = VercelProvider::token_pass("secret").with_base_url(server.uri());
    let mut sink = sink::Collector(vec![]);
    let output = pass
        .complete(request("zai/glm-5.3"), &mut sink)
        .await
        .expect("the pinned call completes");
    assert_eq!(output.message.role, Role::Assistant);

    let body = captured_body(&server).await;
    assert_eq!(
        body["providerOptions"]["gateway"]["only"],
        json!(["token-pass"]),
        "the pin rides providerOptions.gateway"
    );
    assert!(
        body.get("provider").is_none(),
        "the bare provider field never rides the gateway body: {}",
        body
    );
}

#[tokio::test]
async fn a_gateway_request_routes_freely() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body()),
        )
        .mount(&server)
        .await;

    let gateway = VercelProvider::new("secret").with_base_url(server.uri());
    let mut sink = sink::Collector(vec![]);
    gateway
        .complete(request("openai/gpt-6-astra"), &mut sink)
        .await
        .expect("the metered call completes");

    let body = captured_body(&server).await;
    assert!(
        body.get("providerOptions").is_none(),
        "no pin on the metered plan: {body}"
    );
    assert!(
        body.get("provider").is_none(),
        "no OpenRouter spelling either: {body}"
    );
}

/// The catalog page the mock serves: three language models and one
/// embedding, the featured two of the language set.
fn models_page() -> Value {
    json!({
        "object": "list",
        "data": [
            {"id": "openai/gpt-6-astra", "name": "GPT-6 Astra", "type": "language",
             "context_window": 400000, "max_tokens": 128000,
             "pricing": {"input": "0.000002", "output": "0.000008"}},
            {"id": "zai/glm-5.3", "name": "GLM 5.3", "type": "language",
             "context_window": 1000000, "max_tokens": 131072,
             "pricing": {"input": "0.0000014", "output": "0.0000044", "input_cache_read": "0.00000014"}},
            {"id": "zai/glm-5.3-flash", "name": "GLM 5.3 Flash", "type": "language"},
            {"id": "openai/embed-4", "type": "embedding"}
        ]
    })
}

#[tokio::test]
async fn the_gateway_listing_carries_the_whole_catalog() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(models_page()))
        .mount(&server)
        .await;

    let cards = VercelProvider::new("secret")
        .with_base_url(server.uri())
        .list_models()
        .await
        .expect("the catalog answers");
    let ids: Vec<&str> = cards.iter().map(|card| card.id.as_str()).collect();
    assert_eq!(
        ids,
        ["openai/gpt-6-astra", "zai/glm-5.3", "zai/glm-5.3-flash"],
        "every language model, the embedding dropped"
    );
    let glm = cards
        .iter()
        .find(|card| card.id == "zai/glm-5.3")
        .expect("the glm row");
    assert_eq!(glm.display_name, "GLM 5.3");
    assert_eq!(glm.input_token_limit, Some(1_000_000));
    let pricing = glm.pricing.expect("the row priced itself");
    assert_eq!(pricing.input_per_mtok, 1.4);
    assert_eq!(pricing.cached_input_per_mtok, Some(0.14));
}

#[tokio::test]
async fn the_token_pass_listing_offers_the_featured_models_only() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(models_page()))
        .mount(&server)
        .await;

    let cards = VercelProvider::token_pass("secret")
        .with_base_url(server.uri())
        .list_models()
        .await
        .expect("the catalog answers");
    let ids: Vec<&str> = cards.iter().map(|card| card.id.as_str()).collect();
    assert_eq!(
        ids,
        ["zai/glm-5.3", "zai/glm-5.3-flash"],
        "the pass covers its featured ids only, the metered-exclusive ones gone"
    );
}

/// The credits page the mock serves: one balance for both plans, the
/// Token Pass block present.
fn credits_page() -> Value {
    json!({
        "balance": "95.50",
        "token_pass": {"remaining": "12.34", "resets_at": "2026-12-01T00:00:00.000Z"},
        "total_used": "4.50"
    })
}

#[tokio::test]
async fn the_gateway_allowance_reads_the_credit_balance() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/credits"))
        .respond_with(ResponseTemplate::new(200).set_body_json(credits_page()))
        .mount(&server)
        .await;

    let allowance = VercelProvider::new("secret")
        .with_base_url(server.uri())
        .allowance()
        .await
        .expect("the balance answers");
    assert_eq!(allowance.amount, "$95.50");
    assert_eq!(allowance.kind, "", "a dollar figure needs no unit word");
}

#[tokio::test]
async fn the_token_pass_allowance_reads_the_pass_credit() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/credits"))
        .respond_with(ResponseTemplate::new(200).set_body_json(credits_page()))
        .mount(&server)
        .await;

    let allowance = VercelProvider::token_pass("secret")
        .with_base_url(server.uri())
        .allowance()
        .await
        .expect("the pass credit answers");
    assert_eq!(allowance.amount, "$12.34");
}

#[tokio::test]
async fn a_team_without_a_pass_fails_the_pass_allowance() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/credits"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"balance": "95.50"})))
        .mount(&server)
        .await;

    let err = VercelProvider::token_pass("secret")
        .with_base_url(server.uri())
        .allowance()
        .await
        .expect_err("no Token Pass, no figure");
    assert!(err.to_string().contains("no active Token Pass"), "{err}");
}

#[test]
fn the_default_base_is_the_gateway() {
    assert_eq!(DEFAULT_BASE_URL, "https://ai-gateway.vercel.sh/v1");
}

/// A sink that swallows the stream's events; the assertions live in
/// the captured request body and the assembled output.
mod sink {
    use rhema_core::{Event, EventSink};

    /// Records nothing but the events' shapes.
    pub struct Collector(pub Vec<String>);

    impl EventSink for Collector {
        fn emit(&mut self, event: Event<'_>) {
            self.0.push(format!("{event:?}"));
        }
    }
}

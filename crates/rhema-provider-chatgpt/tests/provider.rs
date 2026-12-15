//! Offline transport tests against a wiremock server standing in for
//! both the OpenAI Responses API (Responses, models) and the OAuth token
//! endpoint (refresh).

use rhema_core::event::Event;
use rhema_core::message::{Content, Message, Role};
use rhema_core::provider::{ModelProvider, ProviderError};
use rhema_core::request::ChatParams;
use rhema_provider::ModelListing;
use rhema_provider_chatgpt::{
    ChatGptCredential, ChatGptCredentialStore, ChatGptProvider, DEFAULT_API_BASE,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use wiremock::matchers::{body_partial_json, body_string_contains, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// A credential whose access token is `access`; `expires_at` far in the
/// future unless the test means to force a refresh.
fn credential(access: &str, refresh: Option<&str>, expires_at: u64) -> String {
    ChatGptCredential {
        access_token: access.to_owned(),
        refresh_token: refresh.map(str::to_owned),
        id_token: Some("id".to_owned()),
        client_id: Some("oaiapp_1".to_owned()),
        ext_agent_host_id: Some("urn:uuid:host".to_owned()),
        issuer: Some("https://auth.openai.com".to_owned()),
        subject: Some("subject-1".to_owned()),
        email: Some("user@example.com".to_owned()),
        scopes: vec!["chatgpt.tokens.use.direct".to_owned()],
        saved_at: Some(1),
        expires_at: Some(expires_at),
    }
    .to_json()
}

/// A provider aimed at the mock server, refresh included.
fn provider(server_uri: &str, credential: String) -> ChatGptProvider {
    ChatGptProvider::new(credential)
        .with_api_base(server_uri)
        .with_token_url(format!("{server_uri}/api/accounts/oauth/token"))
}

/// One complete SSE turn: a text delta, a reasoning delta, and the
/// terminal response carrying the authoritative output and usage.
fn sse_body() -> String {
    [
        r#"data: {"type":"response.output_text.delta","delta":"Hel"}"#,
        "",
        r#"data: {"type":"response.reasoning_summary_text.delta","delta":"thinking"}"#,
        "",
        r#"data: {"type":"response.output_text.delta","delta":"lo"}"#,
        "",
        r#"data: {"type":"response.completed","response":{"id":"resp_1","status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Hello"}]}],"usage":{"input_tokens":7,"output_tokens":2,"input_tokens_details":{"cached_tokens":1}}}}"#,
        "",
    ]
    .join("\n")
}

#[tokio::test]
async fn a_turn_streams_through_the_sse_decoder_with_the_bearer() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .and(header("Authorization", "Bearer access"))
        .and(header("accept", "text/event-stream"))
        .and(body_partial_json(serde_json::json!({
            "model": "gpt-5.1-codex",
            "stream": true,
            "store": false,
        })))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body()),
        )
        .expect(1)
        .mount(&server)
        .await;

    let mut request = rhema_core::ModelRequest {
        system: Some("be terse".into()),
        messages: vec![Message::text(Role::User, "say hello")],
        tools: vec![],
        params: ChatParams::new("gpt-5.1-codex"),
    };
    request.params.session_id = Some("20261120120000-00".into());
    let mut sink = Collector(vec![]);
    let output = provider(&server.uri(), credential("access", None, 4_102_444_800))
        .complete(request, &mut sink)
        .await
        .expect("the stream completes");

    assert_eq!(output.message.content, vec![Content::Text("Hello".into())]);
    assert_eq!(output.usage.input_tokens, 7);
    assert_eq!(output.usage.cached_input_tokens, 1);
    assert_eq!(
        sink.0,
        vec![
            "TextDelta(\"Hel\")".to_owned(),
            "ThinkingDelta(\"thinking\")".to_owned(),
            "TextDelta(\"lo\")".to_owned(),
            "Usage(Usage { input_tokens: 7, output_tokens: 2, cached_input_tokens: 1 })".to_owned(),
        ]
    );
    server.verify().await;

    // The conversation's own id rides as the prompt-cache key, so a
    // resumed conversation keeps the same cache routing.
    let requests = server.received_requests().await.expect("requests recorded");
    assert_eq!(requests.len(), 1);
    let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(body["prompt_cache_key"], "20261120120000-00", "{body}");
}

#[tokio::test]
async fn modern_models_send_developer_instructions_and_cache_controls() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body()),
        )
        .expect(1)
        .mount(&server)
        .await;

    let request = rhema_core::ModelRequest {
        system: Some("be terse".into()),
        messages: vec![Message::text(Role::User, "say hello")],
        tools: vec![],
        params: ChatParams::new("gpt-6.3-astra"),
    };
    let mut sink = Collector(vec![]);
    provider(&server.uri(), credential("access", None, 4_102_444_800))
        .complete(request, &mut sink)
        .await
        .expect("the stream completes");

    let requests = server.received_requests().await.expect("requests recorded");
    assert_eq!(requests.len(), 1);
    let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert!(body.get("instructions").is_none(), "{body}");
    assert!(body.get("prompt_cache_key").is_none(), "{body}");
    assert_eq!(
        body["prompt_cache_options"],
        serde_json::json!({"mode": "implicit"})
    );
    assert_eq!(body["input"][0]["role"], "developer");
    assert_eq!(
        body["input"][0]["content"][0]["prompt_cache_breakpoint"],
        serde_json::json!({"mode": "explicit"})
    );
}

#[tokio::test]
async fn a_stream_cut_before_its_terminal_event_fails_the_turn() {
    // Text streams, then the connection drops: no terminal
    // `response.completed`. The old leniency stood the partial answer up
    // as a clean EndTurn; now the truncation is a retryable failure.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(
                    r#"data: {"type":"response.output_text.delta","delta":"Hel"}"#.to_owned()
                        + "\n\n"
                        + r#"data: {"type":"response.output_text.delta","delta":"lo"}"#
                        + "\n\n",
                ),
        )
        .mount(&server)
        .await;

    let mut sink = Collector(vec![]);
    let err = provider(&server.uri(), credential("access", None, 4_102_444_800))
        .complete(
            rhema_core::ModelRequest {
                system: None,
                messages: vec![Message::text(Role::User, "say hello")],
                tools: vec![],
                params: ChatParams::new("gpt-5.1-codex"),
            },
            &mut sink,
        )
        .await
        .expect_err("a stream cut before its terminal event must fail");
    assert!(
        matches!(err, ProviderError::Network(ref message) if message.contains("without its terminal event")),
        "the truncation error is propagated: {err:?}"
    );
}

#[tokio::test]
async fn a_bare_access_token_is_accepted_and_sends_no_account_header() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .and(header("Authorization", "Bearer raw-access"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body()),
        )
        .expect(1)
        .mount(&server)
        .await;

    let request = rhema_core::ModelRequest {
        system: None,
        messages: vec![Message::text(Role::User, "hi")],
        tools: vec![],
        params: ChatParams::new("gpt-5.1-codex"),
    };
    let mut sink = Collector(vec![]);
    let output = ChatGptProvider::new("raw-access")
        .with_api_base(server.uri())
        .complete(request, &mut sink)
        .await
        .expect("the turn completes");
    assert_eq!(output.message.content, vec![Content::Text("Hello".into())]);
    server.verify().await;
}

#[tokio::test]
async fn an_expired_token_refreshes_before_the_call() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/accounts/oauth/token"))
        .and(body_string_contains("grant_type=refresh_token"))
        .and(body_string_contains("client_id=oaiapp_1"))
        .and(body_string_contains("refresh_token=refresh"))
        .and(body_string_contains("resource=https%3A%2F%2Fapi.openai.com%2Fv1"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"{"access_token":"fresh","refresh_token":"fresh-refresh","expires_in":3600,"scope":"chatgpt.tokens.use.direct openid"}"#,
        ))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .and(header("Authorization", "Bearer fresh"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body()),
        )
        .expect(1)
        .mount(&server)
        .await;

    let request = rhema_core::ModelRequest {
        system: None,
        messages: vec![Message::text(Role::User, "hi")],
        tools: vec![],
        params: ChatParams::new("gpt-5.1-codex"),
    };
    let mut sink = Collector(vec![]);
    provider(&server.uri(), credential("expired", Some("refresh"), 0))
        .complete(request, &mut sink)
        .await
        .expect("the refreshed turn completes");
    server.verify().await;
}

#[tokio::test]
async fn a_401_refreshes_and_retries_once() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/accounts/oauth/token"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"access_token":"fresh","expires_in":3600}"#),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .and(header("Authorization", "Bearer stale"))
        .respond_with(
            ResponseTemplate::new(401).set_body_string(r#"{"error":{"message":"expired"}}"#),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .and(header("Authorization", "Bearer fresh"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body()),
        )
        .expect(1)
        .mount(&server)
        .await;

    let request = rhema_core::ModelRequest {
        system: None,
        messages: vec![Message::text(Role::User, "hi")],
        tools: vec![],
        params: ChatParams::new("gpt-5.1-codex"),
    };
    let mut sink = Collector(vec![]);
    provider(
        &server.uri(),
        credential("stale", Some("refresh"), 4_102_444_800),
    )
    .complete(request, &mut sink)
    .await
    .expect("the retry lands");
    server.verify().await;
}

/// A protected credential record shared across providers in these
/// tests: the refresh lock serializes them and `save` replaces the
/// stored JSON.
#[derive(Clone, Default)]
struct MemoryCredentialStore {
    credential: Arc<tokio::sync::Mutex<Option<String>>>,
    refresh: Arc<tokio::sync::Mutex<()>>,
    saves: Arc<AtomicUsize>,
}

impl MemoryCredentialStore {
    fn with(credential: String) -> Self {
        Self {
            credential: Arc::new(tokio::sync::Mutex::new(Some(credential))),
            refresh: Arc::new(tokio::sync::Mutex::new(())),
            saves: Arc::new(AtomicUsize::new(0)),
        }
    }

    async fn stored(&self) -> Option<String> {
        self.credential.lock().await.clone()
    }

    fn saves(&self) -> usize {
        self.saves.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl ChatGptCredentialStore for MemoryCredentialStore {
    async fn load(&self) -> Result<Option<String>, String> {
        Ok(self.stored().await)
    }

    async fn save(&self, credential: String) -> Result<(), String> {
        *self.credential.lock().await = Some(credential);
        self.saves.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn lock_refresh(&self) -> Result<Box<dyn Send>, String> {
        let guard = Arc::clone(&self.refresh).lock_owned().await;
        Ok(Box::new(guard))
    }
}

fn turn_request() -> rhema_core::ModelRequest {
    rhema_core::ModelRequest {
        system: None,
        messages: vec![Message::text(Role::User, "hi")],
        tools: vec![],
        params: ChatParams::new("gpt-5.1-codex"),
    }
}

#[tokio::test]
async fn an_expired_token_refresh_persists_the_rotated_credential() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/accounts/oauth/token"))
        .and(body_string_contains("grant_type=refresh_token"))
        .and(body_string_contains("refresh_token=refresh"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"{"access_token":"fresh","refresh_token":"fresh-refresh","expires_in":3600,"scope":"chatgpt.tokens.use.direct openid"}"#,
        ))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .and(header("Authorization", "Bearer fresh"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body()),
        )
        .expect(1)
        .mount(&server)
        .await;

    let store = MemoryCredentialStore::default();
    let mut sink = Collector(vec![]);
    provider(&server.uri(), credential("expired", Some("refresh"), 0))
        .with_credential_store(Arc::new(store.clone()))
        .complete(turn_request(), &mut sink)
        .await
        .expect("the refreshed turn completes");
    server.verify().await;

    assert_eq!(store.saves(), 1);
    let saved = ChatGptCredential::parse(&store.stored().await.expect("saved credential"));
    assert_eq!(saved.access_token, "fresh");
    assert_eq!(saved.refresh_token.as_deref(), Some("fresh-refresh"));
    assert_eq!(
        saved.scopes,
        vec!["chatgpt.tokens.use.direct".to_owned(), "openid".to_owned()]
    );
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert!(
        saved
            .expires_at
            .is_some_and(|expires_at| expires_at >= now + 3_500),
        "the new expiry was saved: {:?}",
        saved.expires_at
    );
    // Refresh carries the registration facts and retained ID token
    // over, so a later reauthorization still works.
    assert_eq!(saved.id_token.as_deref(), Some("id"));
    assert_eq!(saved.client_id.as_deref(), Some("oaiapp_1"));
    assert_eq!(saved.ext_agent_host_id.as_deref(), Some("urn:uuid:host"));
    assert_eq!(saved.subject.as_deref(), Some("subject-1"));
    assert_eq!(saved.email.as_deref(), Some("user@example.com"));
}

#[tokio::test]
async fn a_refresh_reuses_a_newer_credential_already_in_the_store() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .and(header("Authorization", "Bearer stored-fresh"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body()),
        )
        .expect(1)
        .mount(&server)
        .await;

    let store = MemoryCredentialStore::with(credential(
        "stored-fresh",
        Some("stored-refresh"),
        4_102_444_800,
    ));
    let mut sink = Collector(vec![]);
    provider(&server.uri(), credential("expired", Some("old-refresh"), 0))
        .with_credential_store(Arc::new(store.clone()))
        .complete(turn_request(), &mut sink)
        .await
        .expect("the stored replacement serves the turn");
    server.verify().await;
    assert_eq!(store.saves(), 0, "no refresh replaced the newer record");
}

#[tokio::test]
async fn two_providers_serialize_one_rotating_refresh() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/accounts/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"{"access_token":"fresh","refresh_token":"rotated","expires_in":3600,"scope":"chatgpt.tokens.use.direct openid"}"#,
        ))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .and(header("Authorization", "Bearer fresh"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body()),
        )
        .expect(2)
        .mount(&server)
        .await;

    let store = MemoryCredentialStore::default();
    let first = provider(&server.uri(), credential("expired", Some("refresh"), 0))
        .with_credential_store(Arc::new(store.clone()));
    let second = provider(&server.uri(), credential("expired", Some("refresh"), 0))
        .with_credential_store(Arc::new(store.clone()));
    let mut first_sink = Collector(vec![]);
    let mut second_sink = Collector(vec![]);
    let (a, b) = tokio::join!(
        first.complete(turn_request(), &mut first_sink),
        second.complete(turn_request(), &mut second_sink)
    );
    a.expect("the first turn completes");
    b.expect("the second turn completes");
    server.verify().await;
    assert_eq!(store.saves(), 1, "only one provider rotated the token");
    let saved = ChatGptCredential::parse(&store.stored().await.expect("saved credential"));
    assert_eq!(saved.refresh_token.as_deref(), Some("rotated"));
}

#[tokio::test]
async fn a_non_2xx_response_keeps_its_status_and_message() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(
            ResponseTemplate::new(429)
                .set_body_string(r#"{"error":{"message":"usage limit reached"}}"#),
        )
        .mount(&server)
        .await;

    let request = rhema_core::ModelRequest {
        system: None,
        messages: vec![Message::text(Role::User, "hi")],
        tools: vec![],
        params: ChatParams::new("gpt-5.1-codex"),
    };
    let mut sink = Collector(vec![]);
    let err = provider(&server.uri(), credential("access", None, 4_102_444_800))
        .complete(request, &mut sink)
        .await
        .expect_err("the server rejects the turn");
    assert_eq!(
        err,
        ProviderError::Api {
            message: "chatgpt api error (HTTP 429): usage limit reached".into(),
            status: Some(429),
        }
    );
}

#[tokio::test]
async fn a_429_naming_retry_after_becomes_a_retryable_rate_limit() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "12")
                .set_body_string(r#"{"error":{"message":"requests too fast"}}"#),
        )
        .mount(&server)
        .await;

    let request = rhema_core::ModelRequest {
        system: None,
        messages: vec![Message::text(Role::User, "hi")],
        tools: vec![],
        params: ChatParams::new("gpt-5.1-codex"),
    };
    let mut sink = Collector(vec![]);
    let err = provider(&server.uri(), credential("access", None, 4_102_444_800))
        .complete(request, &mut sink)
        .await
        .expect_err("the server rate limits the turn");

    match &err {
        ProviderError::RateLimited {
            message,
            retry_after,
        } => {
            assert_eq!(*retry_after, std::time::Duration::from_secs(12));
            assert!(message.contains("requests too fast"), "got: {message}");
        }
        other => panic!("expected RateLimited, got: {other:?}"),
    }
    assert!(err.is_retryable(), "a short window clears in a retry");
    assert!(sink.0.is_empty());
}

#[tokio::test]
async fn a_429_naming_retry_after_ms_becomes_a_rate_limit() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after-ms", "2500")
                .set_body_string(r#"{"error":{"message":"requests too fast"}}"#),
        )
        .mount(&server)
        .await;

    let request = rhema_core::ModelRequest {
        system: None,
        messages: vec![Message::text(Role::User, "hi")],
        tools: vec![],
        params: ChatParams::new("gpt-5.1-codex"),
    };
    let mut sink = Collector(vec![]);
    let err = provider(&server.uri(), credential("access", None, 4_102_444_800))
        .complete(request, &mut sink)
        .await
        .expect_err("the server rate limits the turn");

    // The millisecond form is the more precise clock, read first: the
    // wait is 2500ms, not a misparsed seconds count.
    assert!(
        matches!(
            &err,
            ProviderError::RateLimited { retry_after, .. }
                if *retry_after == std::time::Duration::from_millis(2500)
        ),
        "{err:?}"
    );
}

#[tokio::test]
async fn the_models_listing_reads_the_listed_rows() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .and(header("Authorization", "Bearer access"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"{"models":[
                {"slug":"gpt-5.1-codex","display_name":"GPT-5.1 Codex",
                 "description":"Codex","context_window":400000,
                 "input_modalities":["text","image"],"visibility":"list",
                 "supported_in_api":true}
            ]}"#,
        ))
        .expect(1)
        .mount(&server)
        .await;

    let models = provider(&server.uri(), credential("access", None, 4_102_444_800))
        .list_models()
        .await
        .expect("the listing lands");
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "gpt-5.1-codex");
    assert_eq!(models[0].input_token_limit, Some(400_000));
    server.verify().await;
}

#[test]
fn the_defaults_name_the_openai_api() {
    assert_eq!(DEFAULT_API_BASE, "https://api.openai.com/v1");
}

/// Records events as their debug strings; `Event` borrows, so this
/// keeps owned text.
struct Collector(Vec<String>);

impl rhema_core::event::EventSink for Collector {
    fn emit(&mut self, event: Event<'_>) {
        self.0.push(format!("{event:?}"));
    }
}

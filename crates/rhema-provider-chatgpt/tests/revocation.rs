//! Revocation against a wiremock issuer: endpoint discovery, the
//! documented form POST, retry on 5xx, and no retry on 4xx.

use std::time::Duration;

use rhema_provider_chatgpt::{ChatGptCredential, ChatGptRevocation};
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn credential(server: &MockServer) -> ChatGptCredential {
    ChatGptCredential {
        access_token: "access".to_owned(),
        refresh_token: Some("refresh-secret".to_owned()),
        id_token: Some("id".to_owned()),
        client_id: Some("oaiapp_1".to_owned()),
        ext_agent_host_id: Some("urn:uuid:host".to_owned()),
        issuer: Some(server.uri()),
        subject: Some("subject-1".to_owned()),
        email: Some("user@example.com".to_owned()),
        scopes: vec!["chatgpt.tokens.use.direct".to_owned()],
        saved_at: Some(1),
        expires_at: Some(4_102_444_800),
    }
}

fn revoker() -> ChatGptRevocation {
    ChatGptRevocation::new().with_retry_delay(Duration::from_millis(1))
}

async fn discovery(server: &MockServer, endpoint: &str) {
    Mock::given(method("GET"))
        .and(path("/.well-known/openid-configuration"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "revocation_endpoint": endpoint,
        })))
        .expect(1)
        .mount(server)
        .await;
}

#[tokio::test]
async fn revocation_discovers_the_endpoint_and_posts_the_refresh_token() {
    let server = MockServer::start().await;
    let endpoint = format!("{}/api/accounts/oauth/revoke", server.uri());
    discovery(&server, &endpoint).await;
    Mock::given(method("POST"))
        .and(path("/api/accounts/oauth/revoke"))
        .and(body_string_contains("token=refresh-secret"))
        .and(body_string_contains("token_type_hint=refresh_token"))
        .and(body_string_contains("client_id=oaiapp_1"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;

    revoker()
        .revoke(&credential(&server))
        .await
        .expect("revocation succeeds");
    server.verify().await;
}

#[tokio::test]
async fn a_5xx_revocation_retries_with_backoff() {
    let server = MockServer::start().await;
    let endpoint = format!("{}/api/accounts/oauth/revoke", server.uri());
    discovery(&server, &endpoint).await;
    Mock::given(method("POST"))
        .and(path("/api/accounts/oauth/revoke"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/accounts/oauth/revoke"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .with_priority(2)
        .mount(&server)
        .await;

    revoker()
        .revoke(&credential(&server))
        .await
        .expect("the retry confirms revocation");
    server.verify().await;
}

#[tokio::test]
async fn a_4xx_revocation_stops_without_retrying() {
    let server = MockServer::start().await;
    let endpoint = format!("{}/api/accounts/oauth/revoke", server.uri());
    discovery(&server, &endpoint).await;
    Mock::given(method("POST"))
        .and(path("/api/accounts/oauth/revoke"))
        .respond_with(ResponseTemplate::new(400))
        .expect(1)
        .mount(&server)
        .await;

    let err = revoker()
        .revoke(&credential(&server))
        .await
        .expect_err("a 4xx is permanent");
    assert!(err.contains("HTTP 400"), "{err}");
    server.verify().await;
}

#[tokio::test]
async fn a_credential_without_a_refresh_token_needs_no_request() {
    let server = MockServer::start().await;
    let mut credential = credential(&server);
    credential.refresh_token = None;
    revoker()
        .revoke(&credential)
        .await
        .expect("there is no renewable session to revoke");
}

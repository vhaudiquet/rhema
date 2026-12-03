//! The SIWC browser flow against a wiremock issuer, with the test
//! playing the browser. The ID token is signed with a throwaway RSA key
//! whose public half the mock JWKS serves, so the flow's RS256 check
//! runs for real.

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jsonwebtoken::{Algorithm, EncodingKey, Header};
use rhema_provider::{InteractiveLogin, LoginSink, LoginUpdate};
use rhema_provider_chatgpt::{ChatGptCredential, ChatGptLogin, DEFAULT_SCOPE};
use tokio::sync::mpsc;
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// A throwaway 2048-bit RSA key. Test-only: it signs the ID tokens the
/// mock issuer returns.
const TEST_KEY: &str = r#"-----BEGIN PRIVATE KEY-----
MIIEvgIBADANBgkqhkiG9w0BAQEFAASCBKgwggSkAgEAAoIBAQDc7nEWKtJXhDEG
SJEZCFwERBNKzGw0NPT35n0u1Twvog7jmwLEvbNG0scitJmlVdNu6r3C2HsaaVnI
czOinxl+ammTYAl3Au3iPnZrR22onO8FqlUgSiJvmFZ6POJ7QCp0ZrdrR4mK8bjs
7CMm1pcywDd2bKi78bRDShjfDCCY6r31Xv5KZseRVjuwi8SYUhOUy4IBp2azyNSh
La5IADVwal06Vhx+y67KySapfl+dXdTQQ7LG6NzplH4FVhA99ng7b4cxRazfAeWw
fy+i2r9CL7rH4pwQrciBPsX4J4egANlk5Jt27OhhudUUUodPoct9MHWH1ABpH/xm
Jh20VjknAgMBAAECggEAbLWZCI7OjEib9NsNJnOiD2lN0t7OmUu7hCWyUDKVWFzW
FbGnBZbQWZeKa+3QsnWOQYQZFoB95muTRZpF/I1rtnP2+hDl510WH16b10LA1xhN
VozPMUG5Ow8K8j/2My5KFZebRhrft3Iki9PPoiMyJ8NEJy3lQwF2MSwLG+l0OrlQ
6k/wVVc0Cd2oY9e9glDOz3q1HqsAB/YLA7mt04Iz4z8wsFs3yqrgk/trVOHKdlFx
s2ufzT2/G2m0WVMymtv8kKnYYBoKJ7RJgfg02r9bS+ra5iWn8SG/CtqfnAm21iEQ
mbOme7BLpSrdJQ528SWromdDm55Ok89htP7XEnmGzQKBgQDw5K+EEiFMJKaPv3u/
9aB2WJEx0r7vkf7TR7Oz2b004vZWMim7kjc0Ir+ikRISD0/Uayl0rLoIiPMcbBN0
uGwCRa9YmcROqTUYDKQXr5WXtGWOcCf8xEv0EgmhEHqnN60gasGfdXLEQ/gKKfhR
Wvf1kYop6gavMjV76U7T1hnWhQKBgQDqyUlu+f4oouW5OhWyBKA2N74JoUI4uBH1
/8jeH8fOzT9Irwwki0d6CtI3mcMAaytUnt5+syGvOj6qqU3A/Mck37jIbSpd6hwh
zJE24SH6bLptr28oP7PkyoUgN0j0VawPvWqRuqKCmxBSoF4j8CxaFvSZALi8IG4l
xzmry9JOuwKBgQChVUeHeGz8hf9XfrLumR7io+Z6K97crDayYe8koMtrRCYfDHGO
whpevHcD9YzYs5CPf0XAcn4VgULw4iEVpv4Pd4Q8Hp+u3vxEIxMzGdFiTNtHTi45
x23nBL2WNWcv3sYAU/9hQFOgxrS0ee9o7TfsK5ERCT94znOrjVHR5i5f0QKBgQDp
oCPXLyGN1BJdTwQZoOq/KJaMRI99mwQcUkrRZLRQ/wFS1QRzNLiKI0xtES7uMrXq
PS/OyXbiQ0XqUg/R0nZjJc9ceOwoiXU22LVC86D47MpRrLkiRsk+B5uSpBCPONS+
0M/DdQCSj7QdVAB5KFspxh/cQ9CPOoIAS48CeQ2rUwKBgHox8SElMPfx1yFNvp6v
1cqh1z7cvWmp0ShentRPFVWLqQpWI398pO3LfHGsOvqt6HBcXlPdZ/hUdghQYRVg
KZZZoAF7KSja1KSM6S6jaEmWwJSwIyGjNExLy7A+Z4wfzKuF2pvT71U8a0aNjRg6
flQ8PBw4Kq15Ks81th8G7AWh
-----END PRIVATE KEY-----
"#;

/// The public half of [`TEST_KEY`], in the JWKS shape the flow fetches.
fn jwks() -> String {
    serde_json::json!({
        "keys": [{
            "kty": "RSA",
            "alg": "RS256",
            "use": "sig",
            "kid": "test-key-1",
            "n": "3O5xFirSV4QxBkiRGQhcBEQTSsxsNDT09-Z9LtU8L6IO45sCxL2zRtLHIrSZpVXTbuq9wth7GmlZyHMzop8Zfmppk2AJdwLt4j52a0dtqJzvBapVIEoib5hWejzie0AqdGa3a0eJivG47OwjJtaXMsA3dmyou_G0Q0oY3wwgmOq99V7-SmbHkVY7sIvEmFITlMuCAadms8jUoS2uSAA1cGpdOlYcfsuuyskmqX5fnV3U0EOyxujc6ZR-BVYQPfZ4O2-HMUWs3wHlsH8votq_Qi-6x-KcEK3IgT7F-CeHoADZZOSbduzoYbnVFFKHT6HLfTB1h9QAaR_8ZiYdtFY5Jw",
            "e": "AQAB"
        }]
    })
    .to_string()
}

/// An RS256 ID token for `audience`, bound to `nonce`.
fn id_token(issuer: &str, audience: &str, nonce: &str) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims = serde_json::json!({
        "iss": issuer,
        "aud": audience,
        "sub": "subject-9",
        "email": "user@example.com",
        "nonce": nonce,
        "exp": now + 3600,
        "iat": now,
    });
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("test-key-1".to_owned());
    jsonwebtoken::encode(
        &header,
        &claims,
        &EncodingKey::from_rsa_pem(TEST_KEY.as_bytes()).expect("the test key parses"),
    )
    .expect("the test token signs")
}

/// The token endpoint's answer: a fresh pair, the granted scopes, and
/// the ID token.
fn token_body(id_token: &str, scope: &str) -> String {
    serde_json::json!({
        "access_token": "new-access",
        "refresh_token": "new-refresh",
        "id_token": id_token,
        "expires_in": 3600,
        "scope": scope,
    })
    .to_string()
}

/// A reauthorization flow against `server`, on an ephemeral callback
/// port and without a browser. `with_client_id` stands in for a saved
/// credential's issued id, so the callback may omit it.
fn flow(server: &MockServer) -> ChatGptLogin {
    ChatGptLogin::new()
        .with_issuer(server.uri())
        .with_token_url(format!("{}/api/accounts/oauth/token", server.uri()))
        .with_jwks_url(format!("{}/.well-known/jwks.json", server.uri()))
        .with_client_id("test-client")
        .with_callback_port(0)
        .with_open_browser(false)
        .with_timeout(Duration::from_secs(5))
}

/// A first registration flow: no issued id, dynamic client id.
fn registration_flow(server: &MockServer) -> ChatGptLogin {
    ChatGptLogin::new()
        .with_issuer(server.uri())
        .with_token_url(format!("{}/api/accounts/oauth/token", server.uri()))
        .with_jwks_url(format!("{}/.well-known/jwks.json", server.uri()))
        .with_callback_port(0)
        .with_open_browser(false)
        .with_timeout(Duration::from_secs(5))
}

/// Spawns the flow and hands back the update receiver.
fn spawn(flow: ChatGptLogin) -> mpsc::UnboundedReceiver<LoginUpdate> {
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut sink = ChannelSink(tx);
        flow.run(&mut sink).await;
    });
    rx
}

/// A sink forwarding every update to the test's channel.
struct ChannelSink(mpsc::UnboundedSender<LoginUpdate>);

impl LoginSink for ChannelSink {
    fn update(&mut self, update: LoginUpdate) {
        let _ = self.0.send(update);
    }
}

/// The instruction URL's query parameters.
fn params(update: &LoginUpdate) -> Option<HashMap<String, String>> {
    let LoginUpdate::Instruct(instruction) = update else {
        return None;
    };
    let url = reqwest::Url::parse(instruction.url.as_deref()?).ok()?;
    Some(url.query_pairs().into_owned().collect())
}

/// Reads the instruction and its parameters.
async fn instruction(updates: &mut mpsc::UnboundedReceiver<LoginUpdate>) -> LoginUpdate {
    tokio::time::timeout(Duration::from_secs(5), updates.recv())
        .await
        .expect("the instruction arrives")
        .expect("the flow is alive")
}

/// Waits for the terminal update.
async fn terminal(updates: &mut mpsc::UnboundedReceiver<LoginUpdate>) -> LoginUpdate {
    loop {
        let update = tokio::time::timeout(Duration::from_secs(5), updates.recv())
            .await
            .expect("the flow finishes")
            .expect("the channel stays open until the flow returns");
        match update {
            LoginUpdate::Completed(_) | LoginUpdate::Failed(_) => return update,
            LoginUpdate::Instruct(_) | LoginUpdate::Waiting(_) => {}
        }
    }
}

/// The callback port the instruction's redirect names.
fn callback_port(params: &HashMap<String, String>) -> u16 {
    reqwest::Url::parse(params.get("redirect_uri").expect("redirect"))
        .expect("the redirect parses")
        .port()
        .expect("the callback port is there")
}

#[tokio::test]
async fn the_flow_captures_the_browser_callback_and_reports_the_credential() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/.well-known/jwks.json"))
        .respond_with(ResponseTemplate::new(200).set_body_string(jwks()))
        .expect(1)
        .mount(&server)
        .await;

    let mut updates = spawn(flow(&server));
    let first = instruction(&mut updates).await;
    let params = params(&first).expect("the URL has a query");
    let state = params.get("state").expect("state").clone();
    let nonce = params.get("nonce").expect("nonce").clone();
    assert_eq!(
        params.get("client_id").map(String::as_str),
        Some("test-client")
    );
    assert_eq!(
        params.get("agent_name_hint"),
        None,
        "reauthorization omits the registration hint"
    );
    assert_eq!(params.get("scope").map(String::as_str), Some(DEFAULT_SCOPE));
    assert_eq!(
        params.get("resource").map(String::as_str),
        Some("https://api.openai.com/v1")
    );
    let host_id = params.get("ext_agent_host_id").expect("host id").clone();
    assert!(host_id.starts_with("urn:uuid:"), "{host_id}");
    assert_eq!(
        params.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );
    let port = callback_port(&params);

    let token = id_token(&server.uri(), "test-client", &nonce);
    Mock::given(method("POST"))
        .and(path("/api/accounts/oauth/token"))
        .and(body_string_contains("grant_type=authorization_code"))
        .and(body_string_contains("code=test-code"))
        .and(body_string_contains("client_id=test-client"))
        .and(body_string_contains("code_verifier="))
        .and(body_string_contains(
            "resource=https%3A%2F%2Fapi.openai.com%2Fv1",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_string(token_body(
            &token,
            "chatgpt.tokens.use.direct email offline_access openid profile resource.invoke",
        )))
        .expect(1)
        .mount(&server)
        .await;

    // The browser's redirect: the flow answers after the exchange.
    let response = reqwest::get(format!(
        "http://127.0.0.1:{port}/auth/callback?code=test-code&state={state}&client_id=test-client"
    ))
    .await
    .expect("the callback connects");
    assert_eq!(response.status(), 200);
    let page = response.text().await.unwrap();
    assert!(page.contains("Signed in"), "{page}");

    let LoginUpdate::Completed(json) = terminal(&mut updates).await else {
        panic!("the flow completes");
    };
    let credential = ChatGptCredential::parse(&json);
    assert_eq!(credential.access_token, "new-access");
    assert_eq!(credential.refresh_token.as_deref(), Some("new-refresh"));
    assert_eq!(credential.id_token.as_deref(), Some(token.as_str()));
    assert_eq!(credential.client_id.as_deref(), Some("test-client"));
    assert_eq!(
        credential.ext_agent_host_id.as_deref(),
        Some(host_id.as_str())
    );
    assert_eq!(credential.issuer.as_deref(), Some(server.uri().as_str()));
    assert_eq!(credential.subject.as_deref(), Some("subject-9"));
    assert_eq!(credential.email.as_deref(), Some("user@example.com"));
    assert!(
        credential
            .scopes
            .iter()
            .any(|scope| scope == "chatgpt.tokens.use.direct")
    );
    assert!(credential.expires_at.is_some());
    assert!(credential.saved_at.is_some());
    server.verify().await;
}

#[tokio::test]
async fn a_first_registration_keeps_the_issued_callback_client_id() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/.well-known/jwks.json"))
        .respond_with(ResponseTemplate::new(200).set_body_string(jwks()))
        .expect(1)
        .mount(&server)
        .await;

    let mut updates = spawn(registration_flow(&server));
    let first = instruction(&mut updates).await;
    let params = params(&first).expect("the URL has a query");
    let state = params.get("state").expect("state").clone();
    let nonce = params.get("nonce").expect("nonce").clone();
    assert_eq!(
        params.get("client_id").map(String::as_str),
        Some("dynamic_agent_client")
    );
    assert_eq!(
        params.get("agent_name_hint").map(String::as_str),
        Some("rhema")
    );
    let host_id = params.get("ext_agent_host_id").expect("host id").clone();
    let port = callback_port(&params);

    let token = id_token(&server.uri(), "oaiapp_123", &nonce);
    Mock::given(method("POST"))
        .and(path("/api/accounts/oauth/token"))
        .and(body_string_contains("client_id=oaiapp_123"))
        .respond_with(ResponseTemplate::new(200).set_body_string(token_body(
            &token,
            "chatgpt.tokens.use.direct openid profile email offline_access resource.invoke",
        )))
        .expect(1)
        .mount(&server)
        .await;

    let response = reqwest::get(format!(
        "http://127.0.0.1:{port}/auth/callback?code=test-code&state={state}&client_id=oaiapp_123"
    ))
    .await
    .expect("the callback connects");
    assert_eq!(response.status(), 200);

    let LoginUpdate::Completed(json) = terminal(&mut updates).await else {
        panic!("the flow completes");
    };
    let credential = ChatGptCredential::parse(&json);
    assert_eq!(credential.client_id.as_deref(), Some("oaiapp_123"));
    assert_eq!(
        credential.ext_agent_host_id.as_deref(),
        Some(host_id.as_str())
    );
    server.verify().await;
}

#[tokio::test]
async fn a_grant_without_the_direct_scope_is_refused() {
    let server = MockServer::start().await;
    // The scope check runs before the JWKS fetch, so this test mounts no
    // JWKS route: reaching it would fail the exchange differently.
    let mut updates = spawn(flow(&server));
    let first = instruction(&mut updates).await;
    let params = params(&first).expect("the URL has a query");
    let state = params.get("state").expect("state").clone();
    let nonce = params.get("nonce").expect("nonce").clone();
    let port = callback_port(&params);

    let token = id_token(&server.uri(), "test-client", &nonce);
    Mock::given(method("POST"))
        .and(path("/api/accounts/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_string(token_body(
            &token,
            "openid profile email offline_access resource.invoke",
        )))
        .expect(1)
        .mount(&server)
        .await;

    let response = reqwest::get(format!(
        "http://127.0.0.1:{port}/auth/callback?code=test-code&state={state}"
    ))
    .await
    .expect("the callback connects");
    assert_eq!(response.status(), 500);

    let LoginUpdate::Failed(message) = terminal(&mut updates).await else {
        panic!("the flow fails");
    };
    assert!(message.contains("chatgpt.tokens.use.direct"), "{message}");
}

#[tokio::test]
async fn an_id_token_for_another_audience_is_refused() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/.well-known/jwks.json"))
        .respond_with(ResponseTemplate::new(200).set_body_string(jwks()))
        .expect(1)
        .mount(&server)
        .await;

    let mut updates = spawn(flow(&server));
    let first = instruction(&mut updates).await;
    let params = params(&first).expect("the URL has a query");
    let state = params.get("state").expect("state").clone();
    let nonce = params.get("nonce").expect("nonce").clone();
    let port = callback_port(&params);

    let token = id_token(&server.uri(), "someone-else", &nonce);
    Mock::given(method("POST"))
        .and(path("/api/accounts/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_string(token_body(
            &token,
            "chatgpt.tokens.use.direct openid profile email offline_access resource.invoke",
        )))
        .expect(1)
        .mount(&server)
        .await;

    let response = reqwest::get(format!(
        "http://127.0.0.1:{port}/auth/callback?code=test-code&state={state}"
    ))
    .await
    .expect("the callback connects");
    assert_eq!(response.status(), 500);

    let LoginUpdate::Failed(message) = terminal(&mut updates).await else {
        panic!("the flow fails");
    };
    assert!(message.contains("verification"), "{message}");
}

#[tokio::test]
async fn an_id_token_with_another_nonce_is_refused() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/.well-known/jwks.json"))
        .respond_with(ResponseTemplate::new(200).set_body_string(jwks()))
        .expect(1)
        .mount(&server)
        .await;

    let mut updates = spawn(flow(&server));
    let first = instruction(&mut updates).await;
    let params = params(&first).expect("the URL has a query");
    let state = params.get("state").expect("state").clone();
    let port = callback_port(&params);

    let token = id_token(&server.uri(), "test-client", "not-this-nonce");
    Mock::given(method("POST"))
        .and(path("/api/accounts/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_string(token_body(
            &token,
            "chatgpt.tokens.use.direct openid profile email offline_access resource.invoke",
        )))
        .expect(1)
        .mount(&server)
        .await;

    let response = reqwest::get(format!(
        "http://127.0.0.1:{port}/auth/callback?code=test-code&state={state}"
    ))
    .await
    .expect("the callback connects");
    assert_eq!(response.status(), 500);

    let LoginUpdate::Failed(message) = terminal(&mut updates).await else {
        panic!("the flow fails");
    };
    assert!(message.contains("nonce"), "{message}");
}

#[tokio::test]
async fn a_saved_credential_reauths_with_its_client_host_and_hints() {
    let server = MockServer::start().await;
    let saved = ChatGptCredential {
        access_token: "old-access".into(),
        id_token: Some("old-id".into()),
        email: Some("user@example.com".into()),
        client_id: Some("test-client".into()),
        ext_agent_host_id: Some("urn:uuid:saved".into()),
        subject: Some("subject-9".into()),
        ..ChatGptCredential::default()
    };
    let mut updates = spawn(flow(&server).with_saved_credential(saved.to_json()));
    let first = instruction(&mut updates).await;
    let params = params(&first).expect("the URL has a query");
    assert_eq!(
        params.get("client_id").map(String::as_str),
        Some("test-client")
    );
    assert_eq!(
        params.get("ext_agent_host_id").map(String::as_str),
        Some("urn:uuid:saved")
    );
    assert_eq!(
        params.get("id_token_hint").map(String::as_str),
        Some("old-id")
    );
    assert_eq!(
        params.get("login_hint").map(String::as_str),
        Some("user@example.com")
    );
    assert_eq!(params.get("agent_name_hint"), None);
}

#[tokio::test]
async fn the_host_id_passed_by_the_frontend_wins_over_the_credential_copy() {
    let server = MockServer::start().await;
    let saved = ChatGptCredential {
        access_token: "old-access".into(),
        client_id: Some("test-client".into()),
        ext_agent_host_id: Some("urn:uuid:saved".into()),
        ..ChatGptCredential::default()
    };
    let mut updates = spawn(
        flow(&server)
            .with_saved_credential(saved.to_json())
            .with_ext_agent_host_id("urn:uuid:host-wide"),
    );
    let first = instruction(&mut updates).await;
    let params = params(&first).expect("the URL has a query");
    assert_eq!(
        params.get("ext_agent_host_id").map(String::as_str),
        Some("urn:uuid:host-wide")
    );
}

#[tokio::test]
async fn a_reauth_that_lands_on_another_subject_is_refused() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/.well-known/jwks.json"))
        .respond_with(ResponseTemplate::new(200).set_body_string(jwks()))
        .expect(1)
        .mount(&server)
        .await;

    let saved = ChatGptCredential {
        access_token: "old-access".into(),
        client_id: Some("test-client".into()),
        ext_agent_host_id: Some("urn:uuid:saved".into()),
        subject: Some("another-subject".into()),
        ..ChatGptCredential::default()
    };
    let mut updates = spawn(flow(&server).with_saved_credential(saved.to_json()));
    let first = instruction(&mut updates).await;
    let params = params(&first).expect("the URL has a query");
    let state = params.get("state").expect("state").clone();
    let nonce = params.get("nonce").expect("nonce").clone();
    let port = callback_port(&params);

    let token = id_token(&server.uri(), "test-client", &nonce);
    Mock::given(method("POST"))
        .and(path("/api/accounts/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_string(token_body(
            &token,
            "chatgpt.tokens.use.direct openid profile email offline_access resource.invoke",
        )))
        .expect(1)
        .mount(&server)
        .await;

    let response = reqwest::get(format!(
        "http://127.0.0.1:{port}/auth/callback?code=test-code&state={state}"
    ))
    .await
    .expect("the callback connects");
    assert_eq!(response.status(), 500);

    let LoginUpdate::Failed(message) = terminal(&mut updates).await else {
        panic!("the flow fails");
    };
    assert!(message.contains("different account"), "{message}");
}

#[tokio::test]
async fn a_registration_without_an_issued_client_id_is_incomplete() {
    let server = MockServer::start().await;
    // No token mock: the dynamic placeholder must be rejected before
    // any exchange.
    let mut updates = spawn(registration_flow(&server));
    let first = instruction(&mut updates).await;
    let params = params(&first).expect("the URL has a query");
    let state = params.get("state").expect("state").clone();
    let port = callback_port(&params);

    let response = reqwest::get(format!(
        "http://127.0.0.1:{port}/auth/callback?code=test-code&state={state}&client_id=dynamic_agent_client"
    ))
    .await
    .expect("the callback connects");
    assert_eq!(response.status(), 500);

    let LoginUpdate::Failed(message) = terminal(&mut updates).await else {
        panic!("the flow fails");
    };
    assert!(message.contains("dynamic placeholder"), "{message}");
}

#[tokio::test]
async fn a_mismatched_state_is_refused_without_exchanging_the_code() {
    let server = MockServer::start().await;
    // No token mock: an exchange attempt would be a 404 and a
    // different error; the state check must fail first.
    let mut updates = spawn(flow(&server));
    let first = instruction(&mut updates).await;
    let params = params(&first).expect("the URL has a query");
    let port = callback_port(&params);

    let response = reqwest::get(format!(
        "http://127.0.0.1:{port}/auth/callback?code=x&state=wrong"
    ))
    .await
    .expect("the callback connects");
    assert_eq!(response.status(), 400);

    let LoginUpdate::Failed(message) = terminal(&mut updates).await else {
        panic!("a wrong state must not complete");
    };
    assert!(
        message.contains("state"),
        "the failure names the state check"
    );
}

#[tokio::test]
async fn a_provider_refusal_is_reported_inline() {
    let server = MockServer::start().await;
    let mut updates = spawn(flow(&server));
    let first = instruction(&mut updates).await;
    let params = params(&first).expect("the URL has a query");
    let state = params.get("state").expect("state");
    let port = callback_port(&params);

    let response = reqwest::get(format!(
        "http://127.0.0.1:{port}/auth/callback?error=access_denied&error_description=no+seat&state={state}"
    ))
    .await
    .expect("the callback connects");
    assert_eq!(response.status(), 400);

    let LoginUpdate::Failed(message) = terminal(&mut updates).await else {
        panic!("a refusal must not complete");
    };
    assert!(message.contains("access_denied"), "{message}");
    assert!(message.contains("no seat"), "{message}");
}

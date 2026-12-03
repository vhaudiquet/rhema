//! The browser OAuth flow behind [`ChatGptLogin`]: Sign in with
//! ChatGPT (SIWC) for open-source clients, the documented way to use a
//! ChatGPT plan from a locally hosted app.
//!
//! The flow is OpenAI's authorization-code grant with PKCE. It captures
//! the `client_id` OpenAI issues on the callback (the response redirects
//! to `http://127.0.0.1:1455/auth/callback?code=…&client_id=…`), never
//! sends `dynamic_agent_client` to the token endpoint, and saves that
//! issued id with the tokens. The frontend passes one opaque
//! `ext_agent_host_id` for the host and sends it on every authorization
//! request; a later sign-in reuses the saved client id and ID token as
//! `id_token_hint` and `login_hint`. The returned ID token is verified
//! against the issuer's JWKS (RS256, issuer, audience, expiry, nonce)
//! before its subject is trusted.
//!
//! Scope is read from the token response. `chatgpt.tokens.use.direct` is
//! required: without it the account cannot use its plan through the
//! Responses API, so the flow fails and names the missing permission
//! instead of storing a credential that cannot call.
//!
//! Cancellation is dropping the task. The listener and any held
//! callback close with it. The stable port ([`CALLBACK_PORT`], falling
//! back to [`CALLBACK_FALLBACK_PORT`]) is what the client's redirect
//! allow-list names; a browser on another machine needs that port
//! forwarded (`ssh -L 1455:localhost:1455 …`), and the instruction says
//! so.

use std::time::Duration;

use base64::Engine;
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use rand::Rng;
use reqwest::Url;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use rhema_core::provider::ProviderError;
use rhema_provider::{InteractiveLogin, LoginInstruction, LoginSink, LoginUpdate};

use crate::credential::ChatGptCredential;

/// The client id a fresh registration starts with. OpenAI replaces it
/// with an issued id on the callback; this value is never sent to the
/// token endpoint or saved.
pub const DYNAMIC_CLIENT_ID: &str = "dynamic_agent_client";

/// The issuer's origin.
pub const DEFAULT_ISSUER: &str = "https://auth.openai.com";

/// The issuer's token endpoint.
pub const DEFAULT_TOKEN_URL: &str = "https://auth.openai.com/api/accounts/oauth/token";

/// The API the credential calls, sent as the OAuth `resource` on the
/// authorization and token requests.
pub const DEFAULT_RESOURCE: &str = "https://api.openai.com/v1";

/// The scopes the flow asks for: identity claims, an offline refresh
/// token, the resource permission, and the one that lets the account
/// use its ChatGPT plan.
pub const DEFAULT_SCOPE: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";

/// The app name the first registration shows the user. Sent only as
/// `agent_name_hint` on a dynamic registration, never on reauth.
pub const AGENT_NAME: &str = "rhema";

/// The granted scope that allows plan usage through the Responses API.
pub const DIRECT_SCOPE: &str = "chatgpt.tokens.use.direct";

/// The loopback callback port the client's redirect allow-list names.
pub const CALLBACK_PORT: u16 = 1455;

/// The registered fallback when [`CALLBACK_PORT`] is taken.
pub const CALLBACK_FALLBACK_PORT: u16 = 1457;

/// The callback path.
const CALLBACK_PATH: &str = "/auth/callback";

/// How long the flow waits for the browser.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(600);

/// A fresh opaque host id for a host's first sign-in. The frontend
/// stores it beside its own config and passes it back through
/// [`ChatGptLogin::with_ext_agent_host_id`] on every later sign-in;
/// OpenAI asks for one stable value per host, not one per credential.
pub fn new_host_id() -> String {
    use std::fmt::Write;
    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    // RFC 4122 version 4, variant 1: the UUID the docs' credential
    // record shows under `urn:uuid:...`.
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let (a, rest) = bytes.split_at(4);
    let (b, rest) = rest.split_at(2);
    let (c, rest) = rest.split_at(2);
    let (d, e) = rest.split_at(2);
    let mut value = String::from("urn:uuid:");
    let _ = write!(value, "{:02x}{:02x}{:02x}{:02x}", a[0], a[1], a[2], a[3]);
    let _ = write!(value, "-{:02x}{:02x}", b[0], b[1]);
    let _ = write!(value, "-{:02x}{:02x}", c[0], c[1]);
    let _ = write!(value, "-{:02x}{:02x}", d[0], d[1]);
    let _ = write!(
        value,
        "-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        e[0], e[1], e[2], e[3], e[4], e[5]
    );
    value
}

/// The SIWC authorization-code flow with PKCE, producing the JSON
/// credential a [`crate::ChatGptProvider`] runs on.
#[derive(Debug)]
pub struct ChatGptLogin {
    issuer: String,
    /// The issued client id a saved credential carries, when this is a
    /// re-authorization. `None` starts a fresh dynamic registration.
    client_id: Option<String>,
    token_url: String,
    jwks_url: String,
    /// The stable host id sent on every authorization request. `None`
    /// adopts the saved credential's id (an upgrade from per-credential
    /// storage), then generates one for the caller to persist.
    host_id: Option<String>,
    /// A previously saved credential, for `id_token_hint`, `login_hint`,
    /// and the client id the refresh and exchange must reuse.
    saved: Option<ChatGptCredential>,
    /// `None` tries [`CALLBACK_PORT`] then
    /// [`CALLBACK_FALLBACK_PORT`]; `Some(0)` binds an ephemeral port.
    callback_port: Option<u16>,
    open_browser: bool,
    timeout: Duration,
    http: reqwest::Client,
}

impl ChatGptLogin {
    /// A flow against [`DEFAULT_ISSUER`], registering a fresh client.
    pub fn new() -> Self {
        Self {
            issuer: DEFAULT_ISSUER.to_owned(),
            client_id: None,
            token_url: DEFAULT_TOKEN_URL.to_owned(),
            jwks_url: format!("{DEFAULT_ISSUER}/.well-known/jwks.json"),
            host_id: None,
            saved: None,
            callback_port: None,
            open_browser: true,
            timeout: DEFAULT_TIMEOUT,
            http: http_client(),
        }
    }

    /// Targets `issuer` instead of [`DEFAULT_ISSUER`] (trailing slashes
    /// trimmed). The token and JWKS endpoints follow the issuer unless
    /// [`Self::with_token_url`] or [`Self::with_jwks_url`] named
    /// another. A test seam: production code never calls this.
    pub fn with_issuer(mut self, issuer: impl Into<String>) -> Self {
        self.issuer = issuer.into().trim_end_matches('/').to_owned();
        if self.token_url == DEFAULT_TOKEN_URL {
            self.token_url = format!("{}/api/accounts/oauth/token", self.issuer);
        }
        if self.jwks_url == format!("{DEFAULT_ISSUER}/.well-known/jwks.json") {
            self.jwks_url = format!("{}/.well-known/jwks.json", self.issuer);
        }
        self
    }

    /// Sends `client_id` as the issued client id, skipping the callback
    /// dance that would capture it. A test seam: production code starts
    /// from [`DYNAMIC_CLIENT_ID`] and reads the issued id off the
    /// callback.
    pub fn with_client_id(mut self, client_id: impl Into<String>) -> Self {
        self.client_id = Some(client_id.into());
        self
    }

    /// Exchanges at `token_url` instead of [`DEFAULT_TOKEN_URL`]. A
    /// test seam: production code never calls this.
    pub fn with_token_url(mut self, token_url: impl Into<String>) -> Self {
        self.token_url = token_url.into().trim_end_matches('/').to_owned();
        self
    }

    /// Verifies ID tokens against `jwks_url` instead of the issuer's
    /// own JWKS. A test seam: production code never calls this.
    pub fn with_jwks_url(mut self, jwks_url: impl Into<String>) -> Self {
        self.jwks_url = jwks_url.into();
        self
    }

    /// Sends `host_id` as `ext_agent_host_id`. The caller stores one
    /// value for the host and passes it on every sign-in, whatever
    /// credential the sign-in uses.
    pub fn with_ext_agent_host_id(mut self, host_id: impl Into<String>) -> Self {
        self.host_id = Some(host_id.into());
        self
    }

    /// Re-authorizes a saved credential: its issued client id, host id,
    /// ID token, and email drive the request, and its refresh token is
    /// not needed here (the authorization code grant mints new tokens).
    /// A credential without a token is ignored.
    pub fn with_saved_credential(mut self, credential: impl AsRef<str>) -> Self {
        let parsed = ChatGptCredential::parse(credential.as_ref());
        if !parsed.access_token.is_empty() {
            self.saved = Some(parsed);
        }
        self
    }

    /// Binds `port` instead of trying the registered pair; `0` binds an
    /// ephemeral one. A test seam: production code never calls this.
    pub fn with_callback_port(mut self, port: u16) -> Self {
        self.callback_port = Some(port);
        self
    }

    /// Whether the flow opens the authorization URL in the platform's
    /// browser. On by default; a test or a headless host turns it off.
    pub fn with_open_browser(mut self, open: bool) -> Self {
        self.open_browser = open;
        self
    }

    /// Bounds the wait for the browser. A test seam: production never
    /// calls this.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Binds the callback listener.
    async fn bind(&self) -> Result<TcpListener, String> {
        if let Some(port) = self.callback_port {
            return TcpListener::bind(("127.0.0.1", port))
                .await
                .map_err(|err| format!("cannot listen on 127.0.0.1:{port}: {err}"));
        }
        match TcpListener::bind(("127.0.0.1", CALLBACK_PORT)).await {
            Ok(listener) => Ok(listener),
            Err(err) if err.kind() == std::io::ErrorKind::AddrInUse => {
                TcpListener::bind(("127.0.0.1", CALLBACK_FALLBACK_PORT))
                    .await
                    .map_err(|fallback| {
                        format!(
                            "cannot listen on 127.0.0.1:{CALLBACK_PORT} or \
                             127.0.0.1:{CALLBACK_FALLBACK_PORT} (another sign-in \
                             may be running): {fallback}"
                        )
                    })
            }
            Err(err) => Err(format!("cannot listen on 127.0.0.1:{CALLBACK_PORT}: {err}")),
        }
    }

    /// Exchanges an authorization code for the credential. The ID token
    /// is verified before its subject is trusted, and the granted scopes
    /// must include [`DIRECT_SCOPE`].
    async fn exchange(
        &self,
        code: &str,
        redirect_uri: &str,
        verifier: &str,
        client_id: &str,
        host_id: &str,
        nonce: &str,
    ) -> Result<ChatGptCredential, ProviderError> {
        let response = self
            .http
            .post(&self.token_url)
            .header(reqwest::header::ACCEPT, "application/json")
            .form(&[
                ("grant_type", "authorization_code"),
                ("client_id", client_id),
                ("code", code),
                ("redirect_uri", redirect_uri),
                ("code_verifier", verifier),
                ("resource", DEFAULT_RESOURCE),
            ])
            // A bounded exchange, not a stream.
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .map_err(network_error)?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(api_error(status, &text));
        }
        let parsed: crate::credential::TokenResponse =
            serde_json::from_str(&text).map_err(|err| ProviderError::Api {
                message: format!("malformed ChatGPT token response: {err}"),
                status: None,
            })?;
        if parsed.access_token.is_empty() {
            return Err(ProviderError::Api {
                message: "the ChatGPT token response carries no access token".to_owned(),
                status: None,
            });
        }
        let Some(id_token) = parsed.id_token.clone() else {
            return Err(ProviderError::Api {
                message: "the ChatGPT token response carries no ID token".to_owned(),
                status: None,
            });
        };
        let scopes: Vec<String> = parsed
            .scope
            .as_deref()
            .unwrap_or_default()
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        if !scopes.iter().any(|scope| scope == DIRECT_SCOPE) {
            return Err(ProviderError::Api {
                message: format!(
                    "ChatGPT plan usage is not enabled for this account: the token \
                     lacks the {DIRECT_SCOPE} permission. Enable plan usage for this \
                     app, or use an API-key provider for API billing."
                ),
                status: None,
            });
        }
        let claims = validate_id_token(
            &self.http,
            &self.jwks_url,
            &id_token,
            &self.issuer,
            client_id,
            nonce,
        )
        .await?;
        let mut credential = ChatGptCredential::from_exchange(
            parsed,
            scopes,
            self.issuer.clone(),
            client_id.to_owned(),
            host_id.to_owned(),
        );
        credential.subject = Some(claims.sub);
        credential.email = credential.email.or(claims.email);
        Ok(credential)
    }

    /// The flow proper; every failure is one `Failed` update.
    async fn flow(&self, sink: &mut dyn LoginSink) -> Result<(), String> {
        let listener = self.bind().await?;
        let port = listener
            .local_addr()
            .map_err(|err| format!("cannot read the callback address: {err}"))?
            .port();
        let redirect_uri = format!("http://127.0.0.1:{port}{CALLBACK_PATH}");
        let pkce = Pkce::generate();
        let state = random_token();
        let nonce = random_token();
        let saved = self.saved.as_ref();
        let expected_client_id = self
            .client_id
            .clone()
            .or_else(|| saved.and_then(|credential| credential.client_id.clone()));
        let host_id = self
            .host_id
            .clone()
            .or_else(|| saved.and_then(|credential| credential.ext_agent_host_id.clone()))
            .unwrap_or_else(new_host_id);
        let request_client_id = expected_client_id
            .clone()
            .unwrap_or_else(|| DYNAMIC_CLIENT_ID.to_owned());
        let url = authorize_url(Authorization {
            issuer: &self.issuer,
            client_id: &request_client_id,
            redirect_uri: &redirect_uri,
            challenge: &pkce.challenge,
            state: &state,
            nonce: &nonce,
            host_id: &host_id,
            saved,
        })?;
        sink.update(LoginUpdate::Instruct(LoginInstruction {
            text: format!(
                "open this URL in a browser and sign in with ChatGPT. If the \
                 browser runs on another machine, forward port {port} back \
                 here first, for example ssh -L {port}:localhost:{port} <host>"
            ),
            url: Some(url.clone()),
            code: None,
        }));
        if self.open_browser {
            open_browser(&url);
        }
        sink.update(LoginUpdate::Waiting(
            "waiting for the browser to finish signing in".to_owned(),
        ));

        let (code, callback_client_id, mut callback) = tokio::time::timeout(
            self.timeout,
            wait_for_callback(listener, &state, expected_client_id.as_deref()),
        )
        .await
        .map_err(|_| "the sign-in timed out before the browser returned".to_owned())??;

        let issued_client_id = expected_client_id.or(callback_client_id).ok_or_else(|| {
            "the ChatGPT callback carried no client_id; the sign-in cannot be \
                 bound to an issued client"
                .to_owned()
        })?;
        if issued_client_id == DYNAMIC_CLIENT_ID {
            respond(
                &mut callback,
                500,
                "Sign-in failed",
                "OpenAI did not issue a client id for this registration.",
            )
            .await;
            return Err(
                "the ChatGPT callback returned the dynamic placeholder instead of an issued \
                 client id"
                    .to_owned(),
            );
        }
        match self
            .exchange(
                &code,
                &redirect_uri,
                &pkce.verifier,
                &issued_client_id,
                &host_id,
                &nonce,
            )
            .await
        {
            Ok(credential) => {
                // A returning sign-in must land on the same account the
                // saved registration belongs to.
                if let Some(saved_subject) = saved.and_then(|saved| saved.subject.as_deref())
                    && credential.subject.as_deref() != Some(saved_subject)
                {
                    respond(
                        &mut callback,
                        500,
                        "Sign-in failed",
                        "The signed-in ChatGPT account does not match the saved sign-in.",
                    )
                    .await;
                    return Err(
                        "the ChatGPT ID token names a different account than the saved sign-in"
                            .to_owned(),
                    );
                }
                respond(
                    &mut callback,
                    200,
                    "Signed in to ChatGPT",
                    "You can close this tab and return to rhema.",
                )
                .await;
                sink.update(LoginUpdate::Completed(credential.to_json()));
                Ok(())
            }
            Err(err) => {
                respond(&mut callback, 500, "Sign-in failed", &err.to_string()).await;
                Err(err.to_string())
            }
        }
    }
}

impl Default for ChatGptLogin {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait::async_trait]
impl InteractiveLogin for ChatGptLogin {
    async fn run(&self, sink: &mut dyn LoginSink) {
        if let Err(message) = self.flow(sink).await {
            sink.update(LoginUpdate::Failed(message));
        }
    }
}

/// The login's HTTP client: the shared bounded connect and name
/// lookup, with the client's own user agent, so the token endpoint sees
/// rhema rather than reqwest.
fn http_client() -> reqwest::Client {
    rhema_provider::http::client_builder()
        .user_agent(format!("rhema/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .expect("the shared client builder is valid")
}

/// The PKCE pair: the secret verifier and the S256 challenge the
/// authorization URL carries.
struct Pkce {
    verifier: String,
    challenge: String,
}

impl Pkce {
    /// A fresh 64-byte verifier and its challenge.
    fn generate() -> Self {
        let mut bytes = [0u8; 64];
        rand::rng().fill_bytes(&mut bytes);
        let verifier = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
        let challenge = s256_challenge(&verifier);
        Self {
            verifier,
            challenge,
        }
    }
}

/// `BASE64URL(SHA256(verifier))`, no padding.
fn s256_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)
}

/// A 32-byte URL-safe token, used as the OAuth `state` and the
/// conversation's prompt-cache key.
pub(crate) fn random_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// The claims of the ID token this flow trusts. `jsonwebtoken` checks
/// the signature, issuer, audience, and expiry; this type carries the
/// subject and the display email.
#[derive(Debug, serde::Deserialize)]
struct IdClaims {
    /// The account identity, stable across sign-ins.
    sub: String,
    /// The account email, when the issuer includes it.
    #[serde(default)]
    email: Option<String>,
    /// The per-attempt nonce the authorization request carried.
    #[serde(default)]
    nonce: Option<String>,
}

/// Verifies an ID token against the issuer's JWKS.
///
/// The signature is RS256 (`alg` must say so; `alg: none` and HMAC
/// confusion are rejected before a key is chosen), and the token must
/// name the issuer and the issued client id as its audience, be
/// unexpired, and carry a `sub`. A one-minute leeway covers clock skew
/// between this host and the issuer.
async fn validate_id_token(
    http: &reqwest::Client,
    jwks_url: &str,
    token: &str,
    issuer: &str,
    audience: &str,
    expected_nonce: &str,
) -> Result<IdClaims, ProviderError> {
    let response = http
        .get(jwks_url)
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(network_error)?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(api_error(status, &text));
    }
    let jwks: JwkSet = serde_json::from_str(&text).map_err(|err| ProviderError::Api {
        message: format!("malformed ChatGPT JWKS: {err}"),
        status: None,
    })?;
    let header = jsonwebtoken::decode_header(token).map_err(|err| ProviderError::Api {
        message: format!("the ChatGPT ID token has no readable header: {err}"),
        status: None,
    })?;
    if header.alg != Algorithm::RS256 {
        return Err(ProviderError::Api {
            message: format!(
                "the ChatGPT ID token names {:?}; only RS256 is accepted",
                header.alg
            ),
            status: None,
        });
    }
    let Some(kid) = header.kid else {
        return Err(ProviderError::Api {
            message: "the ChatGPT ID token names no signing key".to_owned(),
            status: None,
        });
    };
    let Some(jwk) = jwks.find(&kid) else {
        return Err(ProviderError::Api {
            message: format!("the ChatGPT JWKS has no key {kid}"),
            status: None,
        });
    };
    let key = DecodingKey::from_jwk(jwk).map_err(|err| ProviderError::Api {
        message: format!("the ChatGPT JWKS key {kid} is unusable: {err}"),
        status: None,
    })?;
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_issuer(&[issuer]);
    validation.set_audience(&[audience]);
    validation.leeway = 60;
    let data = jsonwebtoken::decode::<IdClaims>(token, &key, &validation).map_err(|err| {
        ProviderError::Api {
            message: format!("the ChatGPT ID token failed verification: {err}"),
            status: None,
        }
    })?;
    if data.claims.nonce.as_deref() != Some(expected_nonce) {
        return Err(ProviderError::Api {
            message: "the ChatGPT ID token did not echo this sign-in's nonce".to_owned(),
            status: None,
        });
    }
    if data.claims.sub.trim().is_empty() {
        return Err(ProviderError::Api {
            message: "the ChatGPT ID token carries no subject".to_owned(),
            status: None,
        });
    }
    Ok(data.claims)
}

/// Everything one authorization request carries.
struct Authorization<'a> {
    issuer: &'a str,
    client_id: &'a str,
    redirect_uri: &'a str,
    challenge: &'a str,
    state: &'a str,
    nonce: &'a str,
    host_id: &'a str,
    saved: Option<&'a ChatGptCredential>,
}

/// Builds the authorization URL. A saved credential adds the
/// re-authorization hints; the client id is the issued one when known
/// and the dynamic placeholder otherwise.
fn authorize_url(request: Authorization<'_>) -> Result<String, String> {
    let Authorization {
        issuer,
        client_id,
        redirect_uri,
        challenge,
        state,
        nonce,
        host_id,
        saved,
    } = request;
    let endpoint = format!("{}/api/accounts/authorize", issuer.trim_end_matches('/'));
    let mut url = Url::parse(&endpoint)
        .map_err(|err| format!("invalid ChatGPT authorization endpoint {endpoint}: {err}"))?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs
            .append_pair("response_type", "code")
            .append_pair("client_id", client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("scope", DEFAULT_SCOPE)
            .append_pair("resource", DEFAULT_RESOURCE)
            .append_pair("code_challenge", challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", state)
            .append_pair("nonce", nonce)
            .append_pair("ext_agent_host_id", host_id);
        if client_id == DYNAMIC_CLIENT_ID {
            pairs.append_pair("agent_name_hint", AGENT_NAME);
        }
        // The hints belong to an issued client id; a dynamic
        // registration starts a new account binding.
        if let Some(saved) = saved.filter(|_| client_id != DYNAMIC_CLIENT_ID) {
            if let Some(id_token) = saved.id_token.as_deref() {
                pairs.append_pair("id_token_hint", id_token);
            }
            if let Some(email) = saved.email.as_deref() {
                pairs.append_pair("login_hint", email);
            }
        }
    }
    Ok(url.into())
}

/// Waits for the browser's callback, ignoring unrelated requests (a
/// favicon fetch, say). Returns the code, the issued client id the
/// redirect named when it names one, and the connection to answer.
async fn wait_for_callback(
    listener: TcpListener,
    expected_state: &str,
    expected_client_id: Option<&str>,
) -> Result<(String, Option<String>, TcpStream), String> {
    loop {
        let (mut stream, _) = listener
            .accept()
            .await
            .map_err(|err| format!("the callback listener failed: {err}"))?;
        let head = match tokio::time::timeout(Duration::from_secs(10), read_head(&mut stream)).await
        {
            Ok(Ok(head)) => head,
            // A connection that says nothing is not the browser's
            // redirect; keep waiting.
            _ => continue,
        };
        let Some(target) = request_target(&head) else {
            respond(
                &mut stream,
                400,
                "Bad request",
                "The callback was malformed.",
            )
            .await;
            continue;
        };
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        if path != CALLBACK_PATH {
            respond(
                &mut stream,
                404,
                "Not found",
                "This is not the rhema sign-in callback.",
            )
            .await;
            continue;
        }
        let params = parse_query(query);
        if params.get("state").map(String::as_str) != Some(expected_state) {
            respond(
                &mut stream,
                400,
                "Sign-in rejected",
                "The callback state did not match this sign-in attempt.",
            )
            .await;
            return Err("the OAuth callback state did not match this sign-in attempt".to_owned());
        }
        if let Some(error) = params.get("error") {
            let description = params
                .get("error_description")
                .map(String::as_str)
                .unwrap_or_default();
            respond(
                &mut stream,
                400,
                "Sign-in refused",
                &format!("OpenAI refused the authorization: {error} {description}"),
            )
            .await;
            return Err(format!(
                "ChatGPT sign-in was refused: {error}{}",
                if description.is_empty() {
                    String::new()
                } else {
                    format!(" ({description})")
                }
            ));
        }
        let Some(code) = params.get("code").filter(|code| !code.is_empty()) else {
            respond(
                &mut stream,
                400,
                "Sign-in failed",
                "The callback carried no authorization code.",
            )
            .await;
            return Err("the OAuth callback carried no authorization code".to_owned());
        };
        let callback_client_id = params
            .get("client_id")
            .filter(|client_id| !client_id.is_empty())
            .cloned();
        if let (Some(expected), Some(callback)) =
            (expected_client_id, callback_client_id.as_deref())
            && callback != expected
        {
            respond(
                &mut stream,
                400,
                "Sign-in rejected",
                "The callback named a different OAuth client than the saved sign-in.",
            )
            .await;
            return Err(format!(
                "the ChatGPT callback named client {callback}, not the saved {expected}"
            ));
        }
        return Ok((code.clone(), callback_client_id, stream));
    }
}

/// Reads an HTTP request head, bounded.
async fn read_head(stream: &mut TcpStream) -> std::io::Result<String> {
    const MAX_HEAD: usize = 16 * 1024;
    let mut buffer = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.windows(4).any(|window| window == b"\r\n\r\n") || buffer.len() >= MAX_HEAD {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&buffer).into_owned())
}

/// The request target (the second token of the request line).
fn request_target(head: &str) -> Option<&str> {
    head.lines().next()?.split_whitespace().nth(1)
}

/// Parses a query string into percent-decoded pairs, last value winning.
fn parse_query(query: &str) -> std::collections::HashMap<String, String> {
    let mut params = std::collections::HashMap::new();
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        params.insert(percent_decode(name), percent_decode(value));
    }
    params
}

/// Percent-decodes a query component (`+` reads as a space).
fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                match (hex_value(bytes[index + 1]), hex_value(bytes[index + 2])) {
                    (Some(high), Some(low)) => {
                        decoded.push(high * 16 + low);
                        index += 3;
                        continue;
                    }
                    _ => {
                        decoded.push(b'%');
                        index += 1;
                    }
                }
            }
            b'+' => {
                decoded.push(b' ');
                index += 1;
            }
            byte => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// One hexadecimal digit's value.
fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Writes a small terminal HTML page.
async fn respond(stream: &mut TcpStream, status: u16, title: &str, message: &str) {
    let body = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{}</title>\
         <style>body{{font-family:system-ui,sans-serif;max-width:36rem;margin:4rem auto;\
         padding:0 1rem;color:#1f2328}}h1{{font-size:1.4rem}}</style></head>\
         <body><h1>{}</h1><p>{}</p></body></html>",
        html_escape(title),
        html_escape(title),
        html_escape(message)
    );
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "OK",
    };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.flush().await;
}

/// Escapes text for the callback page.
fn html_escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            other => escaped.push(other),
        }
    }
    escaped
}

/// Maps a non-2xx token response onto [`ProviderError::Api`].
fn api_error(status: reqwest::StatusCode, raw: &str) -> ProviderError {
    let detail = serde_json::from_str::<serde_json::Value>(raw)
        .ok()
        .and_then(|value| {
            value
                .pointer("/error/message")
                .and_then(serde_json::Value::as_str)
                .or_else(|| value.get("error").and_then(serde_json::Value::as_str))
                .or_else(|| {
                    value
                        .get("error_description")
                        .and_then(serde_json::Value::as_str)
                })
                .map(str::to_owned)
        })
        .unwrap_or_else(|| raw.trim().to_owned());
    let detail: String = if detail.chars().count() > 512 {
        let mut short: String = detail.chars().take(512).collect();
        short.push_str("...");
        short
    } else {
        detail
    };
    ProviderError::Api {
        message: format!(
            "ChatGPT sign-in failed (HTTP {}): {detail}",
            status.as_u16()
        ),
        status: Some(status.as_u16()),
    }
}

/// Maps a transport failure onto [`ProviderError`].
fn network_error(err: reqwest::Error) -> ProviderError {
    if err.is_timeout() {
        ProviderError::Timeout
    } else {
        ProviderError::Network(err.to_string())
    }
}

/// Best-effort browser launch; a headless host just shows the URL.
#[cfg(target_os = "macos")]
fn open_browser(url: &str) {
    let _ = std::process::Command::new("open")
        .arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// Best-effort browser launch; a headless host just shows the URL.
#[cfg(target_os = "windows")]
fn open_browser(url: &str) {
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", ""])
        .arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// Best-effort browser launch; a headless host just shows the URL.
#[cfg(all(unix, not(target_os = "macos")))]
fn open_browser(url: &str) {
    let _ = std::process::Command::new("xdg-open")
        .arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_s256_challenge_matches_the_rfc_vector() {
        // RFC 7636, appendix B.
        assert_eq!(
            s256_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn a_generated_pair_is_url_safe_and_padded_free() {
        let pkce = Pkce::generate();
        assert!(pkce.verifier.len() >= 43);
        assert!(!pkce.verifier.contains('='));
        assert!(!pkce.challenge.contains('='));
        assert_eq!(pkce.challenge, s256_challenge(&pkce.verifier));
    }

    #[test]
    fn the_authorization_url_carries_pkce_state_nonce_and_the_host() {
        let url = authorize_url(Authorization {
            issuer: "https://auth.openai.com/",
            client_id: DYNAMIC_CLIENT_ID,
            redirect_uri: "http://127.0.0.1:1455/auth/callback",
            challenge: "challenge",
            state: "state",
            nonce: "nonce",
            host_id: "urn:uuid:host",
            saved: None,
        })
        .expect("the URL parses");
        let parsed = Url::parse(&url).expect("the URL round-trips");
        assert_eq!(parsed.path(), "/api/accounts/authorize");
        let params: std::collections::HashMap<_, _> = parsed.query_pairs().into_owned().collect();
        assert_eq!(
            params.get("response_type").map(String::as_str),
            Some("code")
        );
        assert_eq!(
            params.get("client_id").map(String::as_str),
            Some(DYNAMIC_CLIENT_ID)
        );
        assert_eq!(
            params.get("agent_name_hint").map(String::as_str),
            Some(AGENT_NAME)
        );
        assert_eq!(
            params.get("redirect_uri").map(String::as_str),
            Some("http://127.0.0.1:1455/auth/callback")
        );
        assert_eq!(
            params.get("code_challenge").map(String::as_str),
            Some("challenge")
        );
        assert_eq!(
            params.get("code_challenge_method").map(String::as_str),
            Some("S256")
        );
        assert_eq!(params.get("state").map(String::as_str), Some("state"));
        assert_eq!(params.get("nonce").map(String::as_str), Some("nonce"));
        assert_eq!(params.get("scope").map(String::as_str), Some(DEFAULT_SCOPE));
        assert_eq!(
            params.get("resource").map(String::as_str),
            Some(DEFAULT_RESOURCE)
        );
        assert_eq!(
            params.get("ext_agent_host_id").map(String::as_str),
            Some("urn:uuid:host")
        );
    }

    #[test]
    fn a_saved_credential_turns_the_url_into_a_reauth_request() {
        let saved = ChatGptCredential {
            access_token: "access".into(),
            id_token: Some("old-id".into()),
            email: Some("user@example.com".into()),
            client_id: Some("oaiapp_1".into()),
            ext_agent_host_id: Some("urn:uuid:host".into()),
            ..ChatGptCredential::default()
        };
        let url = authorize_url(Authorization {
            issuer: "https://auth.openai.com",
            client_id: "oaiapp_1",
            redirect_uri: "http://127.0.0.1:1455/auth/callback",
            challenge: "challenge",
            state: "state",
            nonce: "nonce",
            host_id: "urn:uuid:host",
            saved: Some(&saved),
        })
        .expect("the URL parses");
        let params: std::collections::HashMap<_, _> = Url::parse(&url)
            .expect("the URL round-trips")
            .query_pairs()
            .into_owned()
            .collect();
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

    #[test]
    fn a_host_id_is_a_uuid_urn() {
        let host = new_host_id();
        assert!(host.starts_with("urn:uuid:"), "{host}");
        assert_eq!(host.len(), "urn:uuid:".len() + 36);
        assert_ne!(host, new_host_id());
    }

    #[test]
    fn query_values_percent_decode_and_plus_reads_as_space() {
        let params = parse_query("code=a%2Fb%2Bc&state=x+y&empty=&bare");
        assert_eq!(params.get("code").map(String::as_str), Some("a/b+c"));
        assert_eq!(params.get("state").map(String::as_str), Some("x y"));
        assert_eq!(params.get("empty").map(String::as_str), Some(""));
        assert_eq!(params.get("bare").map(String::as_str), Some(""));
    }

    #[test]
    fn the_request_target_is_the_second_token() {
        let head = "GET /auth/callback?code=x HTTP/1.1\r\nHost: localhost\r\n\r\n";
        assert_eq!(request_target(head), Some("/auth/callback?code=x"));
        assert_eq!(request_target("nonsense"), None);
    }

    #[test]
    fn the_page_escapes_what_it_renders() {
        assert_eq!(html_escape("<a&b>"), "&lt;a&amp;b&gt;");
    }
}

//! The credential a ChatGPT sign-in produces.
//!
//! The login flow returns one opaque string, the [`InteractiveLogin`](rhema_provider::InteractiveLogin)
//! seam's shape. Here that string is a JSON object shaped like the
//! credential record in OpenAI's Sign in with ChatGPT documentation:
//! the access, refresh, and ID tokens, the issued client id, the stable
//! host id, the validated account subject and email, the granted
//! scopes, and the access token's expiry. A bare string is accepted
//! too, as an access token, so an operator can point the adapter at a
//! token they already hold without running the flow.
//!
//! The login flow verifies the ID token's RS256 signature against the
//! issuer's JWKS and checks its issuer, audience, expiry, and nonce.
//! This module reads the access token's payload without verifying its
//! signature: the login just received it over TLS from the token
//! endpoint, and the provider uses it only to fill display fields and
//! the expiry. A bare access token therefore carries no verified
//! identity, which is fine because the SIWC flow authenticates with
//! the ID token and the issued client id, not with a workspace header.

use async_trait::async_trait;
use base64::Engine;
use serde::{Deserialize, Serialize};

/// The protected local storage a refreshed credential is written back
/// to.
///
/// A provider constructed with a store reloads the latest record
/// before refreshing, holds [`Self::lock_refresh`] across the network
/// exchange, and saves the replacement record before releasing the
/// guard. That ordering keeps a rotating refresh token usable across
/// providers and processes.
#[async_trait]
pub trait ChatGptCredentialStore: Send + Sync {
    /// Reads the latest stored credential JSON, `None` when the entry
    /// is absent.
    async fn load(&self) -> Result<Option<String>, String>;

    /// Replaces the stored credential JSON.
    async fn save(&self, credential: String) -> Result<(), String>;

    /// Acquires exclusive ownership of the refresh exchange. The guard
    /// stays held until the caller drops it.
    async fn lock_refresh(&self) -> Result<Box<dyn Send>, String> {
        Ok(Box::new(()))
    }
}

/// The ChatGPT sign-in credential: the OAuth tokens plus the account
/// facts the ID token carries.
///
/// Serialized by the login flow's `Completed` string, persisted by a
/// frontend like any API key, and re-parsed by
/// [`crate::ChatGptProvider::new`].
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatGptCredential {
    /// The bearer token the backend calls carry.
    pub access_token: String,
    /// The refresh token, when the flow granted `offline_access`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// The ID token the issuer returned, retained as `id_token_hint`
    /// for a later sign-in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_token: Option<String>,
    /// The OAuth client id the registration issued. The token exchange
    /// and every refresh send it; `dynamic_agent_client` is never saved
    /// here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    /// The stable host id this credential was registered for. Sent with
    /// every authorization request from this host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ext_agent_host_id: Option<String>,
    /// The issuer that minted the tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    /// The validated ID token subject, the account identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// The account's email, from the validated ID token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// The granted scopes, split from the token response's `scope`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
    /// Unix seconds the credential was saved, for diagnostics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_at: Option<u64>,
    /// Unix seconds the access token expires at, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
}

impl std::fmt::Debug for ChatGptCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The tokens authenticate; they never print.
        f.debug_struct("ChatGptCredential")
            .field("access_token", &"<redacted>")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "<redacted>"),
            )
            .field("id_token", &self.id_token.as_ref().map(|_| "<redacted>"))
            .field("client_id", &self.client_id)
            .field("ext_agent_host_id", &self.ext_agent_host_id)
            .field("issuer", &self.issuer)
            .field("subject", &self.subject)
            .field("email", &self.email)
            .field("scopes", &self.scopes)
            .field("saved_at", &self.saved_at)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

impl ChatGptCredential {
    /// Parses a stored credential: the login flow's JSON, or a bare
    /// access token.
    ///
    /// A JSON object without a non-empty `access_token` is not a
    /// credential; the raw string is then kept as the access token,
    /// which is what an operator passing a lone token means.
    pub fn parse(raw: &str) -> Self {
        let raw = raw.trim();
        if let Ok(mut parsed) = serde_json::from_str::<Self>(raw)
            && !parsed.access_token.is_empty()
        {
            if parsed.refresh_token.as_deref() == Some("") {
                parsed.refresh_token = None;
            }
            // A hand-written JSON may omit the expiry; fill it from
            // the access token's claims.
            if parsed.expires_at.is_none()
                && let Some(claims) = claims_from_jwt(&parsed.access_token)
            {
                parsed.email = parsed.email.or(claims.email);
                parsed.expires_at = claims.exp;
            }
            return parsed;
        }
        let mut credential = Self {
            access_token: raw.to_owned(),
            ..Self::default()
        };
        // A bare access token is a JWT. Its claims are unverified, so
        // only display fields and the expiry are read from it.
        if let Some(claims) = claims_from_jwt(raw) {
            credential.email = claims.email;
            credential.expires_at = claims.exp;
        }
        credential
    }

    /// The JSON the login flow reports as its `Completed` credential.
    /// Serialization cannot fail for this field set; the fallback keeps
    /// the access token rather than an empty string.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| self.access_token.clone())
    }

    /// Whether the credential is close enough to expiry to refresh now:
    /// `true` within `EXPIRY_MARGIN` seconds, `false` when it carries
    /// no expiry (the server stays the authority).
    pub fn needs_refresh(&self, now: u64) -> bool {
        self.expires_at
            .is_some_and(|expires_at| now.saturating_add(EXPIRY_MARGIN) >= expires_at)
    }

    /// Builds the credential from a token endpoint's answer.
    pub(crate) fn from_tokens(
        access_token: String,
        refresh_token: Option<String>,
        id_token: Option<String>,
        expires_in: Option<u64>,
    ) -> Self {
        let id_claims = id_token.as_deref().and_then(claims_from_jwt);
        let access_claims = claims_from_jwt(&access_token);
        // The ID token names the account, but a deployment may omit a
        // claim there that the access token carries; take each field
        // from the first token that has it.
        let claim = |pick: fn(&Claims) -> Option<String>| {
            id_claims
                .as_ref()
                .and_then(pick)
                .or_else(|| access_claims.as_ref().and_then(pick))
        };
        let expires_at = expires_in
            .map(|seconds| now_epoch().saturating_add(seconds))
            .or_else(|| {
                access_claims
                    .as_ref()
                    .and_then(|claims| claims.exp)
                    .or_else(|| id_claims.as_ref().and_then(|claims| claims.exp))
            })
            .or_else(|| Some(now_epoch().saturating_add(DEFAULT_LIFETIME)));
        Self {
            access_token,
            refresh_token: refresh_token.filter(|token| !token.is_empty()),
            id_token: id_token.filter(|token| !token.is_empty()),
            email: claim(|claims| claims.email.clone()),
            expires_at,
            ..Self::default()
        }
    }

    /// The credential a completed SIWC login saves: the tokens plus the
    /// registration facts the next sign-in and refresh need.
    pub(crate) fn from_exchange(
        tokens: TokenResponse,
        scopes: Vec<String>,
        issuer: String,
        client_id: String,
        ext_agent_host_id: String,
    ) -> Self {
        let mut credential = Self::from_tokens(
            tokens.access_token,
            tokens.refresh_token,
            tokens.id_token,
            tokens.expires_in,
        );
        credential.issuer = Some(issuer);
        credential.client_id = Some(client_id);
        credential.ext_agent_host_id = Some(ext_agent_host_id);
        credential.scopes = scopes;
        credential.saved_at = Some(now_epoch());
        credential
    }
}

/// The OAuth token endpoint's answer, shared by the code exchange and
/// the refresh grant.
#[derive(Default, Deserialize)]
pub(crate) struct TokenResponse {
    /// The bearer access token.
    #[serde(default)]
    pub access_token: String,
    /// A rotated refresh token, when the issuer returns one.
    #[serde(default)]
    pub refresh_token: Option<String>,
    /// A fresh ID token, when the issuer returns one.
    #[serde(default)]
    pub id_token: Option<String>,
    /// The access token's lifetime in seconds.
    #[serde(default)]
    pub expires_in: Option<u64>,
    /// The granted scopes, space-delimited, when the issuer returns
    /// them.
    #[serde(default)]
    pub scope: Option<String>,
}

/// Refresh this long before the access token's expiry: a margin
/// refresh costs one exchange; a mid-turn 401 costs a failed call plus
/// a retry.
const EXPIRY_MARGIN: u64 = 120;

/// The lifetime assumed when neither the token endpoint nor the JWTs
/// state one.
const DEFAULT_LIFETIME: u64 = 3_600;

/// The useful claims of an OpenAI ID or access token.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Claims {
    /// Standard `exp`, in Unix seconds.
    pub exp: Option<u64>,
    /// The account email.
    pub email: Option<String>,
}

/// Reads the claims out of a JWT payload, `None` when the token is
/// malformed. The signature is not verified; see the module docs.
pub(crate) fn claims_from_jwt(jwt: &str) -> Option<Claims> {
    let mut parts = jwt.split('.');
    let (_header, payload) = (parts.next()?, parts.next()?);
    if payload.is_empty() {
        return None;
    }
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(payload))
        .ok()?;
    let raw: RawClaims = serde_json::from_slice(&decoded).ok()?;
    let profile = raw.profile.unwrap_or_default();
    Some(Claims {
        exp: raw.exp,
        email: raw.email.or(profile.email),
    })
}

/// The JSON payload shape the issuer stamps. Unknown fields are
/// ignored on purpose: the token carries much more than this adapter
/// needs.
#[derive(Debug, Default, Deserialize)]
struct RawClaims {
    #[serde(default)]
    exp: Option<u64>,
    #[serde(default)]
    email: Option<String>,
    #[serde(rename = "https://api.openai.com/profile", default)]
    profile: Option<ProfileClaims>,
}

/// The namespaced profile claim.
#[derive(Debug, Default, Deserialize)]
struct ProfileClaims {
    #[serde(default)]
    email: Option<String>,
}

/// Unix seconds now.
pub(crate) fn now_epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A JWT whose payload is `claims`, signed with a placeholder,
    /// the adapter reads the payload only.
    fn jwt(claims: serde_json::Value) -> String {
        let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b"{\"alg\":\"none\"}");
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&claims).unwrap());
        format!("{header}.{payload}.signature")
    }

    #[test]
    fn a_bare_token_is_the_access_token() {
        let credential = ChatGptCredential::parse("  at-123  ");
        assert_eq!(credential.access_token, "at-123");
        assert_eq!(credential.refresh_token, None);
    }

    #[test]
    fn debug_never_prints_the_tokens() {
        let credential = ChatGptCredential {
            access_token: "access-secret".into(),
            refresh_token: Some("refresh-secret".into()),
            id_token: Some("id-secret".into()),
            client_id: Some("issued-client".into()),
            ..ChatGptCredential::default()
        };
        let printed = format!("{credential:?}");
        assert!(!printed.contains("access-secret"), "{printed}");
        assert!(!printed.contains("refresh-secret"), "{printed}");
        assert!(!printed.contains("id-secret"), "{printed}");
        assert!(printed.contains("<redacted>"), "{printed}");
        assert!(printed.contains("issued-client"), "{printed}");
    }

    #[test]
    fn a_bare_access_token_jwt_supplies_its_own_claims() {
        let token = jwt(serde_json::json!({
            "exp": 1_900_000_000u64,
            "email": "bare@example.com"
        }));
        let credential = ChatGptCredential::parse(&token);
        assert_eq!(credential.access_token, token);
        assert_eq!(credential.email.as_deref(), Some("bare@example.com"));
        assert_eq!(credential.expires_at, Some(1_900_000_000));
    }

    #[test]
    fn a_hand_written_json_fills_claims_and_drops_an_empty_refresh() {
        let token = jwt(serde_json::json!({
            "exp": 1_800_000_000u64,
            "email": "written@example.com"
        }));
        let raw = serde_json::json!({
            "access_token": token,
            "refresh_token": ""
        })
        .to_string();
        let credential = ChatGptCredential::parse(&raw);
        assert_eq!(credential.refresh_token, None);
        assert_eq!(credential.email.as_deref(), Some("written@example.com"));
        assert_eq!(credential.expires_at, Some(1_800_000_000));
    }

    #[test]
    fn the_login_json_round_trips() {
        let credential = ChatGptCredential {
            access_token: "access".into(),
            refresh_token: Some("refresh".into()),
            id_token: Some("id".into()),
            client_id: Some("issued-client".into()),
            ext_agent_host_id: Some("host-1".into()),
            issuer: Some("https://auth.openai.com".into()),
            subject: Some("subject-1".into()),
            email: Some("a@example.com".into()),
            scopes: vec!["openid".into(), "offline_access".into()],
            saved_at: Some(41),
            expires_at: Some(42),
        };
        assert_eq!(ChatGptCredential::parse(&credential.to_json()), credential);
    }

    #[test]
    fn an_exchange_records_the_registration() {
        let credential = ChatGptCredential::from_exchange(
            TokenResponse {
                access_token: "access".into(),
                refresh_token: Some("refresh".into()),
                id_token: Some("id".into()),
                expires_in: Some(60),
                scope: None,
            },
            vec!["openid".into(), "chatgpt.tokens.use.direct".into()],
            "https://auth.openai.com".into(),
            "issued-client".into(),
            "host-1".into(),
        );
        assert_eq!(credential.access_token, "access");
        assert_eq!(credential.refresh_token.as_deref(), Some("refresh"));
        assert_eq!(credential.id_token.as_deref(), Some("id"));
        assert_eq!(credential.client_id.as_deref(), Some("issued-client"));
        assert_eq!(credential.ext_agent_host_id.as_deref(), Some("host-1"));
        assert_eq!(
            credential.issuer.as_deref(),
            Some("https://auth.openai.com")
        );
        assert_eq!(
            credential.scopes,
            vec!["openid", "chatgpt.tokens.use.direct"]
        );
        assert!(credential.expires_at.is_some());
        assert!(credential.saved_at.is_some());
    }

    #[test]
    fn an_empty_json_object_falls_back_to_the_raw_string() {
        let credential = ChatGptCredential::parse("{}");
        assert_eq!(credential.access_token, "{}");
    }

    #[test]
    fn the_id_token_claims_supply_the_email_and_expiry() {
        let id_token = jwt(serde_json::json!({
            "exp": 2_000_000_000u64,
            "email": "top@example.com"
        }));
        let credential = ChatGptCredential::from_tokens(
            "access".into(),
            Some("refresh".into()),
            Some(id_token),
            None,
        );
        assert_eq!(credential.email.as_deref(), Some("top@example.com"));
        assert_eq!(credential.expires_at, Some(2_000_000_000));
    }

    #[test]
    fn the_profile_claim_supplies_the_email_when_the_top_level_omits_it() {
        let token = jwt(serde_json::json!({
            "https://api.openai.com/profile": { "email": "profile@example.com" }
        }));
        let claims = claims_from_jwt(&token).expect("the payload parses");
        assert_eq!(claims.email.as_deref(), Some("profile@example.com"));
    }

    #[test]
    fn a_malformed_jwt_is_ignored() {
        assert!(claims_from_jwt("not-a-jwt").is_none());
        assert!(claims_from_jwt("a..c").is_none());
        assert!(claims_from_jwt("a.!!!.c").is_none());
    }

    #[test]
    fn the_expiry_margin_decides_proactive_refresh() {
        let credential = ChatGptCredential {
            access_token: "a".into(),
            expires_at: Some(1_000),
            ..ChatGptCredential::default()
        };
        assert!(credential.needs_refresh(880));
        assert!(!credential.needs_refresh(879));
        assert!(!ChatGptCredential::default().needs_refresh(u64::MAX));
    }
}

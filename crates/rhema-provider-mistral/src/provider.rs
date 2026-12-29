//! The [`MistralProvider`]: Mistral's hosted chat completions and
//! Responses dialects, and its model catalog.
//!
//! Completions ride the shared OpenAI-compatible core at
//! [`DEFAULT_BASE_URL`], so the tool-call, reasoning, and stop-reason
//! mapping stays one implementation; the provider's default dialect is
//! chat completions, and [`MistralProvider::with_api`] flips the same
//! transport onto Mistral's `POST {base}/responses`. The catalog is fetched here
//! instead: Mistral's `/models` is a bare array with capability and
//! context metadata, and a Vibe subscription reads its own
//! `/model-catalog` envelope; both are richer than the generic
//! normalizer expects.

use std::collections::HashMap;
use std::time::Duration;

use async_trait::async_trait;
use rhema_core::event::EventSink;
use rhema_core::output::ModelOutput;
use rhema_core::provider::{ModelProvider, ProviderError};
use rhema_core::request::{ModelRequest, ThinkingEffort};
use rhema_provider::{Allowance, ModelCard, ModelListing};
use rhema_provider_openai_compatible::provider::{OpenAiCompatibleProvider, network_error};
use rhema_provider_openai_compatible::wire::no_cache_control;
use rhema_provider_openai_compatible::{Api, Dialect, reasoning_effort_value};

use crate::wire;
use crate::wire::{
    ReasoningTuning, WireBudget, WireModelsPage, normalize_models, reasoning_tuning,
};

/// The production Mistral API base, version segment included.
pub const DEFAULT_BASE_URL: &str = "https://api.mistral.ai/v1";

/// Mistral's deviations from the generic OpenAI shape. Its assistant
/// message schema rejects `reasoning_content` (`extra_forbidden`), so
/// the chain of thought is replayed as structured `thinking` chunks in
/// `content`; its stream always carries the final usage chunk, so
/// `stream_options` is not requested either.
const MISTRAL: Dialect = Dialect {
    args_key: "_mistral_args_text",
    assistant_reasoning_key: None,
    reasoning_is_opaque: false,
    replays_reasoning_as_thinking: true,
    effort_key: "reasoning_effort",
    sends_stream_options: false,
    sends_session_id: false,
    // Their caching guide names `prompt_cache_key` on
    // chat-completions; their Responses surface does not document it,
    // so the key rides the chat body only.
    sends_prompt_cache_key: rhema_provider_openai_compatible::wire::PromptCacheKeyRoute::Chat,
    reasoning_effort: reasoning_effort_value,
    automatic_cache_control: no_cache_control,
    upstream_field: rhema_provider_openai_compatible::wire::UpstreamField::Provider,
};

/// The client identification Mistral's edge records instead of the HTTP
/// library's default.
pub const USER_AGENT: &str = concat!("rhema/", env!("CARGO_PKG_VERSION"));

/// The HTTP client every instance uses: bounded connects and name
/// lookups, the client's own name, and a bounded catalog call.
pub fn http_client() -> reqwest::Client {
    rhema_provider::http::client_builder()
        .user_agent(USER_AGENT)
        .build()
        .expect("the shared client builder is valid")
}

/// Which catalog route a provider asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CatalogRoute {
    /// The public API's bare `/models` array.
    Models,
    /// Vibe's `model-catalog` envelope, which names subscription models.
    Vibe,
}

/// The Mistral API and Mistral Vibe, speaking the shared
/// OpenAI-compatible chat-completions core.
pub struct MistralProvider {
    base_url: String,
    api_key: String,
    http: reqwest::Client,
    transport: OpenAiCompatibleProvider,
    /// The request shape `complete` speaks; the default is the
    /// chat-completions dialect. The choice lives here, not on the
    /// transport, so the transport rebuild of [`Self::with_base_url`]
    /// keeps it.
    api: Api,
    catalog: CatalogRoute,
    /// What each model says about reasoning, fetched once on the first
    /// request that needs clamping. A failed fetch caches an empty map
    /// rather than retrying every turn: the catalog answers for the
    /// session or requests fly as written.
    reasoning: tokio::sync::OnceCell<HashMap<String, ReasoningTuning>>,
}

impl std::fmt::Debug for MistralProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The key never prints; the plain data does.
        f.debug_struct("MistralProvider")
            .field("base_url", &self.base_url)
            .field("api_key", &"<redacted>")
            .field("http", &self.http)
            .finish()
    }
}

impl MistralProvider {
    /// A provider authenticating with `api_key` against
    /// [`DEFAULT_BASE_URL`]. The same key serves the Mistral API and a
    /// Mistral Vibe subscription, whose browser sign-in mints it.
    ///
    /// An empty key is accepted but useless against the hosted API: the
    /// header is omitted and the API answers 401.
    pub fn new(api_key: impl Into<String>) -> Self {
        let api_key = api_key.into();
        Self {
            base_url: DEFAULT_BASE_URL.to_owned(),
            transport: transport_for(DEFAULT_BASE_URL, &api_key, Api::Chat),
            api: Api::Chat,
            api_key,
            http: http_client(),
            catalog: CatalogRoute::Models,
            reasoning: tokio::sync::OnceCell::new(),
        }
    }

    /// A Vibe subscription: the same chat route, but its own catalog
    /// endpoint, because the subscription lists routed models the public
    /// `/models` page does not always carry.
    pub fn vibe(api_key: impl Into<String>) -> Self {
        Self {
            catalog: CatalogRoute::Vibe,
            ..Self::new(api_key)
        }
    }

    /// Targets `base_url`, the full versioned base used verbatim with
    /// `/chat/completions` and `/models` appended; trailing slashes are
    /// trimmed. This is how a stored instance reaches a dedicated
    /// deployment, and how tests reach a mock server.
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into().trim_end_matches('/').to_owned();
        self.transport = transport_for(&self.base_url, &self.api_key, self.api);
        self
    }

    /// Chooses the request shape `complete` speaks. The default is the
    /// chat-completions dialect, the older documented shape; `Api::Responses`
    /// rides Mistral's `POST {base}/responses`, the OpenAI-shaped API
    /// their reference publishes beside it: reasoning streams as
    /// `reasoning_text` deltas, a tool result's images ride its
    /// `function_call_output`. The catalog, budget, and effort-clamp
    /// routes are shape-independent and keep their answers either way.
    /// The choice lives here, not on the transport, so the transport
    /// rebuild of [`Self::with_base_url`] keeps it.
    pub fn with_api(mut self, api: Api) -> Self {
        self.api = api;
        self.transport = transport_for(&self.base_url, &self.api_key, self.api);
        self
    }

    /// The chat-capable models the policy can serve (`GET {base}/models`),
    /// with their context windows, vision capability, and published
    /// prices.
    async fn fetch_models(&self) -> Result<Vec<ModelCard>, ProviderError> {
        match self.catalog {
            CatalogRoute::Models => self.fetch_models_from("models").await,
            CatalogRoute::Vibe => {
                // Vibe's own catalog is the authoritative list for a
                // subscription; its `{"models":[...]}` body also names
                // routed models the public route may omit. A deployment
                // that does not serve it falls back to `/models`.
                match self.fetch_models_from("model-catalog?surface=vibe-code").await {
                    Ok(models) if !models.is_empty() => Ok(models),
                    Ok(_) => self.fetch_models_from("models").await,
                    Err(catalog_error) => {
                        self.fetch_models_from("models")
                            .await
                            .map_err(|models_error| ProviderError::Api {
                                message: format!(
                                    "vibe catalog failed ({catalog_error}); models fallback failed ({models_error})"
                                ),
                                status: None,
                            })
                    }
                }
            }
        }
    }

    /// Fetches one catalog route under the base and normalizes it.
    async fn fetch_models_from(&self, route: &str) -> Result<Vec<ModelCard>, ProviderError> {
        let page = self.fetch_page(route).await?;
        let mut models = normalize_models(page);
        models.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(models)
    }

    /// Fetches one catalog route under the base and parses it, leaving
    /// the page whole for the two readers of it: the model listing and
    /// the per-model reasoning levels.
    async fn fetch_page(&self, route: &str) -> Result<WireModelsPage, ProviderError> {
        let response = self
            .http
            .get(format!("{}/{route}", self.base_url))
            .bearer_auth_if_present(&self.api_key)
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .map_err(network_error)?;
        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            return Err(api_error(status, &text));
        }
        // Read the body as text: a deployment answering an HTML error
        // page with a 200, or a page behind a proxy, must say what came
        // back instead of only "expected value at line 1 column 1".
        let body = response.text().await.map_err(network_error)?;
        let body = body.trim_start_matches('\u{feff}').trim();
        let page: WireModelsPage = serde_json::from_str(body).map_err(|err| {
            let head: String = body.chars().take(180).collect();
            ProviderError::Api {
                message: format!("malformed models page: {err}; response begins {head:?}"),
                status: None,
            }
        })?;
        Ok(page)
    }

    /// The reasoning tuning each model declares, fetched once per
    /// provider from the same catalog the model listing reads. A plain
    /// `/models` page names whether each model reasons at all; the Vibe
    /// catalog also lists the levels each model accepts. A page that
    /// fails or describes no model yields an empty map: requests then
    /// fly with the effort as chosen and the API's own rejection is
    /// the diagnosis the user sees.
    async fn reasoning_tuning(&self) -> &HashMap<String, ReasoningTuning> {
        self.reasoning
            .get_or_init(|| async {
                let page = match self.catalog {
                    CatalogRoute::Models => self.fetch_page("models").await,
                    // Vibe's catalog is the one that publishes the levels;
                    // its models fallback keeps a broken route from costing
                    // more than the clamp.
                    CatalogRoute::Vibe => {
                        match self.fetch_page("model-catalog?surface=vibe-code").await {
                            Ok(page) => Ok(page),
                            Err(_) => self.fetch_page("models").await,
                        }
                    }
                };
                page.map(reasoning_tuning).unwrap_or_default()
            })
            .await
    }

    /// The monthly budget this key draws from, what the footer's badge
    /// shows (`GET {base}/billing/budget`): the API pot a plain key
    /// spends, the merged pot when a Vibe plan shares one, and a
    /// Vibe-only plan's remainder as the last resort. `Ok(None)` when
    /// the key has no budget at all or a dedicated deployment serves no
    /// billing routes: no badge, never a wrong figure. The catalog-less
    /// `mistral` provider key reads the same route.
    ///
    /// # Errors
    ///
    /// Fails with [`ProviderError::Network`]/[`ProviderError::Timeout`]
    /// or [`ProviderError::Api`] on a non-2xx answer, like the other
    /// account fetches.
    pub async fn allowance(&self) -> Result<Option<Allowance>, ProviderError> {
        let response = self
            .http
            .get(format!("{}/billing/budget", self.base_url))
            .bearer_auth_if_present(&self.api_key)
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .map_err(network_error)?;
        let status = response.status();
        if !status.is_success() {
            // The routes the badge never concludes anything from: a
            // rejected key, a member without billing sight, or a
            // deployment without the route. Other failures stay errors.
            if matches!(status.as_u16(), 401 | 403 | 404) {
                return Ok(None);
            }
            let text = response.text().await.unwrap_or_default();
            return Err(api_error(status, &text));
        }
        let budget: WireBudget = response.json().await.map_err(|err| ProviderError::Api {
            message: format!("malformed billing budget response: {err}"),
            status: None,
        })?;
        Ok(wire::allowance(&budget))
    }
}

/// Clamps an effort to what the catalog says the model accepts.
/// Mistral answers a `reasoning_effort` the model does not support with
/// a 400/401, and the catalog says either that the model does not
/// reason at all or which levels it speaks. A non-reasoning model gets
/// no parameter; an unroutable level moves to the nearest one the
/// model speaks: `medium` becomes `high` on models that jump, a `low`
/// a reasoning-only-when-asked model cannot honor becomes no parameter
/// at all (its own default is no thinking), and an exact fit flies as
/// chosen. A model the catalog does not describe keeps the choice as
/// made.
///
/// The plain `/models` page names the capability without the levels.
/// Every reasoning-capable Mistral model accepts `high`, so a `medium`
/// or `high` request lands there rather than on a level the model may
/// reject. A `low` request is left off, the same as on a model whose
/// level list has no `low`.
fn clamped_effort(thinking: ThinkingEffort, tuning: Option<&ReasoningTuning>) -> ThinkingEffort {
    let Some(tuning) = tuning else {
        return thinking;
    };
    // An enumerated level list is the model's own answer and wins over
    // the capability flag.
    if !tuning.levels.is_empty() {
        return nearest_allowed_effort(thinking, &tuning.levels);
    }
    match tuning.supported {
        Some(false) => ThinkingEffort::Default,
        Some(true) => match thinking {
            ThinkingEffort::Low => ThinkingEffort::Default,
            ThinkingEffort::Medium | ThinkingEffort::High | ThinkingEffort::Max => {
                ThinkingEffort::High
            }
            ThinkingEffort::Minimal => ThinkingEffort::Default,
            ThinkingEffort::Default => ThinkingEffort::Default,
        },
        None => thinking,
    }
}

/// Moves an effort to the nearest level in `allowed`. An empty set is
/// no level knowledge: the choice stands as made. `none` is the
/// catalog's word for "no reasoning", which reads as the default (send
/// nothing). A `low` a model cannot honor sends nothing rather than
/// forcing reasoning it did not ask for; every other level clamps to
/// the nearest named one, a tie going to the louder level.
fn nearest_allowed_effort(thinking: ThinkingEffort, allowed: &[String]) -> ThinkingEffort {
    if allowed.is_empty() {
        return thinking;
    }
    let levels: Vec<ThinkingEffort> = allowed
        .iter()
        .filter_map(|level| match level.trim().to_ascii_lowercase().as_str() {
            "none" => Some(ThinkingEffort::Default),
            other => ThinkingEffort::parse(other),
        })
        .collect();
    let accepts = |level: ThinkingEffort| levels.contains(&level);
    match thinking {
        ThinkingEffort::Default => ThinkingEffort::Default,
        ThinkingEffort::Low if !accepts(ThinkingEffort::Low) => ThinkingEffort::Default,
        chosen if accepts(chosen) => chosen,
        chosen => {
            let named: Vec<ThinkingEffort> = levels
                .iter()
                .copied()
                .filter(|level| *level != ThinkingEffort::Default)
                .collect();
            if named.is_empty() {
                ThinkingEffort::Default
            } else {
                chosen.nearest(&named)
            }
        }
    }
}

/// Maps a non-2xx body onto [`ProviderError::Api`], keeping the
/// message Mistral publishes. Its errors are not uniformly OpenAI
/// shaped: a bad key returns `{"detail": "..."}`, a chat rejection an
/// `error.message`, and some routes a top-level `message`.
pub fn api_error(status: reqwest::StatusCode, raw: &str) -> ProviderError {
    let parsed: serde_json::Value = serde_json::from_str(raw).unwrap_or_default();
    let message = parsed
        .get("detail")
        .and_then(serde_json::Value::as_str)
        .or_else(|| parsed.get("message").and_then(serde_json::Value::as_str))
        .or_else(|| {
            parsed
                .get("error")
                .and_then(|error| error.get("message"))
                .and_then(serde_json::Value::as_str)
        })
        .unwrap_or(raw);
    ProviderError::Api {
        message: format!("mistral api error (HTTP {}): {message}", status.as_u16()),
        status: Some(status.as_u16()),
    }
}

/// The dialect-core transport for one base: the client name, and the
/// bearer key when present.
fn transport_for(base_url: &str, api_key: &str, api: Api) -> OpenAiCompatibleProvider {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::USER_AGENT,
        reqwest::header::HeaderValue::from_static(USER_AGENT),
    );
    OpenAiCompatibleProvider::new(api_key)
        .with_base_url(base_url)
        .with_dialect(MISTRAL)
        .with_api(api)
        .with_extra_headers(headers)
}

/// Attaches the bearer header when a key is configured; an empty key
/// means an anonymous catalog request, which answers 401.
trait BearerIfPresent {
    fn bearer_auth_if_present(self, api_key: &str) -> Self;
}

impl BearerIfPresent for reqwest::RequestBuilder {
    fn bearer_auth_if_present(self, api_key: &str) -> Self {
        if api_key.is_empty() {
            self
        } else {
            self.bearer_auth(api_key)
        }
    }
}

#[async_trait]
impl ModelListing for MistralProvider {
    /// The account's chat models (`GET {base}/models`), normalized to
    /// [`ModelCard`] rows with their published context windows,
    /// vision capability, and per-MTok prices.
    async fn list_models(&self) -> Result<Vec<ModelCard>, ProviderError> {
        self.fetch_models().await
    }
}

#[async_trait]
impl ModelProvider for MistralProvider {
    /// # Errors
    ///
    /// Fails with [`ProviderError::Network`]/[`ProviderError::Timeout`]
    /// when the transport fails, [`ProviderError::Api`] with the HTTP
    /// status on a non-2xx response, and [`ProviderError::Api`] without
    /// one on a malformed stream chunk or a mid-stream error chunk.
    async fn complete(
        &self,
        req: ModelRequest,
        sink: &mut dyn EventSink,
    ) -> Result<ModelOutput, ProviderError> {
        let mut req = req;
        let chosen = req.params.thinking;
        if !matches!(chosen, ThinkingEffort::Default) {
            let tuning = self.reasoning_tuning().await;
            let model = tuning.get(req.params.model.trim());
            req.params.thinking = clamped_effort(chosen, model);
        }
        self.transport.complete(req, sink).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_prints_presence_never_the_key() {
        let provider = MistralProvider::new("sk-live-secret");
        let printed = format!("{provider:?}");
        assert!(!printed.contains("sk-live-secret"), "{printed}");
        assert!(printed.contains("<redacted>"), "{printed}");
        assert!(printed.contains("base_url"), "{printed}");
    }

    #[test]
    fn the_error_message_reads_mistrals_shapes() {
        let status = reqwest::StatusCode::UNAUTHORIZED;
        let detail = api_error(status, r#"{"detail":"Invalid API Key"}"#);
        assert!(detail.to_string().contains("Invalid API Key"), "{detail}");
        let chat = api_error(
            reqwest::StatusCode::BAD_REQUEST,
            r#"{"error":{"message":"model refused"}}"#,
        );
        assert!(chat.to_string().contains("model refused"), "{chat}");
        let raw = api_error(status, "not json");
        assert!(raw.to_string().contains("not json"), "{raw}");
    }

    #[test]
    fn the_mistral_dialect_never_sends_reasoning_content() {
        use rhema_core::request::ThinkingEffort;
        use rhema_core::{ChatParams, Content, Message, ModelRequest, Role, ToolCall, ToolResult};
        use rhema_provider_openai_compatible::wire::request_body;
        use serde_json::json;

        let req = ModelRequest {
            system: None,
            messages: vec![
                Message {
                    annotations: Default::default(),
                    role: Role::Assistant,
                    content: vec![
                        Content::Text("checking".into()),
                        Content::ToolCall(ToolCall {
                            id: "call_0".into(),
                            name: "echo".into(),
                            args: json!({ "x": 1 }),
                            provider_data: json!({ "reasoning": "because" }),
                        }),
                    ],
                },
                Message {
                    annotations: Default::default(),
                    role: Role::Tool,
                    content: vec![Content::ToolResult(ToolResult::success("call_0", "1"))],
                },
            ],
            tools: vec![],
            params: ChatParams {
                model: "mistral-large-latest".into(),
                thinking: ThinkingEffort::High,
                ..ChatParams::new("mistral-large-latest")
            },
        };

        let body = serde_json::to_value(request_body(&req, &MISTRAL)).expect("body serializes");
        let assistant = &body["messages"][0];
        // Mistral's AssistantMessage rejects the field with 422; the same
        // trace rides in `content` as a structured thinking chunk instead.
        assert!(assistant.get("reasoning_content").is_none(), "{body}");
        assert!(assistant.get("reasoning").is_none(), "{body}");
        assert_eq!(
            assistant["content"],
            json!([
                {
                    "type": "thinking",
                    "thinking": [{ "type": "text", "text": "because" }]
                },
                { "type": "text", "text": "checking" }
            ]),
            "{body}"
        );
        assert_eq!(assistant["tool_calls"][0]["function"]["name"], "echo");
        // Its stream always reports usage, so the opt-in is not sent.
        assert!(body.get("stream_options").is_none(), "{body}");
        // The effort field is shared and still rides through.
        assert_eq!(body["reasoning_effort"], json!("high"), "{body}");
    }

    #[test]
    fn the_cache_routing_key_rides_the_chat_body_only() {
        use rhema_core::message::Message;
        use rhema_core::message::Role;
        use rhema_core::request::ChatParams;
        use rhema_provider_openai_compatible::responses::request_body as responses_body;
        use rhema_provider_openai_compatible::wire::request_body;
        let mut req = rhema_core::ModelRequest {
            system: None,
            messages: vec![Message::text(Role::User, "go")],
            tools: vec![],
            params: ChatParams::new("mistral-large-latest"),
        };
        req.params.session_id = Some("support-session-42".into());
        // Their caching guide names prompt_cache_key on
        // chat-completions: the conversation id rides as the routing
        // key.
        let body = serde_json::to_value(request_body(&req, &MISTRAL)).expect("body serializes");
        assert_eq!(body["prompt_cache_key"], "support-session-42", "{body}");
        // Their Responses surface does not document the field; a
        // strict parser there would 422, so the body stays clean.
        let body = serde_json::to_value(responses_body(&req, &MISTRAL)).expect("body serializes");
        assert!(body.get("prompt_cache_key").is_none(), "{body}");
    }

    #[test]
    fn effort_levels_clamp_to_the_model_s_own_set() {
        use rhema_core::request::ThinkingEffort::*;

        let glm = ["low", "high", "max"].map(String::from);
        // The exact fits and the default fly as they are.
        assert_eq!(nearest_allowed_effort(High, &glm), High);
        assert_eq!(nearest_allowed_effort(Low, &glm), Low);
        assert_eq!(nearest_allowed_effort(Default, &glm), Default);
        // A `medium` the model skips lands on its `high`.
        assert_eq!(nearest_allowed_effort(Medium, &glm), High);
        // The level the model refuses moves to the next one it speaks,
        // even above the scale's old top.
        assert_eq!(
            nearest_allowed_effort(High, &["max"].map(String::from)),
            Max
        );

        let jump = ["none", "high"].map(String::from);
        // A `low` the model cannot honor is its own default: none.
        assert_eq!(nearest_allowed_effort(Low, &jump), Default);
        assert_eq!(nearest_allowed_effort(Medium, &jump), High);
        assert_eq!(nearest_allowed_effort(High, &jump), High);

        let falls_back = ["low", "medium"].map(String::from);
        assert_eq!(nearest_allowed_effort(High, &falls_back), Medium);
        assert_eq!(nearest_allowed_effort(Medium, &falls_back), Medium);

        // No catalog knowledge stands as chosen.
        let unknown: Vec<String> = Vec::new();
        assert_eq!(nearest_allowed_effort(Medium, &unknown), Medium);

        // The wider scale clamps onto a narrower list: `minimal` and
        // `max` land on the closest level the model speaks.
        let three = ["low", "medium", "high"].map(String::from);
        assert_eq!(nearest_allowed_effort(Minimal, &three), Low);
        assert_eq!(nearest_allowed_effort(Max, &three), High);
    }

    #[test]
    fn a_model_the_catalog_calls_non_reasoning_gets_no_effort() {
        use rhema_core::request::ThinkingEffort::*;

        let non_reasoning = ReasoningTuning {
            supported: Some(false),
            levels: Vec::new(),
        };
        assert_eq!(clamped_effort(Medium, Some(&non_reasoning)), Default);
        assert_eq!(clamped_effort(High, Some(&non_reasoning)), Default);

        // A page that says nothing leaves the choice alone.
        assert_eq!(clamped_effort(High, None), High);
        assert_eq!(
            clamped_effort(High, Some(&ReasoningTuning::default())),
            High
        );
    }

    #[test]
    fn a_reasoning_model_without_levels_gets_the_safe_high() {
        use rhema_core::request::ThinkingEffort::*;

        let known_capability = ReasoningTuning {
            supported: Some(true),
            levels: Vec::new(),
        };
        // Every reasoning-capable Mistral model accepts `high`; the
        // plain page does not say which other levels it takes.
        assert_eq!(clamped_effort(Medium, Some(&known_capability)), High);
        assert_eq!(clamped_effort(High, Some(&known_capability)), High);
        // A low is left to the model's own default, which is no
        // thinking where the model cannot honor it.
        assert_eq!(clamped_effort(Low, Some(&known_capability)), Default);

        // A concrete level list wins over a capability flag that
        // contradicts it.
        let levels_win = ReasoningTuning {
            supported: Some(false),
            levels: vec!["low".to_owned()],
        };
        assert_eq!(clamped_effort(Medium, Some(&levels_win)), Low);
    }

    #[test]
    fn a_base_url_override_rebuilds_the_transport() {
        let provider = MistralProvider::new("k").with_base_url("http://localhost:1234/v1/");
        assert_eq!(provider.base_url, "http://localhost:1234/v1");
    }

    #[test]
    fn the_responses_choice_survives_the_transport_rebuilds() {
        let provider = MistralProvider::new("k")
            .with_api(Api::Responses)
            .with_base_url("http://localhost:1234/v1");
        assert_eq!(provider.api, Api::Responses);
        assert_eq!(provider.base_url, "http://localhost:1234/v1");
        // Chat stays the default, before and after a rebuild.
        let provider = MistralProvider::new("k").with_base_url("http://localhost:1234/v1");
        assert_eq!(provider.api, Api::Chat);
    }
}

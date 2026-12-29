//! QEngine's dialect of the OpenAI chat-completions wire, plus the
//! models/props parsing that is QEngine's alone.
//!
//! The shared chat-completions vocabulary, request building, chunk
//! assembly, and the SSE drain live in
//! [`rhema_provider_openai_compatible`]; this crate teaches it the few
//! things QEngine does differently and reuses the rest:
//!
//! - `reasoning_effort` carries the named thinking level: QEngine
//!   accepts `minimal`, `low`, `medium`, `high`, and `max` and maps them
//!   to its model families' levels;
//! - assistant tool-call messages replay their reasoning under
//!   `reasoning_content`, the field QEngine both streams and reads from
//!   the chat template;
//! - a malformed streamed arguments payload wraps as
//!   `{"_qengine_args_text": <raw>}` so the call still round-trips.
//!
//! What remains here is the listing side: `/v1/models` carries the
//! context, input modalities, and answer cap; `/props` is the context
//! fallback when the listing is silent.

use rhema_provider::ModelCard;
use rhema_provider_openai_compatible::wire::Dialect;

/// QEngine's dialect: the shared vocabulary, with reasoning replay and
/// the named thinking levels.
pub const QENGINE: Dialect = Dialect {
    args_key: "_qengine_args_text",
    assistant_reasoning_key: Some("reasoning_content"),
    reasoning_is_opaque: false,
    replays_reasoning_as_thinking: false,
    effort_key: "reasoning_effort",
    sends_stream_options: true,
    sends_session_id: false,
    sends_prompt_cache_key: rhema_provider_openai_compatible::wire::PromptCacheKeyRoute::None,
    reasoning_effort: rhema_provider_openai_compatible::wire::reasoning_effort_value,
    automatic_cache_control: rhema_provider_openai_compatible::wire::no_cache_control,
    upstream_field: rhema_provider_openai_compatible::wire::UpstreamField::Provider,
};

impl From<QEngineModel> for ModelCard {
    /// QEngine reports its own context, answer cap, and input modality,
    /// so the card carries those facts directly.
    fn from(model: QEngineModel) -> Self {
        Self {
            display_name: model.id.clone(),
            id: model.id,
            description: String::new(),
            input_token_limit: model.context_length,
            output_token_limit: model.output_token_limit,
            supports_vision: model.supports_vision,
            // The server lists the one loaded model through chat
            // completions.
            supports_chat: true,
            pricing: None,
            family: None,
            release_date: None,
            reasoning_levels: Vec::new(),
        }
    }
}

/// One model from the list, normalized: id plus the metadata QEngine
/// reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QEngineModel {
    /// Model identifier, usable as the request's `model` value.
    pub id: String,
    /// Context window the server reported, when it did.
    pub context_length: Option<u64>,
    /// Answer cap the server reported, when it did.
    pub output_token_limit: Option<u64>,
    /// Whether the server accepts images as input, when it said so.
    pub supports_vision: Option<bool>,
}

/// A positive integer from `value`, treating zero as unknown.
fn positive(value: Option<&serde_json::Value>) -> Option<u64> {
    value
        .and_then(serde_json::Value::as_u64)
        .filter(|value| *value > 0)
}

/// Scans one model entry for its context length. QEngine publishes
/// `max_model_len`; the llama.cpp-style names are accepted too.
fn context_length_of(entry: &serde_json::Value) -> Option<u64> {
    positive(entry.get("max_model_len"))
        .or_else(|| positive(entry.get("context_length")))
        .or_else(|| positive(entry.get("max_context_length")))
        .or_else(|| positive(entry.get("n_ctx")))
}

/// The answer cap the server publishes; null means the reply may fill
/// the context, which is no cap.
fn output_token_limit_of(entry: &serde_json::Value) -> Option<u64> {
    positive(entry.get("max_output_tokens")).or_else(|| positive(entry.pointer("/limit/output")))
}

/// The input modality verdict from `input_modalities`. QEngine lists
/// `["text"]` plus `"image"` when its vision encoder is loaded, and
/// `"video"` on the model that takes videos. `None` when the listing
/// carries no modality list at all.
fn supports_vision_of(entry: &serde_json::Value) -> Option<bool> {
    let modalities = entry.get("input_modalities")?.as_array()?;
    Some(
        modalities
            .iter()
            .filter_map(serde_json::Value::as_str)
            .any(|modality| modality.eq_ignore_ascii_case("image")),
    )
}

/// Normalizes the models list: keeps entries that carry an id and
/// resolves their context, answer cap, and vision verdict.
pub fn normalize_models(page: &serde_json::Value) -> Vec<QEngineModel> {
    let entries = page
        .get("data")
        .or_else(|| page.get("models"))
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    entries
        .iter()
        .filter_map(|entry| {
            let id = entry.get("id")?.as_str()?.to_owned();
            if id.trim().is_empty() {
                return None;
            }
            Some(QEngineModel {
                id,
                context_length: context_length_of(entry),
                output_token_limit: output_token_limit_of(entry),
                supports_vision: supports_vision_of(entry),
            })
        })
        .collect()
}

/// Extracts the context window from a `/props` response: top-level
/// `n_ctx`, the one nested in `default_generation_settings`, or the
/// server's own `max_model_len`.
pub fn context_from_props(props: &serde_json::Value) -> Option<u64> {
    positive(props.get("n_ctx"))
        .or_else(|| positive(props.pointer("/default_generation_settings/n_ctx")))
        .or_else(|| positive(props.get("max_model_len")))
}

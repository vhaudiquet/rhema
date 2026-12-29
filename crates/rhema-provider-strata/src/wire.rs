//! Strata's dialect of the OpenAI chat-completions wire, plus the
//! models/props parsing that is Strata's alone.
//!
//! The shared chat-completions vocabulary, request building, chunk
//! assembly, and the SSE drain live in
//! [`rhema_provider_openai_compatible`]; this crate teaches it the few
//! things Strata does differently and reuses the rest:
//!
//! - `reasoning_effort` carries the named thinking level: Strata
//!   accepts `none`/`minimal`/`low`/`medium`/`high`/`max` and maps them
//!   per model family;
//! - assistant tool-call messages replay their reasoning under
//!   `reasoning_content`, the field Strata both streams and expects;
//! - a malformed streamed arguments payload wraps as
//!   `{"_strata_args_text": <raw>}` so the call still round-trips.
//!
//! What remains here is the listing side: `/v1/models` rows carry
//! context, answer cap, input modalities, load status, and optional
//! aliases; `/props` is the context fallback when the listing is silent.

use rhema_provider::ModelCard;
use rhema_provider_openai_compatible::wire::Dialect;

/// Strata's dialect: the shared vocabulary, with reasoning replay and
/// the named thinking levels.
pub const STRATA: Dialect = Dialect {
    args_key: "_strata_args_text",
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

impl From<StrataModel> for ModelCard {
    /// Strata reports its own context, answer cap, and input modalities,
    /// so the card carries those facts directly.
    fn from(model: StrataModel) -> Self {
        Self {
            display_name: model.id.clone(),
            id: model.id,
            description: String::new(),
            input_token_limit: model.context_length,
            output_token_limit: model.output_token_limit,
            supports_vision: model.supports_vision,
            // Every listed model is offered through chat completions;
            // image-only entries are filtered out during normalization.
            supports_chat: true,
            pricing: None,
            family: None,
            release_date: None,
            reasoning_levels: Vec::new(),
        }
    }
}

/// One model from the list, normalized: id plus the metadata Strata
/// reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrataModel {
    /// Model identifier, usable as the request's `model` value.
    pub id: String,
    /// Context window the server reported, when it did.
    pub context_length: Option<u64>,
    /// Answer cap the server reported, when it did.
    pub output_token_limit: Option<u64>,
    /// Whether the server accepts images as input, when it said so.
    pub supports_vision: Option<bool>,
    /// Whether the server says the model is loaded; `None` when the
    /// listing leaves the status out.
    pub loaded: Option<bool>,
}

/// A positive integer from `value`, treating zero as unknown.
fn positive(value: Option<&serde_json::Value>) -> Option<u64> {
    value
        .and_then(serde_json::Value::as_u64)
        .filter(|value| *value > 0)
}

/// Scans one model entry for its context length. Strata publishes the
/// same value under several names for OpenAI, vLLM, and llama.cpp
/// readers; all of them are accepted.
fn context_length_of(entry: &serde_json::Value) -> Option<u64> {
    positive(entry.get("context_length"))
        .or_else(|| positive(entry.get("max_model_len")))
        .or_else(|| positive(entry.get("max_context_length")))
        .or_else(|| positive(entry.pointer("/limit/context")))
        .or_else(|| positive(entry.pointer("/meta/n_ctx")))
        .or_else(|| positive(entry.pointer("/meta/n_ctx_train")))
}

/// The answer cap Strata publishes under OpenAI and llama-swap names.
fn output_token_limit_of(entry: &serde_json::Value) -> Option<u64> {
    positive(entry.pointer("/limit/output"))
        .or_else(|| positive(entry.pointer("/meta/llamaswap/max_output_tokens")))
}

/// The input modality verdict from `architecture.input_modalities`.
/// `None` when the listing carries no modality block at all.
fn supports_vision_of(entry: &serde_json::Value) -> Option<bool> {
    let modalities = entry
        .pointer("/architecture/input_modalities")?
        .as_array()?;
    Some(
        modalities
            .iter()
            .filter_map(serde_json::Value::as_str)
            .any(|modality| modality.eq_ignore_ascii_case("image")),
    )
}

/// Whether an entry is a chat model rather than an image-generation
/// entry. An entry with no output modalities is treated as chat.
fn is_chat(entry: &serde_json::Value) -> bool {
    let Some(modalities) = entry
        .pointer("/architecture/output_modalities")
        .and_then(serde_json::Value::as_array)
    else {
        return true;
    };
    let has = |wanted: &str| {
        modalities
            .iter()
            .filter_map(serde_json::Value::as_str)
            .any(|modality| modality.eq_ignore_ascii_case(wanted))
    };
    has("text") && !has("image")
}

/// Normalizes the models list: keeps chat entries that carry an id,
/// resolves their context, answer cap, vision verdict, and load state.
pub fn normalize_models(page: &serde_json::Value) -> Vec<StrataModel> {
    let entries = page
        .get("data")
        .or_else(|| page.get("models"))
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    entries
        .iter()
        .filter(|entry| is_chat(entry))
        .filter_map(|entry| {
            let id = entry.get("id")?.as_str()?.to_owned();
            if id.trim().is_empty() {
                return None;
            }
            let loaded = entry
                .pointer("/status/value")
                .and_then(serde_json::Value::as_str)
                .map(|status| status == "loaded");
            Some(StrataModel {
                id,
                context_length: context_length_of(entry),
                output_token_limit: output_token_limit_of(entry),
                supports_vision: supports_vision_of(entry),
                loaded,
            })
        })
        .collect()
}

/// Extracts the context window from a `/props` response: top-level
/// `n_ctx`, or the one nested in `default_generation_settings`.
pub fn context_from_props(props: &serde_json::Value) -> Option<u64> {
    positive(props.get("n_ctx"))
        .or_else(|| positive(props.pointer("/default_generation_settings/n_ctx")))
}

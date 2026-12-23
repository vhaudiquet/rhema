//! Fireworks.ai's catalog wire shape and its normalization into the
//! shared model card.
//!
//! Fireworks' documented model listing is the control-plane
//! `GET /v1/accounts/fireworks/models` page, an object of `models`
//! entries with resource names, display names, context ceilings, and
//! capability flags. A deployment pointed at a plain OpenAI-compatible
//! proxy reads the generic `GET {base}/models` page instead.

use std::collections::BTreeMap;

use rhema_provider::ModelCard;
use serde::Deserialize;
use serde_json::Value;

/// One page of the Fireworks control-plane model listing.
#[derive(Debug, Default, Deserialize)]
pub struct WireCatalogPage {
    /// The models on this page.
    #[serde(default)]
    pub models: Vec<WireCatalogModel>,
    /// The token naming the next page, when one exists.
    #[serde(default, rename = "nextPageToken")]
    pub next_page_token: Option<String>,
}

/// One entry of the Fireworks model catalog.
#[derive(Debug, Default, Deserialize)]
pub struct WireCatalogModel {
    /// The resource name the inference API takes as `model`.
    #[serde(default)]
    pub name: String,
    /// Human-readable name.
    #[serde(default, rename = "displayName")]
    pub display_name: Option<String>,
    /// What the model is for.
    #[serde(default)]
    pub description: Option<String>,
    /// Prompt ceiling in tokens.
    #[serde(default, rename = "contextLength")]
    pub context_length: Option<u64>,
    /// Whether the model accepts images.
    #[serde(default, rename = "supportsImageInput")]
    pub supports_image_input: Option<bool>,
    /// Whether the model accepts tools.
    #[serde(default, rename = "supportsTools")]
    pub supports_tools: Option<bool>,
    /// Present when the chat-completions API is enabled for the model.
    #[serde(default, rename = "conversationConfig")]
    pub conversation_config: Option<Value>,
    /// Whether the model has a serverless deployment.
    #[serde(default, rename = "supportsServerless")]
    pub supports_serverless: Option<bool>,
    /// The model kind (`HF_BASE_MODEL`, `EMBEDDING_MODEL`, ...).
    #[serde(default)]
    pub kind: Option<String>,
}

/// Whether an entry is a chat model for the picker: not an embedding or
/// image model, serverless when the listing says so, and either
/// chat-enabled or tool-capable.
fn is_chat_model(model: &WireCatalogModel) -> bool {
    if model.name.trim().is_empty() || model.supports_serverless == Some(false) {
        return false;
    }
    if let Some(kind) = model.kind.as_deref()
        && matches!(
            kind,
            "EMBEDDING_MODEL" | "FLUMINA_BASE_MODEL" | "FLUMINA_ADDON" | "DRAFT_ADDON"
        )
    {
        return false;
    }
    model.conversation_config.is_some() || model.supports_tools == Some(true)
}

/// Normalizes one Fireworks catalog page into model cards, keeping only
/// the chat models. Prices, family, and release facts are left blank for
/// the shared model-facts decorator to fill.
pub fn normalize_catalog_page(page: &WireCatalogPage) -> Vec<ModelCard> {
    let mut models: Vec<ModelCard> = page
        .models
        .iter()
        .filter(|model| is_chat_model(model))
        .map(|model| {
            let id = model.name.trim().to_owned();
            let display_name = model
                .display_name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or(&id)
                .to_owned();
            ModelCard {
                display_name,
                id,
                description: model.description.clone().unwrap_or_default(),
                input_token_limit: model.context_length,
                output_token_limit: None,
                supports_vision: model.supports_image_input,
                supports_chat: true,
                pricing: None,
                family: None,
                release_date: None,
                reasoning_levels: Vec::new(),
            }
        })
        .collect();
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models.dedup_by(|a, b| a.id == b.id);
    models
}

/// Normalizes a plain OpenAI-compatible `GET {base}/models` page for a
/// base override that does not name Fireworks' own `/inference/v1`
/// route. The generic listing supplies id, name, description, and
/// context; text chat models are kept.
pub fn normalize_proxy_models(page: &Value) -> Vec<ModelCard> {
    let mut models = rhema_provider_openai_compatible::wire::normalize_models(page);
    models.retain(rhema_provider_openai_compatible::wire::is_text);
    for model in &mut models {
        if model.display_name.trim().is_empty() {
            model.display_name = model.id.clone();
        }
    }
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models.dedup_by(|a, b| a.id == b.id);
    models
}

/// Folds paginated catalog pages together, keyed by id so a model
/// repeated across pages appears once, in id order.
pub fn merge_pages(pages: impl IntoIterator<Item = Vec<ModelCard>>) -> Vec<ModelCard> {
    let mut merged: BTreeMap<String, ModelCard> = BTreeMap::new();
    for page in pages {
        for model in page {
            merged.entry(model.id.clone()).or_insert(model);
        }
    }
    merged.into_values().collect()
}

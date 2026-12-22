//! SubQ's catalog normalization: only Savant chat models belong in the
//! picker. Snap is SubQ's decision model and is served by a different
//! endpoint and request shape, so it never reaches a chat picker.

use rhema_provider::ModelCard;
use serde_json::Value;

/// Whether `id` names a SubQ Savant model, the only family this chat
/// provider offers.
pub fn is_savant(id: &str) -> bool {
    id.to_ascii_lowercase().starts_with("subq-savant")
}

/// Normalizes a SubQ `GET /models` page into model cards, keeping only
/// the Savant family. The API's listing follows the OpenAI shape
/// (`{"object":"list","data":[...]}`); names and ids come from the page,
/// while context, vision, and pricing come from the shared model-facts
/// decorator.
pub fn normalize_models(page: &Value) -> Vec<ModelCard> {
    let mut models = rhema_provider_openai_compatible::wire::normalize_models(page);
    models.retain(|model| is_savant(&model.id));
    for model in &mut models {
        if model.display_name.trim().is_empty() {
            model.display_name = model.id.clone();
        }
    }
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models
}

//! The catalog row every adapter's listing normalizes into, and the
//! seam the listings share.

use serde::{Deserialize, Serialize};

use async_trait::async_trait;
use rhema_core::ProviderError;

/// The live-catalog seam: a provider's models, as they list today.
/// Every adapter in the family implements it, so a consumer holding
/// nothing but a provider name can still fetch the catalog, no
/// concrete type required. The listing stays off the turn seam's
/// retry: a catalog fetch either answers or fails, no ladder.
#[async_trait]
pub trait ModelListing: Send + Sync {
    /// The provider's text-chat models, normalized to [`ModelCard`]
    /// rows, pricing included when the provider publishes it.
    async fn list_models(&self) -> Result<Vec<ModelCard>, ProviderError>;
}

/// One model in a provider's catalog, normalized for consumers: the id
/// the adapter's chat API accepts, the listing's display fields, the
/// adapter's price for it when known, and the family and release date
/// the live catalog records. Adapters decide which of their listed
/// models are text chat models and `list_models` only hands out those,
/// the marker data is per provider, so the verdict never rides on this
/// row. Not `Eq`: the price is floating point.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelCard {
    /// Model id usable as the request's `model` value (e.g.
    /// `gemini-3.8-flash`).
    pub id: String,
    /// Human-readable name (e.g. `Gemini 3.8 Flash`).
    pub display_name: String,
    /// What the model is for, from the listing.
    pub description: String,
    /// Prompt ceiling in tokens, when advertised.
    pub input_token_limit: Option<u64>,
    /// Output ceiling in tokens, when advertised.
    pub output_token_limit: Option<u64>,
    /// Whether the model accepts image input, when the listing carries
    /// the modality. Tri-state: `None`, the common case, is unknown,
    /// not "no". An adapter sets this only from a wire field: the live
    /// model catalog fills the blanks, and a curated guess here would
    /// outrank it and stay wrong. Sending an image to a `false` model
    /// fails server-side.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_vision: Option<bool>,
    /// Whether the model can be driven as a chat model. Google derives
    /// it from the listing's `supportedGenerationMethods`; every other
    /// adapter's listing only returns chat models and sets it directly.
    /// A row from before the field existed listed only chat models, so
    /// the serde default is `true`.
    #[serde(default = "chat_by_default")]
    pub supports_chat: bool,
    /// The per-MTok list price for the model, when known: the
    /// listing's own price when it carries one, else the adapter's
    /// curated knowledge or the live catalog's published rate. On the
    /// ChatGPT subscription route this is OpenAI's list price, not a
    /// per-token charge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<crate::pricing::Pricing>,
    /// The family the live catalog groups the model under (e.g. `glm`),
    /// when known. The picker uses it to keep the newest versions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    /// Release date, `YYYY-MM-DD`, when the live catalog records one.
    /// The picker hides a row more than a year old.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_date: Option<String>,
    /// The reasoning levels the model advertises, quietest first: what
    /// the live catalog publishes for it, when it publishes any. Empty
    /// means unknown, not "none": a `/thinking` pick outside the list
    /// is clamped to the nearest advertised level rather than refused,
    /// so an empty list leaves the choice as made.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasoning_levels: Vec<rhema_core::request::ThinkingEffort>,
}

/// The serde default for [`ModelCard::supports_chat`]: an old payload
/// came from a listing that only returned chat models.
fn chat_by_default() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card() -> ModelCard {
        ModelCard {
            id: "gemini-3.8-flash".to_owned(),
            display_name: "Gemini 3.8 Flash".to_owned(),
            description: String::new(),
            input_token_limit: None,
            output_token_limit: None,
            supports_vision: None,
            supports_chat: true,
            pricing: None,
            family: None,
            release_date: None,
            reasoning_levels: Vec::new(),
        }
    }

    #[test]
    fn the_vision_flag_serializes_only_when_known_and_loads_as_unknown() {
        let unknown = card();
        let json = serde_json::to_string(&unknown).unwrap();
        // `None` is unknown, not "no", so it never reaches the payload.
        assert!(!json.contains("supports_vision"), "{json}");
        assert_eq!(serde_json::from_str::<ModelCard>(&json).unwrap(), unknown);

        let known = ModelCard {
            supports_vision: Some(true),
            ..card()
        };
        let json = serde_json::to_string(&known).unwrap();
        assert!(json.contains("\"supports_vision\":true"), "{json}");
        assert_eq!(serde_json::from_str::<ModelCard>(&json).unwrap(), known);

        // A payload from before the fields existed loads as unknown
        // vision and chat-capable, the old marker meant chat.
        let legacy: ModelCard = serde_json::from_str(
            r#"{"id":"m","display_name":"m","description":"","generation_methods":[]}"#,
        )
        .unwrap();
        assert_eq!(legacy.supports_vision, None);
        assert!(legacy.supports_chat);
    }
}

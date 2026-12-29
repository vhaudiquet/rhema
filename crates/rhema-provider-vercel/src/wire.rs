//! The AI Gateway dialect of the OpenAI chat-completions wire, plus the
//! catalog and credits parsing that is the gateway's alone.
//!
//! The shared chat-completions vocabulary, request building, chunk
//! assembly, the SSE drain, lives in
//! [`rhema_provider_openai_compatible`]; this crate reuses it whole and
//! changes only where the routing object rides: the request-root
//! `providerOptions` object with the routing under its `gateway` key,
//! the spelling the gateway documents, not OpenRouter's bare
//! `provider`. Everything else, roles, content parts, tool-call
//! fragments, the `[DONE]` sentinel, usage on the final chunk, is the
//! shared dialect's behavior. The effort key is the standard
//! `reasoning_effort` the gateway's chat-completions reference spells;
//! assistant reasoning replays under `reasoning_content`, the
//! DeepSeek-style spelling the proxied providers speak.
//!
//! What remains here is the catalog side (`GET {base}/models`, the
//! gateway's annotated page with per-token pricing, modality facts, and
//! reasoning controls) and the account side (`GET {base}/credits`), and
//! the Token Pass featured set.

use rhema_core::request::ThinkingEffort;
use rhema_provider::{Allowance, ModelCard, Pricing};
use rhema_provider_openai_compatible::wire::{
    Dialect, PromptCacheKeyRoute, UpstreamField, no_cache_control, reasoning_effort_value,
};
use serde::Deserialize;
use serde_json::{Value, json};

/// The gateway's dialect: the shared OpenAI-compatible vocabulary with
/// the routing object moved to `providerOptions.gateway`.
pub const VERCEL: Dialect = Dialect {
    args_key: "_vercel_args_text",
    assistant_reasoning_key: Some("reasoning_content"),
    reasoning_is_opaque: false,
    replays_reasoning_as_thinking: false,
    effort_key: "reasoning_effort",
    sends_stream_options: true,
    sends_session_id: false,
    sends_prompt_cache_key: PromptCacheKeyRoute::None,
    reasoning_effort: reasoning_effort_value,
    automatic_cache_control: no_cache_control,
    upstream_field: UpstreamField::GatewayOptions,
};

/// The models the Token Pass covers, the documented featured set. The
/// pass routes exactly these ids through its `token-pass` provider;
/// everything else in the catalog bills the credit balance even with
/// the pin set, so the pass mode's listing offers the featured models
/// only. Vercel changes the set at billing-period boundaries; this
/// table follows the docs' published list.
pub const FEATURED_MODELS: &[&str] = &[
    "moonshotai/kimi-k3",
    "moonshotai/kimi-k3.1-pro",
    "zai/glm-5.3",
    "zai/glm-5.3-flash",
    "zai/glm-5.4",
    "deepseek/deepseek-v4.1-flash",
    "deepseek/deepseek-v4.1-flash-1017",
    "deepseek/deepseek-v4.1-flash-1214",
    "amazon/ergo-1.0",
];

/// The routing object every Token Pass request carries: the gateway's
/// `providerOptions.gateway.only` pin, which holds the request on the
/// `token-pass` provider with no fall-through to the credit balance
/// once the pass runs out. A Token Pass-scoped key ignores it (the pin
/// is already the key's own rule); a standard credential needs it.
pub fn token_pass_pin() -> Value {
    json!({ "only": ["token-pass"] })
}

/// Whether `id` names a model the Token Pass covers.
pub fn is_featured(id: &str) -> bool {
    FEATURED_MODELS.contains(&id)
}

// --- ListModels: wire -> normalized ---

/// One `GET {base}/models` page. The catalog is public: the call
/// answers without an API key.
#[derive(Debug, Deserialize)]
pub struct WireModelsPage {
    /// The catalog's entries.
    #[serde(default)]
    pub data: Vec<WireModel>,
}

/// One gateway catalog entry. Every field stays optional: the catalog
/// carries what the model's page records, and a missing field is
/// unknown, not a default.
#[derive(Debug, Default, Deserialize)]
pub struct WireModel {
    /// Model id usable as the request's `model` value
    /// (`zai/glm-5.3`).
    #[serde(default)]
    pub id: String,
    /// Human-readable name.
    #[serde(default)]
    pub name: Option<String>,
    /// What the model is for.
    #[serde(default)]
    pub description: Option<String>,
    /// Prompt ceiling in tokens.
    #[serde(default)]
    pub context_window: Option<u64>,
    /// Output ceiling in tokens.
    #[serde(default)]
    pub max_tokens: Option<u64>,
    /// What the model is: `language` for the text chat models this
    /// provider lists, `embedding`, `image`, `reranking`, and the rest
    /// for everything a coding agent cannot drive.
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    /// Input and output modalities.
    #[serde(default)]
    pub modalities: Option<WireModalities>,
    /// Per-token pricing, USD strings.
    #[serde(default)]
    pub pricing: Option<WirePricing>,
    /// The reasoning controls the model advertises.
    #[serde(default)]
    pub reasoning_options: Option<Vec<WireReasoningOption>>,
}

/// One entry's `modalities` block: what the model reads.
#[derive(Debug, Default, Deserialize)]
pub struct WireModalities {
    /// The input modalities: `text`, `image`, `pdf`, `audio`, `video`.
    #[serde(default)]
    pub input: Option<Vec<String>>,
}

/// One entry's `pricing` block: per-token rates as decimal strings.
/// The base rates stand; the `fast`, `regional`, and tiered variants
/// name other routes' bills.
#[derive(Debug, Default, Deserialize)]
pub struct WirePricing {
    /// Base cost per input token.
    #[serde(default)]
    pub input: Option<String>,
    /// Base cost per output token.
    #[serde(default)]
    pub output: Option<String>,
    /// Cost per input token served from the provider's cache.
    #[serde(default)]
    pub input_cache_read: Option<String>,
}

/// One entry of a model's `reasoning_options`, of which the `effort`
/// kind enumerates the levels.
#[derive(Debug, Default, Deserialize)]
pub struct WireReasoningOption {
    /// The control's kind: `effort`, `budget_tokens`, or `toggle`.
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    /// The effort values the model accepts, quietest first as the
    /// catalog publishes them.
    #[serde(default)]
    pub values: Option<Vec<String>>,
}

/// The gateway's effort spellings rhema's scale covers: the catalog
/// publishes `xhigh` past `high`, and rhema's `Max` is the top of the
/// scale it sends.
fn reasoning_level(value: &str) -> Option<ThinkingEffort> {
    match value {
        "minimal" => Some(ThinkingEffort::Minimal),
        "low" => Some(ThinkingEffort::Low),
        "medium" => Some(ThinkingEffort::Medium),
        "high" => Some(ThinkingEffort::High),
        "xhigh" | "max" => Some(ThinkingEffort::Max),
        _ => None,
    }
}

/// The effort levels one model advertises, quietest first, duplicates
/// collapsed (`xhigh` and `max` are one rhema level).
fn reasoning_levels(options: &[WireReasoningOption]) -> Vec<ThinkingEffort> {
    let mut levels: Vec<ThinkingEffort> = options
        .iter()
        .filter(|option| option.kind.as_deref() == Some("effort"))
        .filter_map(|option| option.values.as_ref())
        .flat_map(|values| values.iter().filter_map(|value| reasoning_level(value)))
        .collect();
    levels.sort();
    levels.dedup();
    levels
}

/// The per-MTok price one entry publishes, converted from the
/// gateway's USD-per-token strings. `None` unless the entry carries at
/// least the input and output rates.
fn pricing(pricing: &WirePricing) -> Option<Pricing> {
    let input: f64 = pricing.input.as_deref()?.parse().ok()?;
    let output: f64 = pricing.output.as_deref()?.parse().ok()?;
    let cached = pricing
        .input_cache_read
        .as_deref()
        .and_then(|rate| rate.parse::<f64>().ok());
    Some(Pricing {
        input_per_mtok: input * 1_000_000.0,
        output_per_mtok: output * 1_000_000.0,
        cached_input_per_mtok: cached.map(|rate| rate * 1_000_000.0),
    })
}

/// Whether the entry names a text chat model: the catalog tags every
/// model with its `type`, and only `language` is one a coding agent
/// drives. Embedding, image, reranking, and the rest of the
/// modalities stay out of the listing.
pub fn is_language(model: &WireModel) -> bool {
    model.kind.as_deref() == Some("language")
}

/// Normalizes a `GET {base}/models` page into model cards: the language
/// models only, with the gateway's published pricing, windows,
/// modality verdict, and reasoning levels mapped on.
pub fn normalize_models(page: &WireModelsPage) -> Vec<ModelCard> {
    page.data
        .iter()
        .filter(|model| is_language(model))
        .map(|model| ModelCard {
            id: model.id.clone(),
            display_name: model
                .name
                .clone()
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| model.id.clone()),
            description: model.description.clone().unwrap_or_default(),
            input_token_limit: model.context_window,
            output_token_limit: model.max_tokens,
            supports_vision: model.modalities.as_ref().map(|modalities| {
                modalities
                    .input
                    .as_ref()
                    .is_some_and(|input| input.iter().any(|kind| kind == "image"))
            }),
            supports_chat: true,
            pricing: model.pricing.as_ref().and_then(pricing),
            family: None,
            release_date: None,
            reasoning_levels: model
                .reasoning_options
                .as_deref()
                .map(reasoning_levels)
                .unwrap_or_default(),
        })
        .collect()
}

/// The page's language models reduced to the Token Pass featured set,
/// the curated table's order standing so the picker reads like the
/// docs. An id the live catalog no longer lists (a featured model
/// Vercel retired) drops out: the pass cannot serve it.
pub fn featured_models(models: Vec<ModelCard>) -> Vec<ModelCard> {
    let mut models = models;
    models.retain(|model| is_featured(&model.id));
    let rank = |id: &str| FEATURED_MODELS.iter().position(|featured| *featured == id);
    models.sort_by_key(|model| rank(&model.id).unwrap_or(usize::MAX));
    models
}

// --- Credits: wire -> normalized ---

/// The `GET {base}/credits` response: the team's credit balance, its
/// Token Pass state, and lifetime spend, all USD decimal strings.
#[derive(Debug, Default, Deserialize)]
pub struct WireCredits {
    /// Remaining AI Gateway credit balance, in USD. It does not
    /// include Token Pass credit.
    #[serde(default)]
    pub balance: Option<String>,
    /// The team's Token Pass credit, or `None` when the team has no
    /// active Token Pass.
    #[serde(default)]
    pub token_pass: Option<WireTokenPass>,
    /// Total credits used to date, in USD.
    #[serde(default)]
    pub total_used: Option<String>,
}

/// The Token Pass block of a [`WireCredits`]: the remaining allowance
/// and when it resets. The fixed 5-hour window state of the $5 tier
/// stays with the dashboard; the remaining figure is what a status
/// line needs.
#[derive(Debug, Default, Deserialize)]
pub struct WireTokenPass {
    /// Remaining Token Pass credit, in USD: `"0"` when the pass is
    /// used up, `null` when the gateway cannot read the balance right
    /// now.
    #[serde(default)]
    pub remaining: Option<String>,
    /// When the allowance resets, as an ISO 8601 timestamp.
    #[serde(default)]
    pub resets_at: Option<String>,
}

/// The dollar figure one balance string formats as, `$12.34` for
/// `"12.34"`. `None` for a string no number answers to.
fn dollars(balance: &str) -> Option<String> {
    balance
        .trim()
        .parse::<f64>()
        .ok()
        .map(|amount| format!("${amount:.2}"))
}

/// The gateway's prepaid credit balance, the pay-as-you-go plan's
/// figure. `None` when the body carries no parseable balance.
pub fn gateway_allowance(credits: &WireCredits) -> Option<Allowance> {
    credits
        .balance
        .as_deref()
        .and_then(dollars)
        .map(|amount| Allowance {
            amount,
            kind: String::new(),
        })
}

/// The Token Pass allowance: the remaining monthly credit. `None` when
/// the team has no active Token Pass or the gateway cannot read the
/// balance, the badge's absence over a wrong figure.
pub fn token_pass_allowance(credits: &WireCredits) -> Option<Allowance> {
    credits
        .token_pass
        .as_ref()
        .and_then(|pass| pass.remaining.as_deref())
        .and_then(dollars)
        .map(|amount| Allowance {
            amount,
            kind: String::new(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_catalog_entry_maps_onto_a_card() {
        let entry: Value = serde_json::from_str(
            r#"{
                "id": "zai/glm-5.3",
                "name": "GLM 5.3",
                "description": "agentic model",
                "context_window": 1000000,
                "max_tokens": 131072,
                "type": "language",
                "modalities": { "input": ["text"], "output": ["text"] },
                "pricing": {
                    "input": "0.0000014",
                    "output": "0.0000044",
                    "input_cache_read": "0.00000014"
                },
                "reasoning_options": [
                    { "type": "effort", "values": ["low", "high", "xhigh"] }
                ]
            }"#,
        )
        .unwrap();
        let model: WireModel = serde_json::from_value(entry).unwrap();
        let cards = normalize_models(&WireModelsPage { data: vec![model] });
        let [card] = &cards[..] else {
            panic!("one card")
        };
        assert_eq!(card.id, "zai/glm-5.3");
        assert_eq!(card.display_name, "GLM 5.3");
        assert_eq!(card.input_token_limit, Some(1_000_000));
        assert_eq!(card.output_token_limit, Some(131_072));
        assert_eq!(card.supports_vision, Some(false));
        let pricing = card.pricing.expect("the entry priced itself");
        assert_eq!(pricing.input_per_mtok, 1.4);
        assert_eq!(pricing.output_per_mtok, 4.4);
        assert_eq!(pricing.cached_input_per_mtok, Some(0.14));
        assert_eq!(
            card.reasoning_levels,
            vec![
                ThinkingEffort::Low,
                ThinkingEffort::High,
                ThinkingEffort::Max
            ]
        );
    }

    #[test]
    fn a_vision_entry_reads_true_and_a_modalities_absence_reads_unknown() {
        let vision: WireModel = serde_json::from_str(
            r#"{"id":"moonshotai/kimi-k3","type":"language","modalities":{"input":["text","image","pdf"],"output":["text"]}}"#,
        )
        .unwrap();
        let blind: WireModel =
            serde_json::from_str(r#"{"id":"zai/glm-5.3-flash","type":"language"}"#).unwrap();
        let cards = normalize_models(&WireModelsPage {
            data: vec![vision, blind],
        });
        assert_eq!(cards[0].supports_vision, Some(true));
        assert_eq!(cards[1].supports_vision, None);
        // The entry with no modalities block still carries its name.
        assert_eq!(cards[1].display_name, "zai/glm-5.3-flash");
    }

    #[test]
    fn only_language_models_survive_the_filter() {
        let page: WireModelsPage = serde_json::from_str(
            r#"{"object":"list","data":[
                {"id":"zai/glm-5.3","type":"language"},
                {"id":"openai/text-embedding","type":"embedding"},
                {"id":"openai/gpt-image","type":"image"},
                {"id":"cohere/rerank","type":"reranking"}
            ]}"#,
        )
        .unwrap();
        let cards = normalize_models(&page);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].id, "zai/glm-5.3");
    }

    #[test]
    fn duplicate_levels_collapse_and_unknown_values_drop() {
        let page: WireModelsPage = serde_json::from_str(
            r#"{"data":[{"id":"amazon/ergo-1.0","type":"language","reasoning_options":[
                {"type":"effort","values":["low","medium","high","xhigh","max"]},
                {"type":"toggle"}
            ]}]}"#,
        )
        .unwrap();
        let cards = normalize_models(&page);
        assert_eq!(
            cards[0].reasoning_levels,
            vec![
                ThinkingEffort::Low,
                ThinkingEffort::Medium,
                ThinkingEffort::High,
                ThinkingEffort::Max
            ]
        );
    }

    #[test]
    fn the_featured_set_survives_in_table_order_and_drops_the_rest() {
        let page: WireModelsPage = serde_json::from_str(
            r#"{"data":[
                {"id":"openai/gpt-6-astra","type":"language"},
                {"id":"zai/glm-5.4","type":"language"},
                {"id":"zai/glm-5.3","type":"language"},
                {"id":"moonshotai/kimi-k3","type":"language"},
                {"id":"deepseek/deepseek-v4.1-flash-retired","type":"language"}
            ]}"#,
        )
        .unwrap();
        let cards = featured_models(normalize_models(&page));
        let ids: Vec<&str> = cards.iter().map(|card| card.id.as_str()).collect();
        assert_eq!(
            ids,
            ["moonshotai/kimi-k3", "zai/glm-5.3", "zai/glm-5.4"],
            "table order, featured only, retired ids gone"
        );
    }

    #[test]
    fn the_pin_holds_the_request_on_the_pass() {
        assert_eq!(
            token_pass_pin(),
            serde_json::json!({ "only": ["token-pass"] })
        );
    }

    #[test]
    fn the_credits_response_reads_both_plans() {
        let credits: WireCredits = serde_json::from_str(
            r#"{
                "balance": "95.50",
                "token_pass": {
                    "remaining": "12.34",
                    "resets_at": "2026-12-01T00:00:00.000Z",
                    "window": {
                        "limit": "4.00",
                        "used": "1.25",
                        "started_at": "2026-11-15T12:00:00.000Z",
                        "resets_at": "2026-11-15T17:00:00.000Z"
                    }
                },
                "total_used": "4.50"
            }"#,
        )
        .unwrap();
        assert_eq!(gateway_allowance(&credits).unwrap().amount, "$95.50");
        assert_eq!(token_pass_allowance(&credits).unwrap().amount, "$12.34");
    }

    #[test]
    fn a_team_without_a_pass_reads_no_pass_figure() {
        let credits: WireCredits =
            serde_json::from_str(r#"{"balance":"95.50","token_pass":null}"#).unwrap();
        assert!(token_pass_allowance(&credits).is_none());
        // An unreadable remaining figure answers nothing, never zero:
        // the badge's absence is honest, a $0.00 badge is a lie.
        let unreadable: WireCredits = serde_json::from_str(
            r#"{"balance":"1.00","token_pass":{"remaining":null,"resets_at":null}}"#,
        )
        .unwrap();
        assert!(token_pass_allowance(&unreadable).is_none());
        // A used-up pass reads as zero: that figure is real.
        let spent: WireCredits =
            serde_json::from_str(r#"{"token_pass":{"remaining":"0","resets_at":null}}"#).unwrap();
        assert_eq!(token_pass_allowance(&spent).unwrap().amount, "$0.00");
    }

    #[test]
    fn a_malformed_balance_answers_no_allowance() {
        let credits: WireCredits = serde_json::from_str(r#"{"balance":"nine"}"#).unwrap();
        assert!(gateway_allowance(&credits).is_none());
    }
}

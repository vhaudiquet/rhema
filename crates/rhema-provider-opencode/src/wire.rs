//! The Console model catalog and its mapping onto the shared
//! [`ModelCard`] row.
//!
//! `GET {base}/models` returns more than the generic OpenAI listing:
//! every entry publishes its purpose (`type`), modalities, context and
//! output ceilings, and the per-MTok prices Console charges. This module
//! reads that shape and drops everything but the rows a coding agent can
//! drive through chat completions.
//!
//! Prices arrive already normalized per million tokens (the same unit
//! [`Pricing`] spells), so no conversion happens here. Free rows carry
//! zeros; the provider filters them for plans that cannot serve them.
//!
//! Go's usage endpoint (`GET {root}/v1/usage`) reports the shared
//! allowance as three meters: `rolling` for the 5-hour limit, `weekly`,
//! and `monthly`, each a used percentage. This module turns them into
//! the remaining share the badge shows.

use rhema_provider::{Allowance, ModelCard, Pricing};
use serde::Deserialize;

/// One page of `GET {base}/models`.
#[derive(Debug, Default, Deserialize)]
pub struct WireModelsPage {
    /// The catalog rows.
    #[serde(default)]
    pub data: Vec<WireModel>,
}

/// One catalog row. Dozens of fields exist; only the ones a picker row
/// shows are kept.
#[derive(Debug, Default, Deserialize)]
pub struct WireModel {
    /// Model id usable as the request's `model` value.
    #[serde(default)]
    pub id: String,
    /// Human-readable name.
    #[serde(default)]
    pub name: String,
    /// What the model is for.
    #[serde(default)]
    pub description: String,
    /// The row's purpose: `chat` for the text models this adapter serves.
    #[serde(rename = "type", default)]
    pub kind: String,
    /// Input modalities, when advertised.
    #[serde(default)]
    pub modalities: Option<WireModalities>,
    /// Context and output ceilings, when advertised.
    #[serde(default)]
    pub limit: Option<WireLimit>,
    /// Prices, when advertised.
    #[serde(default)]
    pub cost: Option<WireCost>,
}

/// The `modalities` object: what the model accepts and emits.
#[derive(Debug, Default, Deserialize)]
pub struct WireModalities {
    /// Input modality names (`text`, `image/png`, ...).
    #[serde(default)]
    pub input: Vec<String>,
}

/// The `limit` object: context and output ceilings in tokens.
#[derive(Debug, Default, Deserialize)]
pub struct WireLimit {
    /// The whole context window.
    #[serde(default)]
    pub context: Option<u64>,
    /// The input ceiling, when tighter than the context window.
    #[serde(default)]
    pub input: Option<u64>,
    /// The output ceiling.
    #[serde(default)]
    pub output: Option<u64>,
}

/// The `cost` object. Only text prices matter to a chat adapter.
#[derive(Debug, Default, Deserialize)]
pub struct WireCost {
    /// Text-token prices.
    #[serde(default)]
    pub text: Option<WireTextCost>,
}

/// Text input and output prices.
#[derive(Debug, Default, Deserialize)]
pub struct WireTextCost {
    /// The input price.
    #[serde(default)]
    pub input: Option<WirePrice>,
    /// The output price.
    #[serde(default)]
    pub output: Option<WirePrice>,
}

/// One direction's price, USD per million tokens.
#[derive(Debug, Default, Deserialize)]
pub struct WirePrice {
    /// The base rate.
    #[serde(default)]
    pub price: Option<f64>,
    /// The cached-input rates, on the input direction.
    #[serde(default)]
    pub cache: Option<WireCache>,
}

/// The `cache` object: what a cached read costs.
#[derive(Debug, Default, Deserialize)]
pub struct WireCache {
    /// The cached-read rate.
    #[serde(default)]
    pub read: Option<f64>,
}

/// Whether the row is a text chat model this adapter can serve.
pub fn is_text(model: &WireModel) -> bool {
    model.kind == "chat"
}

/// The row's vision verdict: an advertised input modality names an
/// image type or not, a real `Some` either way. No modality list stays
/// unknown rather than guessed.
fn vision_of(model: &WireModel) -> Option<bool> {
    let inputs = model.modalities.as_ref()?.input.as_slice();
    (!inputs.is_empty()).then(|| {
        inputs
            .iter()
            .any(|modality| modality == "image" || modality.starts_with("image/"))
    })
}

/// The row's per-MTok price, when both directions publish one.
fn pricing_of(model: &WireModel) -> Option<Pricing> {
    let text = model.cost.as_ref()?.text.as_ref()?;
    let input = text.input.as_ref()?;
    let output = text.output.as_ref()?;
    let input_per_mtok = input.price?;
    let output_per_mtok = output.price?;
    if !input_per_mtok.is_finite() || !output_per_mtok.is_finite() {
        return None;
    }
    let cached_input_per_mtok = input
        .cache
        .as_ref()
        .and_then(|cache| cache.read)
        .filter(|rate| rate.is_finite());
    Some(Pricing {
        input_per_mtok,
        output_per_mtok,
        cached_input_per_mtok,
    })
}

/// Whether a row is entirely free. Console's free-tier chat models are
/// served only inside OpenCode itself; a harness picks paid rows, or
/// Go's own included free ones.
pub fn is_free(model: &ModelCard) -> bool {
    model
        .pricing
        .is_some_and(|pricing| pricing.input_per_mtok == 0.0 && pricing.output_per_mtok == 0.0)
}

// --- Allowance: the Go usage endpoint -> normalized ---

/// One `GET {root}/v1/usage` response. Only the meter block the badge
/// reads is kept; every field defaults so a shape drift maps to no
/// allowance, never to a wrong figure.
#[derive(Debug, Default, Deserialize)]
pub struct WireUsagePage {
    /// The meter block; `None` when the body is an error envelope.
    #[serde(default)]
    pub usage: Option<WireUsage>,
}

/// The three meters of Go's shared allowance: the 5-hour rolling
/// window, the weekly one, and the monthly one.
#[derive(Debug, Default, Deserialize)]
pub struct WireUsage {
    /// The 5-hour window; absent when the plan does not meter it.
    #[serde(default)]
    pub rolling: Option<WireMeter>,
    /// The weekly window, resetting Monday at 00:00 UTC.
    #[serde(default)]
    pub weekly: Option<WireMeter>,
    /// The monthly window, resetting on the billing cycle.
    #[serde(default)]
    pub monthly: Option<WireMeter>,
}

/// One meter: the share of the limit already spent. `status` and
/// `resetsAt` are ignored: `percent` reaching 100 is the same fact the
/// status spells, and the badge shows the share left, not the reset.
#[derive(Debug, Default, Deserialize)]
pub struct WireMeter {
    /// The share of the limit used, 0-100.
    #[serde(default)]
    pub percent: Option<f64>,
}

/// Go's plan allowance: what is left of each reported meter, the
/// 5-hour window first, `"5h 70% wk 0% mo 50%"` for the footer's badge.
/// The windows share one allowance, so they ride as one amount with a
/// space between them, the same shape Z.ai's windows take. `None` when
/// the page carries no meter with a percentage.
pub fn allowance(page: &WireUsagePage) -> Option<Allowance> {
    let usage = page.usage.as_ref()?;
    let mut amount = String::new();
    for (meter, label) in [
        (&usage.rolling, "5h"),
        (&usage.weekly, "wk"),
        (&usage.monthly, "mo"),
    ] {
        let Some(percent) = meter.as_ref().and_then(|meter| meter.percent) else {
            continue;
        };
        let left = (100.0 - percent).clamp(0.0, 100.0);
        if !amount.is_empty() {
            amount.push(' ');
        }
        amount.push_str(&format!("{label} {left:.0}%"));
    }
    (!amount.is_empty()).then_some(Allowance {
        amount,
        kind: String::new(),
    })
}

impl From<WireModel> for ModelCard {
    fn from(model: WireModel) -> Self {
        let supports_vision = vision_of(&model);
        let pricing = pricing_of(&model);
        let limit = model.limit.unwrap_or_default();
        Self {
            id: model.id,
            display_name: model.name,
            description: model.description,
            input_token_limit: limit.input.or(limit.context),
            output_token_limit: limit.output,
            supports_vision,
            supports_chat: true,
            pricing,
            family: None,
            release_date: None,
            reasoning_levels: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_paid_row_carries_its_window_prices_and_modalities() {
        let page: WireModelsPage = serde_json::from_value(serde_json::json!({
            "data": [{
                "id": "deepseek-v4-flash",
                "name": "DeepSeek V4.1 Flash",
                "description": "Reasoning and agentic coding",
                "type": "chat",
                "modalities": { "input": ["text", "image/png"] },
                "limit": { "context": 1_000_000, "output": 384_000 },
                "cost": { "text": {
                    "input": { "price": 0.3, "cache": { "read": 0.006 } },
                    "output": { "price": 1.2 }
                }}
            }]
        }))
        .unwrap();
        let model = &page.data[0];
        assert!(is_text(model));
        let card = ModelCard::from(page.data.into_iter().next().unwrap());
        assert_eq!(card.input_token_limit, Some(1_000_000));
        assert_eq!(card.output_token_limit, Some(384_000));
        assert_eq!(card.supports_vision, Some(true));
        let pricing = card.pricing.expect("priced");
        assert_eq!(pricing.input_per_mtok, 0.3);
        assert_eq!(pricing.output_per_mtok, 1.2);
        assert_eq!(pricing.cached_input_per_mtok, Some(0.006));
        assert!(!is_free(&card));
    }

    #[test]
    fn a_free_row_is_recognizable_and_an_unpriced_one_is_not_a_false_free() {
        let free: WireModel = serde_json::from_value(serde_json::json!({
            "id": "free",
            "type": "chat",
            "cost": { "text": {
                "input": { "price": 0.0 },
                "output": { "price": 0.0 }
            }}
        }))
        .unwrap();
        assert!(is_free(&ModelCard::from(free)));

        let unpriced: WireModel = serde_json::from_value(serde_json::json!({
            "id": "local",
            "type": "chat"
        }))
        .unwrap();
        assert!(!is_free(&ModelCard::from(unpriced)));
    }

    #[test]
    fn the_go_usage_turns_used_percentages_into_left_shares() {
        let page: WireUsagePage = serde_json::from_value(serde_json::json!({
            "usage": {
                "rolling": { "status": "ok", "percent": 30, "resetsAt": "2026-11-21T15:00:00.000Z" },
                "weekly": { "status": "rate-limited", "percent": 100, "resetsAt": "2026-11-23T00:00:00.000Z" },
                "monthly": { "status": "ok", "percent": 50, "resetsAt": "2026-12-01T00:00:00.000Z" }
            }
        }))
        .unwrap();
        assert_eq!(
            allowance(&page),
            Some(Allowance {
                amount: "5h 70% wk 0% mo 50%".to_owned(),
                kind: String::new(),
            })
        );
    }

    #[test]
    fn a_usage_page_reports_only_the_meters_it_carries() {
        let partial: WireUsagePage = serde_json::from_value(serde_json::json!({
            "usage": { "rolling": { "percent": 12.6 } }
        }))
        .unwrap();
        assert_eq!(
            allowance(&partial).unwrap().amount,
            "5h 87%",
            "absent windows stay out, a present one is read"
        );

        let over: WireUsagePage = serde_json::from_value(serde_json::json!({
            "usage": { "monthly": { "percent": 140 } }
        }))
        .unwrap();
        assert_eq!(
            allowance(&over).unwrap().amount,
            "mo 0%",
            "an overdrawn window clamps at nothing left"
        );

        let empty: WireUsagePage = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(allowance(&empty), None);
        let no_percent: WireUsagePage = serde_json::from_value(serde_json::json!({
            "usage": { "rolling": { "status": "ok" } }
        }))
        .unwrap();
        assert_eq!(allowance(&no_percent), None);
    }

    #[test]
    fn only_chat_rows_and_advertised_modality_verdicts_survive() {
        let page: WireModelsPage = serde_json::from_value(serde_json::json!({
            "data": [
                { "id": "embed", "type": "embedding" },
                { "id": "text", "type": "chat", "modalities": { "input": ["text"] } },
                { "id": "quiet", "type": "chat" }
            ]
        }))
        .unwrap();
        let text: Vec<ModelCard> = page
            .data
            .into_iter()
            .filter(is_text)
            .map(ModelCard::from)
            .collect();
        assert_eq!(text.len(), 2);
        assert_eq!(text[0].supports_vision, Some(false));
        assert_eq!(text[1].supports_vision, None, "no modalities stays unknown");
    }
}

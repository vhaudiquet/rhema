//! Live smoke tests against the real AI Gateway. Ignored by default,
//! CI and plain `cargo test` never hit the network.
//!
//! Run with:
//!
//! ```sh
//! AI_GATEWAY_API_KEY=... cargo test -p rhema-provider-vercel --all-features -- --ignored
//! ```
//!
//! The key is an AI Gateway API key; it must belong to a team whose
//! credit balance can answer a trivial completion. The catalog calls
//! are public, but the key rides them anyway, the same header every
//! real request carries.

use rhema_core::{
    ChatParams, Content, Event, EventSink, Message, ModelProvider, ModelRequest, Role,
};
use rhema_provider::ModelListing;
use rhema_provider_vercel::{FEATURED_MODELS, VercelProvider};

struct NullSink;

impl EventSink for NullSink {
    fn emit(&mut self, _event: Event<'_>) {}
}

/// The live AI Gateway key; set `AI_GATEWAY_API_KEY` to run these
/// tests.
fn live_key() -> String {
    std::env::var("AI_GATEWAY_API_KEY")
        .unwrap_or_else(|_| panic!("set AI_GATEWAY_API_KEY to run the live test"))
}

/// The model a trivial completion is asked of; override for variety.
fn live_model() -> String {
    std::env::var("VERCEL_MODEL").unwrap_or_else(|_| "zai/glm-5.3-flash".to_owned())
}

#[tokio::test]
#[ignore = "hits the live AI Gateway; set AI_GATEWAY_API_KEY and run with `cargo test -p rhema-provider-vercel --all-features -- --ignored`"]
async fn live_gateway_lists_its_catalog() {
    let models = VercelProvider::new(live_key())
        .list_models()
        .await
        .expect("the live models call succeeds");
    assert!(
        !models.is_empty(),
        "expected at least one language model, got {models:?}"
    );
    // The ids carry the gateway's creator/model spelling the pass
    // table and the pin both spell.
    assert!(
        models.iter().all(|model| model.id.contains('/')),
        "every id names its creator: {:?}",
        models.first().map(|model| model.id.clone())
    );
}

#[tokio::test]
#[ignore = "hits the live AI Gateway; set AI_GATEWAY_API_KEY and run with `cargo test -p rhema-provider-vercel --all-features -- --ignored`"]
async fn live_token_pass_lists_the_featured_set() {
    let models = VercelProvider::token_pass(live_key())
        .list_models()
        .await
        .expect("the live models call succeeds");
    let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
    assert_eq!(ids, FEATURED_MODELS, "the pass serves the featured set");
}

#[tokio::test]
#[ignore = "hits the live AI Gateway; set AI_GATEWAY_API_KEY and run with `cargo test -p rhema-provider-vercel --all-features -- --ignored`"]
async fn live_gateway_answers_a_trivial_prompt() {
    let provider = VercelProvider::new(live_key());
    let request = ModelRequest {
        system: None,
        messages: vec![Message::text(Role::User, "Reply with exactly: ok")],
        tools: vec![],
        params: ChatParams::new(live_model()),
    };
    let mut sink = NullSink;
    let out = provider
        .complete(request, &mut sink)
        .await
        .expect("the live streaming call succeeds");

    let text = out
        .message
        .content
        .iter()
        .filter_map(|content| match content {
            Content::Text(text) => Some(text.clone()),
            _ => None,
        })
        .collect::<String>();
    assert!(
        !text.trim().is_empty(),
        "expected non-empty text, got {out:?}"
    );
}

#[tokio::test]
#[ignore = "hits the live AI Gateway; set AI_GATEWAY_API_KEY and run with `cargo test -p rhema-provider-vercel --all-features -- --ignored`"]
async fn live_allowance_reads_the_credits() {
    let allowance = VercelProvider::new(live_key())
        .allowance()
        .await
        .expect("the live credits call succeeds");
    assert!(
        allowance.amount.starts_with('$'),
        "the gateway's figure is a dollar amount: {allowance:?}"
    );
}

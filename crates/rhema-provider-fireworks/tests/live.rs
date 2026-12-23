//! Live smoke test against the real Fireworks.ai API. Ignored by default,
//! CI and plain `cargo test` never hit the network.
//!
//! Run with:
//!
//! ```sh
//! FIREWORKS_API_KEY=... cargo test -p rhema-provider-fireworks --all-features -- --ignored
//! ```

use rhema_core::{
    ChatParams, Content, Event, EventSink, Message, ModelProvider, ModelRequest, Role,
};
use rhema_provider::ModelListing;
use rhema_provider_fireworks::{DEFAULT_MODEL, FireworksProvider};

struct NullSink;

impl EventSink for NullSink {
    fn emit(&mut self, _event: Event<'_>) {}
}

/// The live key; set `FIREWORKS_API_KEY` to run these tests.
fn live_key() -> String {
    std::env::var("FIREWORKS_API_KEY")
        .unwrap_or_else(|_| panic!("set FIREWORKS_API_KEY to run the live test"))
}

/// The model a trivial completion is asked of; override for variety.
fn live_model() -> String {
    std::env::var("FIREWORKS_MODEL").unwrap_or_else(|_| DEFAULT_MODEL.to_owned())
}

#[tokio::test]
#[ignore = "hits the live Fireworks API; set FIREWORKS_API_KEY and run with `cargo test -p rhema-provider-fireworks --all-features -- --ignored`"]
async fn live_fireworks_lists_its_serverless_catalog() {
    let models = FireworksProvider::new(live_key())
        .list_models()
        .await
        .expect("the live models call succeeds");
    assert!(
        !models.is_empty(),
        "the Fireworks catalog lists serverless chat models"
    );
    assert!(
        models
            .iter()
            .any(|model| model.id.starts_with("accounts/fireworks/")),
        "model ids are Fireworks resource names"
    );
}

#[tokio::test]
#[ignore = "hits the live Fireworks API; set FIREWORKS_API_KEY and run with `cargo test -p rhema-provider-fireworks --all-features -- --ignored`"]
async fn live_fireworks_answers_a_trivial_prompt() {
    let provider = FireworksProvider::new(live_key());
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
    assert!(
        out.usage.input_tokens > 0,
        "the terminal event carries token accounting, got {:?}",
        out.usage
    );
}

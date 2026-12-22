//! Offline integration tests: the Savant catalog filter, the chat
//! request shape, opaque reasoning replay, and the fixed temperature.

use rhema_core::{
    ChatParams, Content, Event, EventSink, Message, ModelProvider, ModelRequest, Role, StopReason,
};
use rhema_provider::ModelListing;
use rhema_provider_subq::SubQProvider;
use serde_json::json;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

struct Collector(Vec<String>);

impl Collector {
    fn new() -> Self {
        Self(Vec::new())
    }
}

impl EventSink for Collector {
    fn emit(&mut self, event: Event<'_>) {
        self.0.push(format!("{event:?}"));
    }
}

fn sse(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(body.to_owned())
}

fn request() -> ModelRequest {
    ModelRequest {
        system: None,
        messages: vec![Message::text(Role::User, "hi")],
        tools: vec![],
        params: ChatParams::new("subq-savant-1.4"),
    }
}

#[tokio::test]
async fn the_listing_keeps_only_savant_models() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .and(header("authorization", "Bearer key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list",
            "data": [
                { "id": "subq-snap-1.3", "name": "SubQ Snap 1.3" },
                { "id": "subq-savant-latest", "name": "SubQ Savant Latest" },
                { "id": "subq-savant-1.4", "name": "SubQ Savant 1.4" },
                { "id": "subq-snap-latest", "name": "SubQ Snap Latest" }
            ]
        })))
        .mount(&server)
        .await;
    let provider = SubQProvider::new("key").with_base_url(server.uri());
    let models = provider.list_models().await.expect("listing answers");
    let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
    assert_eq!(ids, vec!["subq-savant-1.4", "subq-savant-latest"]);
    assert_eq!(models[0].display_name, "SubQ Savant 1.4");
    assert_eq!(models[1].display_name, "SubQ Savant Latest");
}

#[tokio::test]
async fn opaque_reasoning_is_replayed_but_never_streamed_to_the_transcript() {
    let server = MockServer::start().await;
    let stream = [
        "data: {\"choices\":[{\"delta\":{\"reasoning\":\"rt1.encrypted-blob\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_0\",\"type\":\"function\",\"function\":{\"name\":\"echo\",\"arguments\":\"{}\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n",
    ]
    .concat();
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(header("authorization", "Bearer key"))
        .respond_with(sse(&stream))
        .expect(1)
        .mount(&server)
        .await;
    let provider = SubQProvider::new("key").with_base_url(server.uri());
    let mut sink = Collector::new();
    let out = provider
        .complete(request(), &mut sink)
        .await
        .expect("chat route answers");
    assert!(
        !sink.0.iter().any(|line| line.contains("ThinkingDelta")),
        "opaque reasoning must not reach the transcript: {:?}",
        sink.0
    );
    assert_eq!(out.stop_reason, StopReason::ToolUse);
    assert_eq!(
        out.message.content,
        vec![Content::ToolCall(rhema_core::ToolCall {
            id: "call_0".into(),
            name: "echo".into(),
            args: json!({}),
            provider_data: json!({ "reasoning": "rt1.encrypted-blob" }),
        })]
    );
}

#[tokio::test]
async fn the_request_clamps_temperature_and_replays_reasoning() {
    let server = MockServer::start().await;
    let stream = [
        "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    ]
    .concat();
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(sse(&stream))
        .expect(1)
        .mount(&server)
        .await;
    let provider = SubQProvider::new("key").with_base_url(server.uri());
    let mut req = request();
    req.params.temperature = Some(0.2);
    req.params.session_id = Some("conversation-1".into());
    req.params.thinking = rhema_core::request::ThinkingEffort::Max;
    req.messages.push(Message {
        annotations: Default::default(),
        role: Role::Assistant,
        content: vec![Content::ToolCall(rhema_core::ToolCall {
            id: "call_0".into(),
            name: "echo".into(),
            args: json!({}),
            provider_data: json!({ "reasoning": "rt1.encrypted-blob" }),
        })],
    });
    req.messages.push(Message {
        annotations: Default::default(),
        role: Role::Tool,
        content: vec![Content::ToolResult(rhema_core::ToolResult::success(
            "call_0", "1",
        ))],
    });
    let mut sink = Collector::new();
    let out = provider
        .complete(req, &mut sink)
        .await
        .expect("chat route answers");
    assert_eq!(out.message.content, vec![Content::Text("ok".into())]);

    let received = server.received_requests().await.expect("requests");
    let body: serde_json::Value = serde_json::from_slice(&received[0].body).unwrap();
    assert_eq!(body["temperature"], json!(1.0), "{body}");
    assert_eq!(body["reasoning_effort"], json!("max"), "{body}");
    assert_eq!(body["prompt_cache_key"], json!("conversation-1"), "{body}");
    assert_eq!(
        body["stream_options"],
        json!({ "include_usage": true }),
        "{body}"
    );
    let assistant = &body["messages"][1];
    assert_eq!(assistant["role"], "assistant", "{body}");
    assert_eq!(
        assistant["reasoning"],
        json!("rt1.encrypted-blob"),
        "{body}"
    );
    assert!(assistant.get("reasoning_content").is_none(), "{body}");
}

#[tokio::test]
async fn a_text_turn_keeps_its_opaque_reasoning_for_the_next_request() {
    let server = MockServer::start().await;
    let stream = [
        "data: {\"choices\":[{\"delta\":{\"reasoning\":\"rt1.text-turn\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"answer\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    ]
    .concat();
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(sse(&stream))
        .expect(2)
        .mount(&server)
        .await;
    let provider = SubQProvider::new("key").with_base_url(server.uri());
    let mut sink = Collector::new();
    let out = provider
        .complete(request(), &mut sink)
        .await
        .expect("chat route answers");
    assert_eq!(
        out.message
            .annotations
            .get(rhema_provider_openai_compatible::wire::OPAQUE_REASONING_ANNOTATION),
        Some(&json!("rt1.text-turn"))
    );
    assert!(
        !sink.0.iter().any(|line| line.contains("ThinkingDelta")),
        "opaque reasoning must not reach the transcript: {:?}",
        sink.0
    );

    let mut follow_up = request();
    follow_up.messages.push(out.message);
    follow_up.messages.push(Message::text(Role::User, "next"));
    let mut sink = Collector::new();
    provider
        .complete(follow_up, &mut sink)
        .await
        .expect("second route answers");
    let received = server.received_requests().await.expect("requests");
    let body: serde_json::Value = serde_json::from_slice(&received[1].body).unwrap();
    assert_eq!(
        body["messages"][1]["reasoning"],
        json!("rt1.text-turn"),
        "{body}"
    );
}

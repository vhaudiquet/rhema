//! Offline integration tests: the provider against an in-process wiremock
//! server speaking Fireworks' Responses and chat-completions SSE, and its
//! control-plane model catalog. Zero network.

use rhema_core::request::ThinkingEffort;
use rhema_core::{
    ChatParams, Content, Event, EventSink, Message, ModelProvider, ModelRequest, ProviderError,
    Role, StopReason, ToolCall, ToolResult, ToolSpec, Usage,
};
use rhema_provider::ModelListing;
use rhema_provider_fireworks::{DEFAULT_MODEL, FireworksProvider};
use rhema_provider_openai_compatible::Api;
use serde_json::{Value, json};
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, Respond, ResponseTemplate};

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

fn request() -> ModelRequest {
    ModelRequest {
        system: Some("be terse".into()),
        messages: vec![Message::text(Role::User, "hi")],
        tools: vec![ToolSpec::new(
            "echo",
            "echoes a value",
            json!({ "type": "object", "properties": { "x": { "type": "integer" } } }),
        )],
        params: ChatParams::new(DEFAULT_MODEL),
    }
}

fn sse(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(body.to_owned())
}

fn responses_sse() -> String {
    [
        r#"data: {"type":"response.created","response":{"status":"in_progress"}}"#,
        r#"data: {"type":"response.reasoning_summary_text.delta","delta":"think "}"#,
        r#"data: {"type":"response.output_text.delta","delta":"Hel"}"#,
        r#"data: {"type":"response.output_text.delta","delta":"lo"}"#,
        r#"data: {"type":"response.output_item.added","output_index":2,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"echo","arguments":""}}"#,
        r#"data: {"type":"response.function_call_arguments.delta","call_id":"call_1","delta":"{\"x\":1}"}"#,
        r#"data: {"type":"response.output_item.done","output_index":2,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"echo","arguments":"{\"x\":1}","status":"completed"}}"#,
        r#"data: {"type":"response.completed","response":{"status":"completed","usage":{"prompt_tokens":12,"completion_tokens":5,"prompt_tokens_details":{"cached_tokens":3}}}}"#,
    ]
    .map(|line| format!("{line}\n\n"))
    .concat()
}

fn chat_sse() -> String {
    [
        r#"data: {"choices":[{"delta":{"reasoning_content":"plan "}}]}"#,
        r#"data: {"choices":[{"delta":{"content":"Hi"}}]}"#,
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"echo","arguments":"{\"x\":"}}]}}]}"#,
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"1}"}}]}}]}"#,
        r#"data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":8,"completion_tokens":3,"total_tokens":11,"prompt_tokens_details":{"cached_tokens":2}}}"#,
        "data: [DONE]",
    ]
    .map(|line| format!("{line}\n\n"))
    .concat()
}

#[tokio::test]
async fn defaults_to_the_responses_route_with_store_false_and_fireworks_usage() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .and(header("authorization", "Bearer secret-key"))
        .respond_with(sse(&responses_sse()))
        .mount(&server)
        .await;

    let provider = FireworksProvider::new("secret-key").with_base_url(server.uri());
    let mut sink = Collector::new();
    let mut req = request();
    req.params.session_id = Some("conversation-1".into());
    req.params.thinking = ThinkingEffort::High;
    let out = provider
        .complete(req, &mut sink)
        .await
        .expect("the Responses route answers");

    assert_eq!(out.message.role, Role::Assistant);
    assert_eq!(
        out.message.content,
        vec![
            Content::Text("Hello".into()),
            Content::ToolCall(ToolCall {
                id: "call_1".into(),
                name: "echo".into(),
                args: json!({ "x": 1 }),
                provider_data: json!({ "reasoning": "think " }),
            }),
        ]
    );
    assert_eq!(out.stop_reason, StopReason::ToolUse);
    assert_eq!(
        out.usage,
        Usage {
            cost_usd: None,
            input_tokens: 12,
            output_tokens: 5,
            cached_input_tokens: 3,
        }
    );
    assert_eq!(
        sink.0,
        vec![
            "ThinkingDelta(\"think \")".to_owned(),
            "TextDelta(\"Hel\")".to_owned(),
            "TextDelta(\"lo\")".to_owned(),
            "ToolCallStart { id: \"call_1\", name: \"echo\" }".to_owned(),
            "ToolCallArgsDelta { id: \"call_1\", delta: \"{\\\"x\\\":1}\" }".to_owned(),
            "Usage(Usage { input_tokens: 12, output_tokens: 5, cached_input_tokens: 3 })"
                .to_owned(),
        ]
    );

    let received = server
        .received_requests()
        .await
        .expect("request recording is on");
    assert_eq!(received.len(), 1);
    let body: Value = serde_json::from_slice(&received[0].body).expect("json body");
    assert_eq!(body["model"], DEFAULT_MODEL);
    assert_eq!(body["stream"], json!(true));
    assert_eq!(body["store"], json!(false));
    assert_eq!(body["instructions"], "be terse");
    assert_eq!(body["prompt_cache_key"], "conversation-1");
    assert_eq!(body["reasoning"], json!({ "effort": "high" }));
    assert!(body.get("cache_control").is_none(), "{body}");
    assert!(body.get("session_id").is_none(), "{body}");
    assert_eq!(
        body["tools"][0],
        json!({
            "type": "function",
            "name": "echo",
            "description": "echoes a value",
            "parameters": {
                "type": "object",
                "properties": { "x": { "type": "integer" } }
            }
        })
    );
    assert_eq!(
        body["input"][0],
        json!({ "type": "message", "role": "user", "content": "hi" })
    );
}

#[tokio::test]
async fn the_chat_dialect_speaks_reasoning_content_tools_and_usage() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(header("authorization", "Bearer secret-key"))
        .respond_with(sse(&chat_sse()))
        .mount(&server)
        .await;

    let provider = FireworksProvider::new("secret-key")
        .with_base_url(server.uri())
        .with_api(Api::Chat);
    let mut sink = Collector::new();
    let mut req = request();
    req.params.session_id = Some("conversation-1".into());
    req.params.thinking = ThinkingEffort::Minimal;
    let out = provider
        .complete(req, &mut sink)
        .await
        .expect("the chat route answers");

    assert_eq!(
        out.message.content,
        vec![
            Content::Text("Hi".into()),
            Content::ToolCall(ToolCall {
                id: "call_1".into(),
                name: "echo".into(),
                args: json!({ "x": 1 }),
                provider_data: json!({ "reasoning": "plan " }),
            }),
        ]
    );
    assert_eq!(out.stop_reason, StopReason::ToolUse);
    assert_eq!(
        out.usage,
        Usage {
            cost_usd: None,
            input_tokens: 8,
            output_tokens: 3,
            cached_input_tokens: 2,
        }
    );

    let received = server
        .received_requests()
        .await
        .expect("request recording is on");
    let body: Value = serde_json::from_slice(&received[0].body).expect("json body");
    assert_eq!(body["model"], DEFAULT_MODEL);
    assert_eq!(body["stream"], json!(true));
    assert_eq!(
        body["stream_options"],
        json!({ "include_usage": true }),
        "{body}"
    );
    assert_eq!(body["prompt_cache_key"], "conversation-1", "{body}");
    assert_eq!(
        body["reasoning_effort"], "low",
        "minimal clamps to Fireworks' lowest documented tier: {body}"
    );
    assert_eq!(body["messages"][0]["role"], "system");
    assert_eq!(body["messages"][1]["role"], "user");
    assert_eq!(
        body["tools"][0]["function"]["name"], "echo",
        "chat keeps the nested OpenAI tool shape: {body}"
    );
}

#[tokio::test]
async fn chat_replays_assistant_reasoning_content_ahead_of_tool_results() {
    let server = MockServer::start().await;
    let body = [
        r#"data: {"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":1}}"#,
        "data: [DONE]",
    ]
    .map(|line| format!("{line}\n\n"))
    .concat();
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(sse(&body))
        .mount(&server)
        .await;

    let provider = FireworksProvider::new("key")
        .with_base_url(server.uri())
        .with_api(Api::Chat);
    let mut sink = Collector::new();
    let mut req = request();
    req.messages = vec![
        Message::text(Role::User, "list files"),
        Message {
            annotations: Default::default(),
            role: Role::Assistant,
            content: vec![
                Content::Text("checking".into()),
                Content::ToolCall(ToolCall {
                    id: "call_0".into(),
                    name: "list_dir".into(),
                    args: json!({ "path": "." }),
                    provider_data: json!({ "reasoning": "I should check the tree." }),
                }),
            ],
        },
        Message {
            annotations: Default::default(),
            role: Role::Tool,
            content: vec![Content::ToolResult(ToolResult::success(
                "call_0",
                "[\"src\"]",
            ))],
        },
    ];
    let out = provider
        .complete(req, &mut sink)
        .await
        .expect("the chat route answers");
    assert_eq!(out.message.content, vec![Content::Text("ok".into())]);

    let received = server
        .received_requests()
        .await
        .expect("request recording is on");
    let body: Value = serde_json::from_slice(&received[0].body).expect("json body");
    let messages = body["messages"].as_array().expect("messages");
    assert_eq!(messages.len(), 4, "{body}");
    assert_eq!(messages[0]["role"], "system");
    assert_eq!(messages[1]["role"], "user");
    assert_eq!(messages[2]["role"], "assistant");
    assert_eq!(messages[2]["content"], "checking");
    assert_eq!(
        messages[2]["reasoning_content"], "I should check the tree.",
        "Fireworks interleaved thinking needs the chain of thought replayed: {body}"
    );
    assert_eq!(
        messages[2]["tool_calls"][0],
        json!({
            "id": "call_0",
            "type": "function",
            "function": { "name": "list_dir", "arguments": "{\"path\":\".\"}" }
        })
    );
    assert_eq!(messages[3]["role"], "tool");
    assert_eq!(messages[3]["tool_call_id"], "call_0");
}

#[tokio::test]
async fn a_non_2xx_response_maps_to_an_api_error_with_the_body_message() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(404).set_body_string(
                json!({
                    "error": {
                        "type": "not_found_error",
                        "code": "NOT_FOUND",
                        "message": "Model not found, inaccessible, and/or not deployed",
                        "param": "model"
                    }
                })
                .to_string(),
            ),
        )
        .mount(&server)
        .await;

    let provider = FireworksProvider::new("key").with_base_url(server.uri());
    let mut sink = Collector::new();
    let err = provider
        .complete(request(), &mut sink)
        .await
        .expect_err("non-2xx is an error");
    match err {
        ProviderError::Api { message, status } => {
            assert_eq!(status, Some(404));
            assert!(
                message.contains("Model not found, inaccessible, and/or not deployed"),
                "got: {message}"
            );
        }
        other => panic!("expected Api error, got: {other:?}"),
    }
    assert!(sink.0.is_empty());
}

fn card(
    id: &str,
    display_name: &str,
    description: &str,
    context_length: Option<u64>,
    supports_vision: Option<bool>,
) -> rhema_provider::ModelCard {
    rhema_provider::ModelCard {
        display_name: display_name.to_owned(),
        id: id.to_owned(),
        description: description.to_owned(),
        input_token_limit: context_length,
        output_token_limit: None,
        supports_vision,
        supports_chat: true,
        pricing: None,
        family: None,
        release_date: None,
        reasoning_levels: Vec::new(),
    }
}

/// Serves the control-plane catalog in two pages and rejects a request
/// missing the serverless filter or bearer key.
struct CatalogResponder;

impl Respond for CatalogResponder {
    fn respond(&self, request: &wiremock::Request) -> ResponseTemplate {
        let query = request.url.query().unwrap_or_default();
        assert!(
            query.contains("filter=supports_serverless%3Dtrue")
                || query.contains("filter=supports_serverless=true"),
            "{query}"
        );
        assert!(query.contains("pageSize=200"), "{query}");
        let auth = request
            .headers
            .get("authorization")
            .and_then(|value| value.to_str().ok());
        assert_eq!(auth, Some("Bearer key"));
        if query.contains("pageToken=next") {
            ResponseTemplate::new(200).set_body_json(json!({
                "models": [
                    {
                        "name": "accounts/fireworks/models/kimi-k3",
                        "displayName": "Kimi K3",
                        "description": "Kimi.",
                        "contextLength": 1048576,
                        "supportsImageInput": true,
                        "supportsTools": true,
                        "conversationConfig": { "style": "jinja" },
                        "supportsServerless": true,
                        "kind": "HF_BASE_MODEL"
                    }
                ]
            }))
        } else {
            ResponseTemplate::new(200).set_body_json(json!({
                "models": [
                    {
                        "name": "accounts/fireworks/models/glm-5p3-flash",
                        "displayName": "GLM 5.3 Flash",
                        "description": "Fast GLM.",
                        "contextLength": 1048573,
                        "supportsImageInput": false,
                        "supportsTools": true,
                        "conversationConfig": { "style": "jinja" },
                        "supportsServerless": true,
                        "kind": "HF_BASE_MODEL"
                    },
                    {
                        "name": "accounts/fireworks/models/not-chat",
                        "displayName": "Not Chat",
                        "supportsTools": false,
                        "supportsServerless": true,
                        "kind": "HF_BASE_MODEL"
                    },
                    {
                        "name": "accounts/fireworks/models/embed",
                        "supportsTools": true,
                        "conversationConfig": {},
                        "supportsServerless": true,
                        "kind": "EMBEDDING_MODEL"
                    },
                    {
                        "name": "accounts/fireworks/models/not-serverless",
                        "supportsTools": true,
                        "conversationConfig": {},
                        "supportsServerless": false
                    }
                ],
                "nextPageToken": "next"
            }))
        }
    }
}

#[tokio::test]
async fn list_models_reads_every_control_plane_page_and_keeps_chat_models() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/accounts/fireworks/models"))
        .respond_with(CatalogResponder)
        .mount(&server)
        .await;

    let provider =
        FireworksProvider::new("key").with_base_url(format!("{}/inference/v1", server.uri()));
    let models = provider.list_models().await.expect("listing answers");
    assert_eq!(
        models,
        vec![
            card(
                "accounts/fireworks/models/glm-5p3-flash",
                "GLM 5.3 Flash",
                "Fast GLM.",
                Some(1_048_573),
                Some(false),
            ),
            card(
                "accounts/fireworks/models/kimi-k3",
                "Kimi K3",
                "Kimi.",
                Some(1_048_576),
                Some(true),
            ),
        ]
    );
    assert_eq!(
        server.received_requests().await.expect("requests").len(),
        2,
        "the nextPageToken asks for the second page"
    );
}

#[tokio::test]
async fn a_plain_base_override_reads_the_openai_models_page() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .and(header("authorization", "Bearer key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list",
            "data": [
                {
                    "id": "accounts/fireworks/models/glm-5p3-flash",
                    "name": "GLM 5.3 Flash",
                    "context_length": 1048573
                },
                { "id": "accounts/fireworks/models/embedding-v1" }
            ]
        })))
        .mount(&server)
        .await;

    let provider = FireworksProvider::new("key").with_base_url(server.uri());
    let models = provider.list_models().await.expect("listing answers");
    assert_eq!(
        models,
        vec![card(
            "accounts/fireworks/models/glm-5p3-flash",
            "GLM 5.3 Flash",
            "",
            Some(1_048_573),
            None,
        )],
        "the generic listing drops non-text ids"
    );
}

#[tokio::test]
async fn the_control_plane_listing_reads_the_next_page_token_query() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/accounts/fireworks/models"))
        .and(query_param("pageToken", "next"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "models": [{
                "name": "accounts/fireworks/models/kimi-k3",
                "supportsTools": true,
                "supportsServerless": true
            }]
        })))
        .mount(&server)
        .await;

    // The first page without a token cannot be matched by the token
    // mock; a responder answers it, the token mock then serves page two.
    struct FirstPage;
    impl Respond for FirstPage {
        fn respond(&self, _request: &wiremock::Request) -> ResponseTemplate {
            ResponseTemplate::new(200).set_body_json(json!({
                "models": [{
                    "name": "accounts/fireworks/models/glm-5p3-flash",
                    "supportsTools": true,
                    "supportsServerless": true
                }],
                "nextPageToken": "next"
            }))
        }
    }
    Mock::given(method("GET"))
        .and(path("/v1/accounts/fireworks/models"))
        .respond_with(FirstPage)
        .mount(&server)
        .await;

    let provider =
        FireworksProvider::new("key").with_base_url(format!("{}/inference/v1", server.uri()));
    let models = provider.list_models().await.expect("listing answers");
    let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "accounts/fireworks/models/glm-5p3-flash",
            "accounts/fireworks/models/kimi-k3"
        ]
    );
}

#[tokio::test]
async fn a_malformed_arguments_payload_round_trips_under_fireworks_wrapper() {
    let server = MockServer::start().await;
    let body = [
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"echo","arguments":"{not json"}}]}}]}"#,
        r#"data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
        "data: [DONE]",
    ]
    .map(|line| format!("{line}\n\n"))
    .concat();
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(sse(&body))
        .mount(&server)
        .await;

    let provider = FireworksProvider::new("key")
        .with_base_url(server.uri())
        .with_api(Api::Chat);
    let mut sink = Collector::new();
    let out = provider
        .complete(request(), &mut sink)
        .await
        .expect("the malformed call still round-trips");
    let Content::ToolCall(call) = &out.message.content[0] else {
        panic!("expected a tool call, got {:?}", out.message.content);
    };
    assert_eq!(call.args, json!({ "_fireworks_args_text": "{not json" }));
}

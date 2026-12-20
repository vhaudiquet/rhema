//! Integration tests for rhema-host-agent.
#![cfg(feature = "mock")]

//! Turn semantics through the scripted provider: history shape, session
//! continuation, the step budget, and persistence/resume.

use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use rhema_core::{
    Content, Event, EventSink, Message, MockProvider, ModelOutput, Role, Session, StopReason,
    ToolCall, Usage,
};
use rhema_host_agent::{AllowAll, HostAgent, HostAgentConfig};
use serde_json::json;

struct NullSink;

impl EventSink for NullSink {
    fn emit(&mut self, _event: Event<'_>) {}
}

fn tool_call(id: &str, name: &str, args: serde_json::Value) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: name.into(),
        args,

        provider_data: serde_json::Value::Null,
    }
}

fn tool_use_output(call: ToolCall) -> ModelOutput {
    ModelOutput {
        message: Message {
            annotations: Default::default(),
            role: Role::Assistant,
            content: vec![Content::ToolCall(call)],
        },
        stop_reason: StopReason::ToolUse,
        usage: Usage::default(),
    }
}

fn end_turn_output(text: &str) -> ModelOutput {
    ModelOutput {
        message: Message::text(Role::Assistant, text),
        stop_reason: StopReason::EndTurn,
        usage: Usage::default(),
    }
}

/// The constructor takes the provider as a concrete value or as a
/// shared handle; both satisfy `impl ModelProvider`.
#[test]
fn the_provider_arrives_directly_or_shared() {
    let _direct = HostAgentConfig::new(MockProvider::new(Vec::new()), "m", ".", AllowAll);
    let _shared = HostAgentConfig::new(Arc::new(MockProvider::new(Vec::new())), "m", ".", AllowAll);
}

#[tokio::test]
async fn a_turn_writes_the_file_and_keeps_the_history_shape() {
    let root = tempfile::tempdir().unwrap();
    let provider = Arc::new(MockProvider::new(vec![
        tool_use_output(tool_call(
            "call_1",
            "bash",
            json!({ "command": "printf hello > notes.txt" }),
        )),
        end_turn_output("wrote notes.txt"),
    ]));
    let mut agent = HostAgent::new(HostAgentConfig::new(
        provider,
        "mock-model",
        root.path(),
        AllowAll,
    ))
    .unwrap();
    let mut sink = NullSink;

    let output = agent.turn("create notes.txt", &mut sink).await.unwrap();

    assert_eq!(output.stop_reason, StopReason::EndTurn);
    assert_eq!(
        std::fs::read_to_string(root.path().join("notes.txt")).unwrap(),
        "hello"
    );
    let roles: Vec<_> = agent.session().history.iter().map(|m| m.role).collect();
    assert_eq!(
        roles,
        [Role::User, Role::Assistant, Role::Tool, Role::Assistant]
    );
    assert_eq!(
        agent.session().history[3],
        Message::text(Role::Assistant, "wrote notes.txt")
    );
}

#[tokio::test]
async fn a_second_turn_continues_the_same_session() {
    let root = tempfile::tempdir().unwrap();
    let provider = Arc::new(MockProvider::new(vec![
        tool_use_output(tool_call(
            "call_1",
            "bash",
            json!({ "command": "printf a > a.txt" }),
        )),
        end_turn_output("done one"),
        end_turn_output("done two"),
    ]));
    let mut agent = HostAgent::new(HostAgentConfig::new(
        provider,
        "mock-model",
        root.path(),
        AllowAll,
    ))
    .unwrap();
    let mut sink = NullSink;

    agent.turn("first", &mut sink).await.unwrap();
    agent.turn("second", &mut sink).await.unwrap();

    assert_eq!(agent.session().history.len(), 6);
    assert_eq!(
        agent.session().history[4],
        Message::text(Role::User, "second")
    );
    assert_eq!(
        agent.session().history[5],
        Message::text(Role::Assistant, "done two")
    );
}

#[tokio::test]
async fn retrying_a_finished_turn_returns_its_answer_without_a_request() {
    let root = tempfile::tempdir().unwrap();
    let provider = Arc::new(MockProvider::new(Vec::new()));
    let answer = Message::text(Role::Assistant, "already answered");
    let session = Session {
        history: vec![Message::text(Role::User, "first"), answer.clone()],
        ..Session::default()
    };
    let mut agent = HostAgent::from_session(
        HostAgentConfig::new(provider, "mock-model", root.path(), AllowAll),
        session,
    )
    .unwrap();
    let before = agent.session().clone();
    let mut sink = NullSink;

    let output = agent
        .retry_turn_with_cancel(&mut sink, Arc::new(AtomicBool::new(false)))
        .await
        .unwrap();

    assert_eq!(output.message, answer);
    assert_eq!(output.stop_reason, StopReason::EndTurn);
    assert_eq!(output.usage, Usage::default());
    assert_eq!(
        agent.session(),
        &before,
        "the empty provider was never called"
    );
}

#[tokio::test]
async fn a_turn_past_the_step_budget_returns_the_last_output() {
    let root = tempfile::tempdir().unwrap();
    let provider = Arc::new(MockProvider::new(vec![
        tool_use_output(tool_call("call_1", "list_dir", json!({}))),
        tool_use_output(tool_call("call_2", "list_dir", json!({}))),
    ]));
    let config = HostAgentConfig {
        max_turn_steps: NonZeroU32::new(2).unwrap(),
        ..HostAgentConfig::new(provider, "mock-model", root.path(), AllowAll)
    };
    let mut agent = HostAgent::new(config).unwrap();
    let mut sink = NullSink;

    let out = agent.turn("loop", &mut sink).await.unwrap();
    assert_eq!(out.stop_reason, StopReason::ToolUse);
    assert!(matches!(out.message.content[0], Content::ToolCall(_)));
}

#[tokio::test]
async fn session_round_trips_through_disk_and_resumes() {
    let root = tempfile::tempdir().unwrap();
    let provider = Arc::new(MockProvider::new(vec![
        end_turn_output("first answer"),
        end_turn_output("second answer"),
    ]));
    let mut agent = HostAgent::new(HostAgentConfig::new(
        provider.clone(),
        "mock-model",
        root.path(),
        AllowAll,
    ))
    .unwrap();
    let mut sink = NullSink;
    agent.turn("one", &mut sink).await.unwrap();

    let path = root.path().join("session.json");
    agent.save_session_to(&path).unwrap();
    let loaded = HostAgent::load_session_from(&path).unwrap();
    assert_eq!(&loaded, agent.session());

    let mut resumed = HostAgent::from_session(
        HostAgentConfig::new(provider, "mock-model", root.path(), AllowAll),
        loaded,
    )
    .unwrap();
    assert_eq!(resumed.session().history.len(), 2);
    resumed.turn("two", &mut sink).await.unwrap();
    assert_eq!(resumed.session().history.len(), 4);
    assert_eq!(
        resumed.session().history[0],
        Message::text(Role::User, "one")
    );
    assert_eq!(
        resumed.session().history[2],
        Message::text(Role::User, "two")
    );
}

#[tokio::test]
async fn a_saved_session_round_trips_as_pretty_json() {
    let root = tempfile::tempdir().unwrap();
    let provider = Arc::new(MockProvider::new(vec![end_turn_output("hi")]));
    let mut agent = HostAgent::new(HostAgentConfig::new(
        provider,
        "mock-model",
        root.path(),
        AllowAll,
    ))
    .unwrap();
    let mut sink = NullSink;
    agent.turn("hello", &mut sink).await.unwrap();

    let path = root.path().join("session.json");
    agent.save_session_to(&path).unwrap();
    let raw = std::fs::read_to_string(&path).unwrap();
    // Pretty JSON: multi-line, indented.
    assert!(raw.contains("\n  "));
    let back: Session = serde_json::from_str(&raw).unwrap();
    assert_eq!(back, *agent.session());
}

#[tokio::test]
async fn a_saved_session_lands_private_and_leaves_no_temp() {
    let root = tempfile::tempdir().unwrap();
    let provider = Arc::new(MockProvider::new(vec![end_turn_output("hi")]));
    let mut agent = HostAgent::new(HostAgentConfig::new(
        provider,
        "mock-model",
        root.path(),
        AllowAll,
    ))
    .unwrap();
    let mut sink = NullSink;
    agent.turn("hello", &mut sink).await.unwrap();

    let path = root.path().join("session.json");
    agent.save_session_to(&path).unwrap();
    // Conversation content never lands world-readable: the file is
    // 0600 (the privacy module's contract), and no temp file survives.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "a session file must not be group/world readable"
        );
    }
    let leftovers: Vec<_> = std::fs::read_dir(root.path())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name != "session.json")
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

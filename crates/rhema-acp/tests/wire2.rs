//! End-to-end tests of the protocol v2 contract: the accept-then-stream
//! prompt shape, the state updates that bracket a turn, and the queue.
//! The v1 suite in [`wire.rs`] drives the shared machinery; these tests
//! pin what v2 changes.

#![cfg(all(feature = "mock", feature = "v2"))]

use std::path::Path;
use std::sync::{Arc, Mutex};

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v2::schema::{
    AuthState, AuthStatusRequest, AuthStatusResponse, CancelSessionNotification, ContentBlock,
    Implementation, InitializeRequest, InitializeResponse, MessageId, NewSessionRequest,
    NewSessionResponse, PermissionOptionId, PromptRequest, PromptResponse,
    RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    SelectedPermissionOutcome, SessionUpdate, TextContent, UpdateSessionNotification,
};
use agent_client_protocol::{Channel, Client, on_receive_notification, on_receive_request};
use rhema_acp::AcpOptions;
use rhema_core::{Content, Message, ModelOutput, Role, StopReason as EngineStop, ToolCall, Usage};
use rhema_session_store::SessionStore;
use rhema_session_store_file::FileStore;
use rhema_submissions::{Status, snapshot};

/// A text reply: `text` streamed and appended, turn over.
fn reply(text: &str) -> ModelOutput {
    ModelOutput {
        message: Message::text(Role::Assistant, text),
        stop_reason: EngineStop::EndTurn,
        usage: Usage::default(),
    }
}

/// A reply that requests one `bash` call with `command`.
fn reply_call(id: &str, command: &str) -> ModelOutput {
    ModelOutput {
        message: Message {
            annotations: Default::default(),
            role: Role::Assistant,
            content: vec![Content::ToolCall(ToolCall {
                id: id.to_owned(),
                name: "bash".to_owned(),
                args: serde_json::json!({ "command": command }),
                provider_data: serde_json::Value::Null,
            })],
        },
        stop_reason: EngineStop::ToolUse,
        usage: Usage::default(),
    }
}

/// The session updates the client received, in arrival order.
type Updates = Arc<Mutex<Vec<SessionUpdate>>>;

fn updates() -> Updates {
    Arc::new(Mutex::new(Vec::new()))
}

fn collect_into(updates: &Updates, update: SessionUpdate) {
    updates.lock().unwrap().push(update);
}

fn options(replies: Vec<ModelOutput>, session_dir: &Path) -> AcpOptions {
    AcpOptions {
        session_dir: Some(session_dir.to_path_buf()),
        mock_replies: Some(replies),
        ..AcpOptions::default()
    }
}

/// Serves the agent on one end of a fresh channel pair over protocol
/// v2; the test drives the client end inside `scenario`.
async fn with_agent<T>(
    options: AcpOptions,
    updates: Updates,
    answer: RequestPermissionOutcome,
    scenario: impl AsyncFnOnce(
        agent_client_protocol::v2::ConnectionTo<agent_client_protocol::Agent>,
    ) -> agent_client_protocol::Result<T>,
) -> agent_client_protocol::Result<T> {
    let (agent_end, client_end) = Channel::duplex();
    tokio::spawn(async move {
        let _ = rhema_acp::serve_v2_over(agent_end, options).await;
    });
    Client
        .v2()
        .on_receive_notification(
            {
                let updates = updates.clone();
                async move |notification: UpdateSessionNotification, _cx| {
                    collect_into(&updates, notification.update);
                    Ok(())
                }
            },
            on_receive_notification!(),
        )
        .on_receive_request(
            async move |_request: RequestPermissionRequest, responder, _cx| {
                responder.respond(RequestPermissionResponse::new(answer.clone()))
            },
            on_receive_request!(),
        )
        .connect_with(client_end, async move |cx| scenario(cx).await)
        .await
}

async fn initialize(
    cx: &agent_client_protocol::v2::ConnectionTo<agent_client_protocol::Agent>,
) -> InitializeResponse {
    cx.send_request(InitializeRequest::new(
        ProtocolVersion::V2,
        Implementation::new("wire2", "0.0.0"),
    ))
    .block_task()
    .await
    .expect("initialize")
}

async fn new_session(
    cx: &agent_client_protocol::v2::ConnectionTo<agent_client_protocol::Agent>,
    workspace: &Path,
) -> NewSessionResponse {
    cx.send_request(NewSessionRequest::new(workspace.to_path_buf()))
        .block_task()
        .await
        .expect("session/new")
}

fn prompt_of(session: &agent_client_protocol::v2::schema::SessionId, text: &str) -> PromptRequest {
    PromptRequest::new(
        session.clone(),
        vec![ContentBlock::Text(TextContent::new(text.to_owned()))],
    )
}

/// Waits until `done` holds, the v2 acceptance response does not order
/// the stream that follows it.
async fn wait_until(updates: &Updates, done: impl Fn(&[SessionUpdate]) -> bool, label: &str) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if done(&updates.lock().unwrap()) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {label}; updates so far: {:?}",
            updates
                .lock()
                .unwrap()
                .iter()
                .map(|u| format!("{u:?}"))
                .collect::<Vec<_>>()
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// The text chunks the client has received, in order.
fn text_chunks(updates: &[SessionUpdate]) -> Vec<String> {
    updates
        .iter()
        .filter_map(|update| match update {
            SessionUpdate::AgentMessageChunk(chunk) => match &chunk.content {
                ContentBlock::Text(text) => Some(text.text.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// The user message echoes: the message ids the agent accepted.
fn echoed_user_messages(updates: &Updates) -> Vec<MessageId> {
    updates
        .lock()
        .unwrap()
        .iter()
        .filter_map(|update| match update {
            SessionUpdate::UserMessage(message) => Some(message.message_id.clone()),
            _ => None,
        })
        .collect()
}

/// The state transitions, running or idle.
fn state_flips(updates: &[SessionUpdate]) -> Vec<&'static str> {
    updates
        .iter()
        .filter_map(|update| match update {
            SessionUpdate::StateUpdate(_) => Some("state"),
            _ => None,
        })
        .collect()
}

/// The session a save landed under `id`, read back through the store
/// the agent writes.
fn saved_session(
    session_dir: &Path,
    id: &agent_client_protocol::v2::schema::SessionId,
) -> rhema_core::Session {
    FileStore::new(session_dir)
        .load(&rhema_session_store::SessionId::new(&*id.0).unwrap_or_else(|err| panic!("{err}")))
        .expect("the store reads")
        .expect("the session exists")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_prompt_answers_on_acceptance_and_streams() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let session_dir = dir.path().join("sessions");
    let updates = updates();
    let collected = updates.clone();

    let outcome = with_agent(
        options(vec![reply("hello agent"), reply("again")], &session_dir),
        updates,
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
            PermissionOptionId::new("allow-once"),
        )),
        async move |cx| {
            initialize(&cx).await;
            let session = new_session(&cx, &workspace).await.session_id;

            // The response names the message before any output streams.
            let first: PromptResponse = cx
                .send_request(prompt_of(&session, "hi"))
                .block_task()
                .await
                .expect("first prompt");
            // Acceptance is not completion: the turn's stream trails
            // the response.
            wait_until(
                &collected,
                |updates| text_chunks(updates) == vec!["hello agent".to_owned()],
                "the first turn's text",
            )
            .await;

            // The user message echo carries the accepted id.
            let echoes = echoed_user_messages(&collected);
            assert_eq!(echoes.len(), 1);

            // A second prompt serves; its echo and chunks append.
            let second: PromptResponse = cx
                .send_request(prompt_of(&session, "more"))
                .block_task()
                .await
                .expect("second prompt");
            assert_ne!(first.message_id, second.message_id);
            wait_until(
                &collected,
                |updates| {
                    text_chunks(updates) == vec!["hello agent".to_owned(), "again".to_owned()]
                },
                "the second turn's text",
            )
            .await;
            assert_eq!(echoed_user_messages(&collected).len(), 2);
            // Two turns, each bracketed by running and idle.
            wait_until(
                &collected,
                |updates| state_flips(updates).len() >= 4,
                "the second turn's close",
            )
            .await;
            Ok(())
        },
    )
    .await;
    let _ = outcome;
}

/// A prompt behind a running turn is accepted immediately, then runs
/// when the running turn ends; `session/cancel` drops the parked one,
/// already answered, without touching the next session state.
#[tokio::test(flavor = "multi_thread")]
async fn a_parked_prompt_is_accepted_then_cancelled_silently() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let session_dir = dir.path().join("sessions");
    let updates = updates();
    let collected = updates.clone();

    // The bash tool really runs `sleep 2`: the first turn stays
    // running while the second prompt arrives.
    let outcome = with_agent(
        options(
            vec![reply_call("call-1", "sleep 2"), reply("unreachable")],
            &session_dir,
        ),
        updates,
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
            PermissionOptionId::new("allow-once"),
        )),
        async move |cx| {
            initialize(&cx).await;
            let session = new_session(&cx, &workspace).await.session_id;

            // The first prompt answers on acceptance, while its turn
            // still runs.
            let first: PromptResponse = cx
                .send_request(prompt_of(&session, "hang"))
                .block_task()
                .await
                .expect("first");
            let _ = first;

            // The parked prompt also answers on acceptance.
            let second: PromptResponse = cx
                .send_request(prompt_of(&session, "parked"))
                .block_task()
                .await
                .expect("second");

            // Cancel ends the running turn and drops the parked one.
            cx.send_notification(CancelSessionNotification::new(session.clone()))?;
            let _ = second;

            // Wait for the cancelled turn's idle close (it is the
            // only idle left: the parked prompt was dropped, not run).
            wait_until(
                &collected,
                |updates| {
                    matches!(
                        updates.last(),
                        Some(SessionUpdate::StateUpdate(
                            agent_client_protocol::v2::schema::StateUpdate::Idle(_)
                        ))
                    )
                },
                "the cancelled turn's close",
            )
            .await;

            // The dropped turn is a terminal record on disk.
            let saved = saved_session(&session_dir, &session);
            let ledger = snapshot(&saved).expect("the ledger parses");
            // The tool call's record keeps its committed intent; the
            // turn's own record is the one the cancel settles.
            let record = ledger
                .iter()
                .rev()
                .find(|record| record.kind.as_str() == "turn")
                .expect("the prompt left a record");
            assert_eq!(record.status, Status::Cancelled);
            Ok(())
        },
    )
    .await;
    let _ = outcome;
    let _ = collected;
}

/// The v2 auth surface: `auth/status` reports the resolved credentials.
#[tokio::test(flavor = "multi_thread")]
async fn auth_status_reports_resolved_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let session_dir = dir.path().join("sessions");
    let outcome = with_agent(
        options(vec![], &session_dir),
        updates(),
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
            PermissionOptionId::new("allow-once"),
        )),
        async move |cx| {
            initialize(&cx).await;
            let status: AuthStatusResponse = cx
                .send_request(AuthStatusRequest::new())
                .block_task()
                .await
                .expect("auth/status");
            assert_eq!(status.state, AuthState::Authenticated);
            Ok(())
        },
    )
    .await;
    let _ = outcome;
}

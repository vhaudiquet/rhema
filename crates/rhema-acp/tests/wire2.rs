//! End-to-end tests of the protocol v2 contract: the accept-then-stream
//! prompt shape, the state updates that bracket a turn, and the queue.
//! The v1 suite in [`wire.rs`] drives the shared machinery; these tests
//! pin what v2 changes.

#![cfg(feature = "mock")]

use std::path::Path;
use std::sync::{Arc, Mutex};

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v2::schema::{
    AuthState, AuthStatusRequest, AuthStatusResponse, BlobResourceContents,
    CancelSessionNotification, ContentBlock, EmbeddedResource, EmbeddedResourceResource,
    Implementation, InitializeRequest, InitializeResponse, MediaType, MessageId, NewSessionRequest,
    NewSessionResponse, PermissionOptionId, PromptRequest, PromptResponse,
    RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse, ResourceLink,
    SelectedPermissionOutcome, SessionStatus, SessionStatusRequest, SessionStatusResponse,
    SessionUpdate, StateUpdate, TextContent, TextResourceContents, UpdateSessionNotification,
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
    reply_calls(&[(id, command)])
}

/// A reply whose calls all stream before the engine runs any of them.
fn reply_calls(calls: &[(&str, &str)]) -> ModelOutput {
    ModelOutput {
        message: Message {
            annotations: Default::default(),
            role: Role::Assistant,
            content: calls
                .iter()
                .map(|&(id, command)| {
                    Content::ToolCall(ToolCall {
                        id: id.to_owned(),
                        name: "bash".to_owned(),
                        args: serde_json::json!({ "command": command }),
                        provider_data: serde_json::Value::Null,
                    })
                })
                .collect(),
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
        home: Some(rhema_config::Home::under_home(&session_dir.join("home"))),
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

/// The titles carried by tool-call updates, in arrival order.
fn tool_titles(updates: &[SessionUpdate]) -> Vec<(String, String)> {
    updates
        .iter()
        .filter_map(|update| match update {
            SessionUpdate::ToolCallUpdate(call) => call
                .title
                .value()
                .map(|title| (call.tool_call_id.0.to_string(), title.clone())),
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
            SessionUpdate::StateUpdate(StateUpdate::Running(_)) => Some("running"),
            SessionUpdate::StateUpdate(StateUpdate::Idle(_)) => Some("idle"),
            SessionUpdate::StateUpdate(_) => Some("state"),
            _ => None,
        })
        .collect()
}

/// The store holding `id`: a workspace bucket first, then the flat
/// legacy layout.
fn store_for_id(session_dir: &Path, id: &rhema_session_store::SessionId) -> FileStore {
    if let Ok(entries) = std::fs::read_dir(session_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                let store = FileStore::new(path);
                if store.path_for(id).exists() {
                    return store;
                }
            }
        }
    }
    FileStore::new(session_dir)
}

/// The session a save landed under `id`, read back through the store
/// the agent writes.
fn saved_session(
    session_dir: &Path,
    id: &agent_client_protocol::v2::schema::SessionId,
) -> rhema_core::Session {
    let id = rhema_session_store::SessionId::new(&*id.0).unwrap_or_else(|err| panic!("{err}"));
    store_for_id(session_dir, &id)
        .load(&id)
        .expect("the store reads")
        .expect("the session exists")
}

/// v2's prompt takes the file blocks too: the capabilities advertise
/// embedded context, the link spells its path, the small text resource
/// joins inline, the image blob arrives as an image, and the prompt
/// still answers on acceptance.
#[tokio::test(flavor = "multi_thread")]
async fn a_prompt_takes_links_and_embedded_resources() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let session_dir = dir.path().join("sessions");
    let linked = dir.path().join("trace.mp4");
    std::fs::write(&linked, b"mp4 bytes").unwrap();
    let updates = updates();

    // 1x1 transparent PNG.
    const PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

    let outcome = with_agent(
        options(vec![reply("seen")], &session_dir),
        updates.clone(),
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
            PermissionOptionId::new("allow-once"),
        )),
        async move |cx| {
            let init = initialize(&cx).await;
            let prompt_caps = init
                .capabilities
                .session
                .as_ref()
                .and_then(|session| session.prompt.as_ref());
            assert!(
                prompt_caps.is_some_and(|prompt| prompt.embedded_context.is_some()),
                "embedded context is advertised"
            );

            let session = new_session(&cx, &workspace).await;
            let session_id = session.session_id.clone();
            cx.send_request(PromptRequest::new(
                session_id.clone(),
                vec![
                    ContentBlock::Text(TextContent::new("look at these")),
                    ContentBlock::ResourceLink(ResourceLink::new(
                        "trace.mp4",
                        format!("file://{}", linked.display()),
                    )),
                    ContentBlock::Resource(EmbeddedResource::new(
                        EmbeddedResourceResource::TextResourceContents(
                            TextResourceContents::new("notes body", "file:///tmp/notes.txt")
                                .mime_type(MediaType::new("text/plain")),
                        ),
                    )),
                    ContentBlock::Resource(EmbeddedResource::new(
                        EmbeddedResourceResource::BlobResourceContents(
                            BlobResourceContents::new(PNG_B64, "file:///tmp/shot.png")
                                .mime_type(MediaType::new("image/png")),
                        ),
                    )),
                ],
            ))
            .block_task()
            .await
            .expect("prompt answers on acceptance");

            // The acceptance response does not order the stream that
            // follows: wait for the turn to close before reading the
            // checkpoint.
            wait_until(
                &updates,
                |seen| text_chunks(seen) == vec!["seen".to_owned()],
                "the turn's text",
            )
            .await;
            wait_until(
                &updates,
                |seen| state_flips(seen) == vec!["running", "idle"],
                "the turn's close",
            )
            .await;

            // What the model received: the prompt text carries the
            // link's path and the inline notes, and the blob arrived
            // as an image block.
            let saved = saved_session(&session_dir, &session_id);
            let user = saved
                .history
                .iter()
                .rev()
                .find(|message| message.role == Role::User)
                .expect("the prompt sits in history");
            let text = user
                .content
                .iter()
                .find_map(|block| match block {
                    Content::Text(text) => Some(text.clone()),
                    _ => None,
                })
                .expect("the prompt carries text");
            assert!(text.contains("look at these"));
            assert!(text.contains(&linked.display().to_string()));
            assert!(text.contains("notes body"));
            assert_eq!(
                user.content
                    .iter()
                    .filter(|block| matches!(block, Content::Image(_)))
                    .count(),
                1
            );
            Ok(())
        },
    )
    .await;
    let _ = outcome;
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
            let init = initialize(&cx).await;
            assert!(
                init.capabilities
                    .auth
                    .as_ref()
                    .is_some_and(|auth| auth.status.is_some())
            );
            let capabilities =
                &init.meta.expect("Rhema capability metadata")["rs.rhema/capabilities"];
            assert_eq!(capabilities["version"], serde_json::json!(1));
            assert_eq!(capabilities["steering"], serde_json::json!(true));
            assert_eq!(capabilities["mcp"], serde_json::json!(true));
            let session = new_session(&cx, &workspace).await;
            let select = session
                .config_options
                .iter()
                .find(|option| {
                    option.category.as_ref()
                        == Some(
                            &agent_client_protocol::v2::schema::SessionConfigOptionCategory::Model,
                        )
                })
                .expect("session/new advertises a Model select");
            let kind = match &select.kind {
                agent_client_protocol::v2::schema::SessionConfigKind::Select(select) => select,
                _ => panic!("the Model option is a select"),
            };
            let agent_client_protocol::v2::schema::SessionConfigSelectOptions::Ungrouped(choices) =
                &kind.options
            else {
                panic!("the Model select's choices are ungrouped");
            };
            let first = choices
                .iter()
                .find(|option| option.value.0.as_ref() == "mock/mock")
                .expect("the current model is among the choices");
            let meta = first.meta.as_ref().expect("model card metadata");
            assert_eq!(meta["rs.rhema/context_window"], serde_json::json!(200_000));
            assert_eq!(meta["rs.rhema/input_usd_per_mtok"], serde_json::json!(1.0));
            assert_eq!(meta["rs.rhema/output_usd_per_mtok"], serde_json::json!(3.0));
            assert_eq!(meta.len(), 3);
            let session = session.session_id;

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
            wait_until(
                &collected,
                |updates| state_flips(updates) == vec!["running", "idle"],
                "the first turn's close",
            )
            .await;

            // A second prompt after that close starts its own turn; its
            // echo and chunks append.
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

#[tokio::test(flavor = "multi_thread")]
async fn parallel_tool_calls_keep_their_commands() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let session_dir = dir.path().join("sessions");
    let updates = updates();
    let collected = updates.clone();

    let outcome = with_agent(
        options(
            vec![
                reply_calls(&[("call-1", "echo one"), ("call-2", "echo two")]),
                reply("done"),
            ],
            &session_dir,
        ),
        updates,
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
            PermissionOptionId::new("allow-once"),
        )),
        async move |cx| {
            initialize(&cx).await;
            let session = new_session(&cx, &workspace).await.session_id;
            let _: PromptResponse = cx
                .send_request(prompt_of(&session, "run both"))
                .block_task()
                .await
                .expect("prompt");
            wait_until(
                &collected,
                |updates| {
                    tool_titles(updates).len() == 2
                        && text_chunks(updates) == vec!["done".to_owned()]
                },
                "both tool results and the final answer",
            )
            .await;
            assert_eq!(
                tool_titles(&collected.lock().unwrap()),
                vec![
                    ("call-1".to_owned(), "echo one".to_owned()),
                    ("call-2".to_owned(), "echo two".to_owned()),
                ]
            );
            Ok(())
        },
    )
    .await;
    let _ = outcome;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slash_command_answers_in_a_balanced_turn() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let session_dir = dir.path().join("sessions");
    let updates = updates();
    let collected = updates.clone();

    let outcome = with_agent(
        options(Vec::new(), &session_dir),
        updates,
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
            PermissionOptionId::new("allow-once"),
        )),
        async move |cx| {
            initialize(&cx).await;
            let session = new_session(&cx, &workspace).await.session_id;
            let answer: PromptResponse = cx
                .send_request(prompt_of(&session, "/thinking high"))
                .block_task()
                .await
                .expect("the command answers its prompt request");
            assert!(!answer.message_id.0.is_empty());
            wait_until(
                &collected,
                |updates| {
                    text_chunks(updates).last().map(String::as_str)
                        == Some("reasoning effort set to high")
                        && matches!(
                            updates.last(),
                            Some(SessionUpdate::StateUpdate(
                                agent_client_protocol::v2::schema::StateUpdate::Idle(_)
                            ))
                        )
                },
                "the command confirmation and idle state",
            )
            .await;
            assert!(echoed_user_messages(&collected).is_empty());
            let states = state_flips(&collected.lock().unwrap());
            assert_eq!(states, vec!["running", "idle"]);
            Ok(())
        },
    )
    .await;
    let _ = outcome;
}

/// A command submitted during a model turn parks behind it. Its
/// confirmation cannot append itself to the model answer or close that
/// answer's Running turn early.
#[tokio::test(flavor = "multi_thread")]
async fn a_slash_command_parks_behind_the_foreground_turn() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let session_dir = dir.path().join("sessions");
    let updates = updates();
    let collected = updates.clone();

    let outcome = with_agent(
        options(
            vec![reply_call("call-1", "sleep 1"), reply("first done")],
            &session_dir,
        ),
        updates,
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
            PermissionOptionId::new("allow-once"),
        )),
        async move |cx| {
            initialize(&cx).await;
            let session = new_session(&cx, &workspace).await.session_id;
            let _: PromptResponse = cx
                .send_request(prompt_of(&session, "run the tool"))
                .block_task()
                .await
                .expect("the model prompt is accepted");
            let _: PromptResponse = cx
                .send_request(prompt_of(&session, "/thinking high"))
                .block_task()
                .await
                .expect("the command is accepted behind it");

            wait_until(
                &collected,
                |updates| text_chunks(updates).len() == 2 && state_flips(updates).len() == 4,
                "the model answer followed by the queued command",
            )
            .await;
            let echoes = echoed_user_messages(&collected);
            let collected = collected.lock().unwrap();
            assert_eq!(
                text_chunks(&collected),
                vec![
                    "first done".to_owned(),
                    "reasoning effort set to high".to_owned()
                ]
            );
            assert_eq!(
                state_flips(&collected),
                vec!["running", "idle", "running", "idle"]
            );
            assert_eq!(echoes.len(), 1);
            Ok(())
        },
    )
    .await;
    let _ = outcome;
}

/// Plain text submitted during a turn interrupts the active tool call
/// and runs as the next generation on the same agent. The chain keeps
/// one submission and one Running/Idle bracket, like the TUI.
#[tokio::test(flavor = "multi_thread")]
async fn a_text_prompt_steers_the_running_turn() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let session_dir = dir.path().join("sessions");
    let updates = updates();
    let collected = updates.clone();

    let outcome = with_agent(
        options(
            vec![
                reply_call("call-1", "sleep 2"),
                reply("steered answer"),
                reply("unreachable"),
            ],
            &session_dir,
        ),
        updates,
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
            PermissionOptionId::new("allow-once"),
        )),
        async move |cx| {
            initialize(&cx).await;
            let session = new_session(&cx, &workspace).await.session_id;
            let _: PromptResponse = cx
                .send_request(prompt_of(&session, "run the tool"))
                .block_task()
                .await
                .expect("the first prompt is accepted");
            wait_until(
                &collected,
                |updates| {
                    updates.iter().any(|update| {
                        matches!(
                            update,
                            SessionUpdate::ToolCallUpdate(call)
                                if call.tool_call_id.0.to_string() == "call-1"
                        )
                    })
                },
                "the first tool call",
            )
            .await;

            let _: PromptResponse = cx
                .send_request(prompt_of(&session, "look instead"))
                .block_task()
                .await
                .expect("the steering prompt is accepted");
            wait_until(
                &collected,
                |updates| {
                    text_chunks(updates) == vec!["steered answer".to_owned()]
                        && state_flips(updates) == vec!["running", "running", "idle"]
                },
                "the steered answer and the chain's single close",
            )
            .await;

            let echoes = {
                let collected = collected.lock().unwrap();
                collected
                    .iter()
                    .filter_map(|update| match update {
                        SessionUpdate::UserMessage(message) => Some(message.clone()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            };
            let steering_boundaries = collected
                .lock()
                .unwrap()
                .iter()
                .filter(|update| {
                    matches!(
                        update,
                        SessionUpdate::StateUpdate(StateUpdate::Running(running))
                            if running.meta.as_ref()
                                .and_then(|meta| meta.get("rs.rhema/steering"))
                                .and_then(serde_json::Value::as_bool)
                                == Some(true)
                    )
                })
                .count();
            assert_eq!(steering_boundaries, 1);
            assert_eq!(echoes.len(), 2);
            assert!(echoes[0].meta.value().is_none());
            assert_eq!(
                echoes[1]
                    .meta
                    .value()
                    .and_then(|meta| meta.get("rs.rhema/steering"))
                    .and_then(serde_json::Value::as_bool),
                Some(true)
            );

            let saved = saved_session(&session_dir, &session);
            let user_texts = saved
                .history
                .iter()
                .filter(|message| message.role == Role::User)
                .map(|message| {
                    message
                        .content
                        .iter()
                        .filter_map(|content| match content {
                            Content::Text(text) => Some(text.as_str()),
                            _ => None,
                        })
                        .collect::<String>()
                })
                .collect::<Vec<_>>();
            assert_eq!(user_texts, vec!["run the tool", "look instead"]);
            let ledger = snapshot(&saved).expect("the ledger parses");
            assert_eq!(ledger.len(), 1, "one record for the steered chain");
            assert!(ledger.iter().all(|record| record.status == Status::Done));
            Ok(())
        },
    )
    .await;
    let _ = outcome;
}

/// `session/cancel` wins over a steering prompt that is already
/// accepted. The unanswered generation closes once and no parked work
/// runs afterwards.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_wins_over_a_steering_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let session_dir = dir.path().join("sessions");
    let updates = updates();
    let collected = updates.clone();

    // The bash tool really runs `sleep 2`: the first turn stays
    // running while the steering prompt and cancel arrive.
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

            // The steering prompt also answers on acceptance.
            let second: PromptResponse = cx
                .send_request(prompt_of(&session, "parked"))
                .block_task()
                .await
                .expect("second");

            // Cancel ends the running turn and drops the steered one.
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

#[tokio::test(flavor = "multi_thread")]
async fn resume_replays_an_automatic_card_once_with_repeated_annotations_without_a_user_bubble() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let session_dir = dir.path().join("sessions");
    let store_id = rhema_session_store::SessionId::new("automatic-replay-v2").unwrap();
    let session_id = agent_client_protocol::v2::schema::SessionId::new("automatic-replay-v2");
    let line = "Background job abc has finished (exit 0).";
    let mut automatic = Message::text(Role::User, line);
    automatic.annotate(
        "rhema",
        serde_json::json!({
            "automatic": true,
            "notices": [{"kind": "job", "text": line}]
        }),
    );
    FileStore::new(&session_dir)
        .save(
            &store_id,
            &rhema_core::Session {
                history: vec![
                    Message::text(Role::User, "before"),
                    Message::text(Role::Assistant, "answer"),
                    automatic.clone(),
                    automatic,
                ],
                driver_state: serde_json::json!({
                    "automatic_cards": [{"after": 2, "kind": "job", "text": line}]
                }),
                ..rhema_core::Session::default()
            },
        )
        .unwrap();

    let updates = updates();
    let collected = updates.clone();
    let outcome = with_agent(
        options(Vec::new(), &session_dir),
        updates,
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
            PermissionOptionId::new("allow-once"),
        )),
        async move |cx| {
            initialize(&cx).await;
            cx.send_request(
                agent_client_protocol::v2::schema::ResumeSessionRequest::new(
                    session_id,
                    workspace.to_path_buf(),
                ),
            )
            .block_task()
            .await
            .expect("session/resume");

            let replay: Vec<String> = collected
                .lock()
                .unwrap()
                .iter()
                .filter_map(|update| match update {
                    SessionUpdate::UserMessageChunk(chunk) => match &chunk.content {
                        ContentBlock::Text(text) => Some(format!("user: {}", text.text)),
                        _ => None,
                    },
                    SessionUpdate::AgentMessageChunk(chunk) => match &chunk.content {
                        ContentBlock::Text(text) => Some(format!("agent: {}", text.text)),
                        _ => None,
                    },
                    SessionUpdate::Notice(notice) => Some(format!("notice: {}", notice.title)),
                    _ => None,
                })
                .collect();
            assert_eq!(
                replay,
                vec![
                    "user: before".to_owned(),
                    "agent: answer".to_owned(),
                    format!("notice: {line}"),
                ]
            );
            let collected = collected.lock().unwrap();
            let notices: Vec<_> = collected
                .iter()
                .filter_map(|update| match update {
                    SessionUpdate::Notice(notice) => Some(notice),
                    _ => None,
                })
                .collect();
            assert_eq!(notices.len(), 1);
            let meta = notices[0].meta.as_ref().expect("automatic notice metadata");
            assert_eq!(meta["rs.rhema/automatic"], serde_json::json!(true));
            assert_eq!(meta["rs.rhema/kind"], serde_json::json!("job"));
            assert_eq!(meta.len(), 2);
            Ok(())
        },
    )
    .await;
    let _ = outcome;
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

/// `session/status` stays a read-only residency check and carries the
/// versioned live-work object a desktop can poll without synthetic notices.
#[tokio::test(flavor = "multi_thread")]
async fn session_status_carries_live_work_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let session_dir = dir.path().join("sessions");
    let outcome = with_agent(
        options(vec![], &session_dir),
        updates(),
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
            PermissionOptionId::new("allow-once"),
        )),
        async move |cx| {
            initialize(&cx).await;
            let session = new_session(&cx, &workspace).await.session_id;
            let status: SessionStatusResponse = cx
                .send_request(SessionStatusRequest::new(session.clone()))
                .block_task()
                .await
                .expect("session/status");
            assert_eq!(status.status, SessionStatus::Open);
            let meta = status.meta.clone().expect("live-work metadata");
            let live = &meta["rs.rhema/live_status"];
            assert_eq!(live["version"], 1);
            assert_eq!(live["jobs"], serde_json::json!([]));
            assert_eq!(live["subagents"], serde_json::json!([]));
            let repeated: SessionStatusResponse = cx
                .send_request(SessionStatusRequest::new(session))
                .block_task()
                .await
                .expect("repeated session/status");
            assert_eq!(repeated, status);
            Ok(())
        },
    )
    .await;
    let _ = outcome;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn vendor_mcp_request_round_trips_through_v2() {
    use rhema_acp::serve::mcp::{McpEntryDto, McpRequest};
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let session_dir = dir.path().join("sessions");
    let home = rhema_config::Home::under_home(&dir.path().join("home"));
    let bin = home.home.join(".local/bin");
    std::fs::create_dir_all(&bin).unwrap();
    let mcp = bin.join("mcp");
    std::fs::write(&mcp, "#!/bin/sh\nprintf 'v2 MCP prompt\\n'\n").unwrap();
    let mut permissions = std::fs::metadata(&mcp).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(mcp, permissions).unwrap();
    let mut options = options(Vec::new(), &session_dir);
    options.config = Some(rhema_config::Settings::default());
    options.home = Some(home.clone());

    let outcome = with_agent(
        options,
        updates(),
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
            PermissionOptionId::new("allow-once"),
        )),
        async move |cx| {
            initialize(&cx).await;
            let session = new_session(&cx, &workspace).await.session_id;
            let session_id = session.0.to_string();
            let put = cx
                .send_request(McpRequest::Put {
                    session_id: session_id.clone(),
                    name: "jira".to_owned(),
                    entry: McpEntryDto {
                        description: "Jira issues".to_owned(),
                        command: Some(vec!["fake".to_owned()]),
                        args: Vec::new(),
                        env: Default::default(),
                        url: None,
                        headers: Default::default(),
                    },
                })
                .block_task()
                .await
                .expect("v2 MCP put");
            assert_eq!(put.servers["jira"].description, "Jira issues");
            assert_eq!(put.prompt.as_deref(), Some("v2 MCP prompt"));

            let listed = cx
                .send_request(McpRequest::List { session_id })
                .block_task()
                .await
                .expect("v2 MCP list");
            assert_eq!(listed.servers, put.servers);
            Ok(())
        },
    )
    .await;
    let _ = outcome;
}

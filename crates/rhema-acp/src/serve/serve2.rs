//! The protocol v2 serve path, selected by default by `rhema acp`.
//!
//! v2 changes the prompt contract from v1: `session/prompt` answers as
//! soon as the message is accepted, carrying a `message_id`, and the
//! turn's output streams entirely through `session/update`
//! notifications: the `UserMessage` echo, message chunks, tool calls,
//! usage, and the running/idle `StateUpdate` pair that brackets the
//! turn. Queuing falls out of that shape: a prompt parked behind a
//! running turn holds no responder, it was answered on acceptance.
//! `session/cancel` still interrupts the running turn; the prompts
//! parked behind it are dropped, their acceptance already reported.
//!
//! Everything else rides the same [`App`] the v1 path drives: the
//! session slots, the catalog, the stores, the config selects (built
//! once, converted at the wire edge), the approval memory.

use std::sync::{Arc, Mutex};

use agent_client_protocol::Stdio;
use agent_client_protocol::schema::MaybeUndefined;
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v2::schema::{
    AbsolutePath, AgentAuthCapabilities, AgentCapabilities, AuthState, AuthStatusCapabilities,
    AuthStatusRequest, AuthStatusResponse, AvailableCommand, AvailableCommandInput,
    CancelSessionNotification, Command, ContentBlock, ContentChunk, DeleteSessionRequest,
    DeleteSessionResponse, EmbeddedResourceResource, ErrorStopReason, ImageContent, Implementation,
    InitializeRequest, InitializeResponse, ListSessionsRequest, ListSessionsResponse, MessageId,
    NewSessionRequest, NewSessionResponse, Notice, NoticeSeverity, PromptCapabilities,
    PromptEmbeddedContextCapabilities, PromptImageCapabilities, PromptRequest, PromptResponse,
    ResumeSessionRequest, SessionCapabilities, SessionDeleteCapabilities, SessionId, SessionInfo,
    SessionListCursor, SessionStatus, SessionStatusCapabilities, SessionStatusRequest,
    SessionStatusResponse, SessionUpdate, SetSessionConfigOptionRequest,
    SetSessionConfigOptionResponse, StateUpdate, StopReason, TextCommandInput, TextContent,
    UpdateSessionNotification, UserMessage,
};
use agent_client_protocol::v2::{ConnectionTo, Responder};
use agent_client_protocol::{Agent, Client, Error, on_receive_notification, on_receive_request};
use anyhow::Context;
use rhema_core::{Content, Role, Session};
use rhema_session_store::SessionId as StoreSessionId;
use tokio::sync::watch;

use super::approval2::AcpApproval2;
use super::selects_v2::selects_to_v2;
use super::sink2::AcpSink2;
use super::{App, Route, SessionSlot, SlotRestore, cancelled_turn, failure_outcome, settle_turn};
use crate::approval::AlwaysMemory;
use crate::backend;
use crate::serve::HostAgent;

/// Serves protocol v2 over stdin/stdout until the client hangs up:
/// [`crate::serve::serve`] with the v2 prompt contract. Blocks the
/// calling thread.
pub fn serve_v2(options: crate::serve::AcpOptions) -> anyhow::Result<()> {
    std::thread::Builder::new()
        .name("rhema-acp-v2".to_owned())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .context("cannot start the ACP runtime")?;
            runtime.block_on(serve_v2_over(Stdio::new(), options))
        })
        .context("cannot spawn the ACP thread")?
        .join()
        .map_err(|_| anyhow::anyhow!("the ACP thread panicked"))?
}

/// The v2 twin of [`crate::serve::serve_over`]: same transport shape,
/// protocol v2 semantics.
pub async fn serve_v2_over(
    transport: impl agent_client_protocol::ConnectTo<Agent>,
    options: crate::serve::AcpOptions,
) -> anyhow::Result<()> {
    let app = Arc::new(
        tokio::task::spawn_blocking(move || App::new(options))
            .await
            .context("the ACP app failed to start")?,
    );
    let init_app = app.clone();
    let result = Agent
        .v2()
        .name("rhema")
        .on_receive_request(
            async move |request: InitializeRequest, responder, _cx| {
                init_app.set_notices(true);
                let air = super::wire::is_air_client(request.capabilities.meta.as_ref());
                init_app.set_air_client(air);
                // V2 has no standard `subagents` field in ClientCapabilities;
                // the SDK always allows `subagent_update`. Detect support via
                // `_meta` declaration, same pattern as AIR detection.
                let subagents = request
                    .capabilities
                    .meta
                    .as_ref()
                    .and_then(|m| m.get("subagents"))
                    .is_some();
                init_app.set_subagents(subagents);
                let meta = if air {
                    super::wire::air_initialize_meta(true)
                } else {
                    super::wire::initialize_meta(true)
                };
                responder.respond(
                    InitializeResponse::new(
                        ProtocolVersion::V2,
                        Implementation::new("rhema", env!("CARGO_PKG_VERSION")),
                    )
                    .capabilities(
                        AgentCapabilities::new()
                            .auth(
                                AgentAuthCapabilities::new().status(AuthStatusCapabilities::new()),
                            )
                            .session(
                                SessionCapabilities::new()
                                    .prompt(
                                        PromptCapabilities::new()
                                            .image(PromptImageCapabilities::new())
                                            .embedded_context(
                                                PromptEmbeddedContextCapabilities::new(),
                                            ),
                                    )
                                    .delete(SessionDeleteCapabilities::new())
                                    .status(SessionStatusCapabilities::new()),
                            ),
                    )
                    .meta(meta),
                )
            },
            on_receive_request!(),
        )
        .on_receive_request(
            {
                let app = app.clone();
                async move |_request: AuthStatusRequest, responder, _cx| {
                    match app.backend() {
                        // rhema handles auth itself from stored config;
                        // the call doubles as a credential check.
                        Some(_) => {
                            responder.respond(AuthStatusResponse::new(AuthState::Authenticated))
                        }
                        None => Err(Error::internal_error().data(
                            "no rhema credentials resolved: set RHEMA_PROVIDER \
                             and an API key (e.g. GEMINI_API_KEY), or log in \
                             once with the rhema TUI",
                        )),
                    }
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            {
                let app = app.clone();
                async move |request: super::mcp::McpRequest, responder, _cx| {
                    let response = super::mcp::handle_mcp(app.clone(), request).await?;
                    responder.respond(response)
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            {
                let app = app.clone();
                async move |request: super::catalog::CatalogRequest, responder, _cx| {
                    let response = super::catalog::refresh_catalog(app.clone(), request).await?;
                    responder.respond(response)
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            {
                let app = app.clone();
                async move |request: NewSessionRequest, responder, cx| {
                    let response = new_session(&app, request, &cx).await?;
                    let _ = responder.respond(response);
                    Ok(())
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            {
                let app = app.clone();
                async move |request: ResumeSessionRequest, responder, cx| {
                    let response = resume_session(&app, request, &cx).await?;
                    let _ = responder.respond(response);
                    Ok(())
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            {
                let app = app.clone();
                async move |request: ListSessionsRequest, responder, cx| {
                    let response = list_sessions(&app, request, &cx).await?;
                    let _ = responder.respond(response);
                    Ok(())
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            {
                let app = app.clone();
                async move |request: DeleteSessionRequest, responder, cx| {
                    let response = delete_session(&app, request, &cx).await?;
                    let _ = responder.respond(response);
                    Ok(())
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            {
                let app = app.clone();
                async move |request: SessionStatusRequest, responder, cx| {
                    let response = session_status(&app, request, &cx).await?;
                    let _ = responder.respond(response);
                    Ok(())
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            {
                let app = app.clone();
                async move |request: SetSessionConfigOptionRequest, responder, cx| {
                    let response = set_config_option(&app, request, &cx).await?;
                    let _ = responder.respond(response);
                    Ok(())
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            {
                let app = app.clone();
                async move |request: PromptRequest, responder, cx| {
                    prompt(app.clone(), request, responder, cx).await
                }
            },
            on_receive_request!(),
        )
        .on_receive_notification(
            {
                let app = app.clone();
                async move |notification: CancelSessionNotification, _cx| {
                    app.cancel(&notification.session_id.0);
                    Ok(())
                }
            },
            on_receive_notification!(),
        )
        .connect_to(transport)
        .await;
    result.map_err(|err| anyhow::anyhow!("ACP connection failed: {err}"))
}

/// The session's commands in the v2 response shape: the same specs the
/// v1 notification carries.
fn commands_v2() -> Vec<AvailableCommand> {
    App::command_specs()
        .into_iter()
        .map(|spec| {
            AvailableCommand::Command(Command::new(spec.name, spec.description).input(
                AvailableCommandInput::Text(TextCommandInput::new(spec.hint)),
            ))
        })
        .collect()
}

/// Replays a restored history as v2 session updates, live order,
/// before the `session/resume` response: user and assistant text as
/// message chunks, calls with their results as completed or failed
/// tool calls. The v2 start of a call is a pending upsert.
fn replay_v2(cx: &ConnectionTo<Client>, session_id: &SessionId, session: &Session) {
    use agent_client_protocol::v2::schema::{
        ContentChunk, ToolCallContent, ToolCallId, ToolCallStatus, ToolCallUpdate,
    };
    let automatic = super::wire::ReplayAutomatic::new(session);
    let send_notice = |notice: rhema_runtime_kit::monitor::AutomaticNotice| {
        send(
            cx,
            session_id,
            SessionUpdate::Notice(
                Notice::new(NoticeSeverity::Info, notice.text.clone())
                    .meta(super::wire::automatic_meta(&notice)),
            ),
        );
    };
    for index in 0..=session.history.len() {
        for notice in automatic.cards_at(index) {
            send_notice(notice);
        }
        let Some(message) = session.history.get(index) else {
            break;
        };
        if message.role == Role::User
            && let Some(prompt) = rhema_runtime_kit::monitor::automatic_prompt(message)
        {
            for notice in automatic.notices_from_annotation(prompt) {
                send_notice(notice);
            }
            continue;
        }
        let message_id = MessageId::new(format!("replay-{index}"));
        for content in &message.content {
            let update = match (message.role, content) {
                (Role::User, Content::Text(text)) => {
                    Some(SessionUpdate::UserMessageChunk(ContentChunk::new(
                        ContentBlock::Text(TextContent::new(text.clone())),
                        message_id.clone(),
                    )))
                }
                (Role::Assistant, Content::Text(text)) => {
                    Some(SessionUpdate::AgentMessageChunk(ContentChunk::new(
                        ContentBlock::Text(TextContent::new(text.clone())),
                        message_id.clone(),
                    )))
                }
                (Role::User, Content::Image(image)) => image.inline_data().map(|data| {
                    SessionUpdate::UserMessageChunk(ContentChunk::new(
                        ContentBlock::Image(ImageContent::new(data, image.media_type.as_str())),
                        message_id.clone(),
                    ))
                }),
                (Role::Assistant, Content::Image(image)) => image.inline_data().map(|data| {
                    SessionUpdate::AgentMessageChunk(ContentChunk::new(
                        ContentBlock::Image(ImageContent::new(data, image.media_type.as_str())),
                        message_id.clone(),
                    ))
                }),
                (Role::Assistant, Content::ToolCall(call)) => {
                    let title = call
                        .args
                        .get("command")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                        .unwrap_or_else(|| call.name.clone());
                    Some(SessionUpdate::ToolCallUpdate(
                        ToolCallUpdate::new(ToolCallId::new(call.id.clone()))
                            .title(title)
                            .name(call.name.clone())
                            .kind(super::sink2::tool_kind(&call.name))
                            .status(ToolCallStatus::Completed)
                            .raw_input(call.args.clone()),
                    ))
                }
                (Role::Tool, Content::ToolResult(result)) => Some(SessionUpdate::ToolCallUpdate(
                    ToolCallUpdate::new(ToolCallId::new(result.id.clone()))
                        .status(if result.is_error {
                            ToolCallStatus::Failed
                        } else {
                            ToolCallStatus::Completed
                        })
                        .content(vec![ToolCallContent::from(ContentBlock::Text(
                            TextContent::new(result.content.clone()),
                        ))]),
                )),
                _ => None,
            };
            if let Some(update) = update {
                let _ = cx
                    .send_notification(UpdateSessionNotification::new(session_id.clone(), update));
            }
        }
    }
    let _ = cx.send_notification(UpdateSessionNotification::new(
        session_id.clone(),
        SessionUpdate::ReplayComplete(agent_client_protocol::v2::schema::ReplayComplete::new()),
    ));
}

/// The slot a v2 session starts from: the same fields the v1 path
/// fills, over the resolved backend.
async fn make_slot(
    app: &Arc<App>,
    id: &str,
    workspace: std::path::PathBuf,
) -> Result<(SessionSlot, backend::Resolved), Error> {
    let Some(backend) = app.backend() else {
        // The code editors check to offer their login flow before
        // retrying.
        return Err(Error::auth_required().data(
            "no rhema credentials resolved: set RHEMA_PROVIDER, \
             authenticate, or store an API key (e.g. GEMINI_API_KEY) \
             in the rhema config",
        ));
    };
    let kind = backend.kind;
    let namespace = backend.namespace.clone();
    let model = backend.model.clone();
    let provider = backend.provider.clone();
    // The catalog lands before the agent builds: its card for the
    // running model is what clamps the effort onto the levels the
    // model advertises.
    let catalog = app.catalog().await;
    let agent = HostAgent::new(app.agent_config(
        backend.provider.clone(),
        app.thinking(),
        App::reasoning_levels(&catalog, &namespace, &model),
        &model,
        &workspace,
        id,
    ))
    .map_err(|err| Error::internal_error().data(err.to_string()))?;
    let (context_size, pricing) = App::card_facts(&catalog, &namespace, &model);
    let slot = SessionSlot {
        transcript: agent.transcript_mirror(),
        meter: Arc::new(Mutex::new(crate::sink::SessionMeter::from_session(
            agent.session(),
        ))),
        chain_active: false,
        kind,
        namespace,
        provider,
        agent: Some(agent),
        model,
        workspace,
        catalog_rows: catalog,
        thinking: app.thinking(),
        context_size,
        pricing,
        title: None,
        titled: false,
        cancel: None,
        steer: None,
        steerable: false,
        dispatch: Arc::new(Mutex::new(())),
        inflight_save: None,
        queued: std::collections::VecDeque::new(),
        last_used: std::time::Instant::now(),
        memory: Arc::new(Mutex::new(AlwaysMemory::default())),
    };
    Ok((slot, backend))
}

/// One session update, with the failures a closed connection produces
/// dropped: the turn keeps running, the client just stopped listening.
fn running_state(automatic: bool) -> SessionUpdate {
    let state = agent_client_protocol::v2::schema::RunningStateUpdate::new();
    let state = if automatic {
        state.meta(serde_json::Map::from_iter([(
            "rs.rhema/automatic".to_owned(),
            serde_json::json!(true),
        )]))
    } else {
        state
    };
    SessionUpdate::StateUpdate(StateUpdate::Running(state))
}

/// A repeated Running marks the exact generation boundary. Acceptance
/// can arrive earlier, while the previous answer is still streaming;
/// clients fold that answer here, after its future stops being polled.
fn steering_state() -> SessionUpdate {
    let state = agent_client_protocol::v2::schema::RunningStateUpdate::new().meta(
        serde_json::Map::from_iter([("rs.rhema/steering".to_owned(), serde_json::json!(true))]),
    );
    SessionUpdate::StateUpdate(StateUpdate::Running(state))
}

fn send(cx: &ConnectionTo<Client>, session_id: &SessionId, update: SessionUpdate) {
    // A send fails only when the connection is gone; the turn keeps
    // running, the client just stopped listening.
    let _ = cx.send_notification(UpdateSessionNotification::new(session_id.clone(), update));
}

/// The `AgentBuilder` wiring, split out of [`serve_over_v2`] so the
/// handler bodies stay readable: session/new.
async fn new_session(
    app: &Arc<App>,
    request: NewSessionRequest,
    cx: &ConnectionTo<Client>,
) -> Result<NewSessionResponse, Error> {
    let workspace = request.cwd.0.clone();
    let id = app.allocate_session_id(&workspace);
    let (slot, backend) = make_slot(app, &id, workspace).await?;
    let selects = app.config_selects(
        &backend.namespace,
        &backend.model,
        app.thinking(),
        &slot.catalog_rows,
    );
    app.lock().insert(id.clone(), slot);
    app.evict_idle();
    spawn_monitor(app.clone(), cx.clone(), id.clone());
    Ok(NewSessionResponse::new(SessionId::new(id))
        .config_options(selects_to_v2(selects))
        .available_commands(commands_v2()))
}

/// The handler wiring, session/resume: the v2 load. Restores the
/// saved record, replays its history as updates, and answers with the
/// selects and commands, like v1's `session/load`.
#[allow(clippy::too_many_lines)]
async fn resume_session(
    app: &Arc<App>,
    request: agent_client_protocol::v2::schema::ResumeSessionRequest,
    cx: &ConnectionTo<Client>,
) -> Result<agent_client_protocol::v2::schema::ResumeSessionResponse, Error> {
    use agent_client_protocol::v2::schema::ResumeSessionResponse;
    let Some(backend) = app.backend() else {
        return Err(Error::internal_error().data(
            "no rhema credentials resolved: run authenticate first \
             or store an API key",
        ));
    };
    let id = StoreSessionId::new(&*request.session_id.0).map_err(|err| {
        Error::invalid_params().data(format!("session {}: {err}", request.session_id.0))
    })?;
    let mut session = app
        .load_stored(&id, Some(&request.cwd.0))
        .map_err(|err| {
            Error::invalid_params().data(format!("session {}: {err}", request.session_id.0))
        })?
        .ok_or_else(|| {
            Error::invalid_params().data(format!(
                "session {}: no saved session",
                request.session_id.0
            ))
        })?;
    // A record left `Running` by a dead process is not running here:
    // ask its kind what the session says, and write only when
    // something changed, so a plain reconnect does not rewrite the
    // file.
    let changes = rhema_submissions::reconcile(
        &mut session,
        &app.kinds_for(&request.session_id.0, &request.cwd.0),
        rhema_submissions::now(),
    )
    .map_err(|err| {
        Error::internal_error().data(format!("session {}: {err}", request.session_id.0))
    })?;
    if !changes.is_empty() {
        app.save_stored_keeping_mtime(&id, &request.cwd.0, &session)
            .map_err(|err| {
                Error::internal_error().data(format!("session {}: {err}", request.session_id.0))
            })?;
    }
    for change in &changes {
        if let rhema_submissions::Change::Unclaimed { id, kind } = change {
            eprintln!(
                "rhema-acp: session {}: submission {id} belongs to \
                 the unregistered kind {kind}",
                request.session_id.0
            );
        }
    }
    // The listing facts the record carries come back with it: the
    // title the session earned under the last connection lists under
    // this one too, and `titled` starts true so the update never
    // re-opens the question.
    let restored_title = rhema_session_store::driver_facts(&session).1;
    let catalog = app.catalog().await;
    let mut agent = HostAgent::from_session(
        app.agent_config(
            backend.provider.clone(),
            app.thinking(),
            App::reasoning_levels(&catalog, &backend.namespace, &backend.model),
            &backend.model,
            &request.cwd.0,
            &request.session_id.0,
        ),
        session,
    )
    .map_err(|err| Error::internal_error().data(err.to_string()))?;
    let saved_accounting = rhema_runtime_kit::accounting::from_session(agent.session());
    rhema_runtime_kit::accounting::restore(&mut agent, saved_accounting.as_ref());
    app.announce_changes(
        &request.session_id.0,
        &request.cwd.0,
        agent.session(),
        &changes,
    );
    replay_v2(cx, &request.session_id, agent.session());
    if app.air_client() {
        send(
            cx,
            &request.session_id,
            SessionUpdate::SessionInfoUpdate(
                agent_client_protocol::v2::schema::SessionInfoUpdate::new()
                    .meta(super::wire::air_load_replay_end_meta()),
            ),
        );
    }
    let selects = app.config_selects(&backend.namespace, &backend.model, app.thinking(), &catalog);
    let (context_size, pricing) = App::card_facts(&catalog, &backend.namespace, &backend.model);
    let slot = SessionSlot {
        transcript: agent.transcript_mirror(),
        meter: Arc::new(Mutex::new(crate::sink::SessionMeter::from_session(
            agent.session(),
        ))),
        chain_active: false,
        kind: backend.kind,
        namespace: backend.namespace.clone(),
        provider: backend.provider.clone(),
        agent: Some(agent),
        model: backend.model.clone(),
        workspace: request.cwd.0.clone(),
        catalog_rows: catalog,
        thinking: app.thinking(),
        context_size,
        pricing,
        title: restored_title.clone(),
        titled: restored_title.is_some(),
        cancel: None,
        steer: None,
        steerable: false,
        dispatch: Arc::new(Mutex::new(())),
        inflight_save: None,
        queued: std::collections::VecDeque::new(),
        last_used: std::time::Instant::now(),
        memory: Arc::new(Mutex::new(AlwaysMemory::default())),
    };
    app.lock().insert(request.session_id.0.to_string(), slot);
    app.evict_idle();
    spawn_monitor(app.clone(), cx.clone(), request.session_id.0.to_string());
    Ok(ResumeSessionResponse::new()
        .config_options(selects_to_v2(selects))
        .available_commands(commands_v2()))
}

/// The handler wiring, session/list: the saved sessions, paged, as v2
/// `SessionInfo` rows.
async fn list_sessions(
    app: &Arc<App>,
    request: ListSessionsRequest,
    _cx: &ConnectionTo<Client>,
) -> Result<ListSessionsResponse, Error> {
    let cwd = request.cwd.as_ref().map(|cwd| cwd.0.as_path());
    let cursor = request.cursor.as_ref().map(|c| c.0.as_ref());
    let (rows, next_cursor) = app.list_rows(cwd, cursor)?;
    let sessions = rows
        .into_iter()
        .map(|row| {
            SessionInfo::new(
                SessionId::new(row.id.as_str()),
                AbsolutePath::new(row.cwd.unwrap_or_default()),
            )
            .title(row.title)
            .updated_at(super::rfc3339_millis(row.saved_at))
        })
        .collect();
    let mut response = ListSessionsResponse::new(sessions);
    if let Some(cursor) = next_cursor {
        response = response.next_cursor(SessionListCursor::new(cursor));
    }
    Ok(response)
}

/// The handler wiring, session/delete.
async fn delete_session(
    app: &Arc<App>,
    request: DeleteSessionRequest,
    _cx: &ConnectionTo<Client>,
) -> Result<DeleteSessionResponse, Error> {
    let _deleted = app.delete_session(&request.session_id.0)?;
    Ok(DeleteSessionResponse::new())
}

/// The handler wiring, session/status: open when the slot holds the
/// session in memory, saved when only the store has it.
async fn session_status(
    app: &Arc<App>,
    request: SessionStatusRequest,
    _cx: &ConnectionTo<Client>,
) -> Result<SessionStatusResponse, Error> {
    let in_memory = app.lock().contains_key(request.session_id.0.as_ref());
    let status = if in_memory {
        SessionStatus::Open
    } else {
        let Ok(id) = rhema_session_store::SessionId::new(&*request.session_id.0) else {
            return Err(
                Error::invalid_params().data(format!("session {}: bad id", request.session_id.0))
            );
        };
        app.load_stored(&id, None)
            .map_err(|err| {
                Error::internal_error().data(format!("session {}: {err}", request.session_id.0))
            })?
            .map(|_| SessionStatus::Saved)
            .ok_or_else(|| {
                Error::invalid_params().data(format!(
                    "session {}: no saved session",
                    request.session_id.0
                ))
            })?
    };
    Ok(SessionStatusResponse::new(status).meta(app.live_status_meta(&request.session_id.0)))
}

/// The handler wiring, session/set_config_option: the same switch
/// logic as v1, the selects converted at the wire edge.
async fn set_config_option(
    app: &Arc<App>,
    request: SetSessionConfigOptionRequest,
    _cx: &ConnectionTo<Client>,
) -> Result<SetSessionConfigOptionResponse, Error> {
    let id = &request.session_id.0;
    let agent_client_protocol::v2::schema::SessionConfigOptionValue::Id { value } = request.value
    else {
        return Err(Error::invalid_params().data("config options expect a string value"));
    };
    let switched = match request.config_id.0.as_ref() {
        "model" => app.switch_model(id, &value.0),
        "thinking" => app
            .switch_thinking(id, &value.0)
            .map(|(_, selects)| selects),
        other => {
            return Err(Error::invalid_params().data(format!("unknown config option: {other:?}")));
        }
    };
    match switched {
        Ok(config_options) => Ok(SetSessionConfigOptionResponse::new(selects_to_v2(
            config_options,
        ))),
        Err(err) => Err(err),
    }
}

/// The handler wiring, session/prompt: v2's contract. The message is
/// accepted (or refused) and the response carries its id; the turn, if
/// one runs, streams as updates. A prompt behind a running turn is
/// accepted immediately, then parks in the slot's queue.
#[allow(clippy::too_many_lines)]
async fn prompt(
    app: Arc<App>,
    request: PromptRequest,
    responder: Responder<PromptResponse>,
    cx: ConnectionTo<Client>,
) -> Result<(), Error> {
    let session_id = request.session_id.clone();
    let mut input = super::files::PromptInput::new();
    for block in &request.prompt {
        match block {
            ContentBlock::Text(text) => {
                if !input.text.is_empty() {
                    input.text.push('\n');
                }
                input.text.push_str(&text.text);
            }
            ContentBlock::Image(image) => {
                let media_type = image.mime_type.0.as_ref();
                let parsed = rhema_core::ImageMediaType::parse(media_type).ok_or_else(|| {
                    Error::invalid_request().data(format!(
                        "unsupported image type {media_type}; the prompt \
                         capabilities advertise image/png, image/jpeg, \
                         image/gif and image/webp",
                    ))
                })?;
                input
                    .images
                    .push(rhema_core::Image::new(parsed, image.data.as_str()));
            }
            ContentBlock::ResourceLink(link) => super::files::push_file(
                &mut input,
                &session_id.0,
                super::files::FileBlock::Link {
                    name: link.name.clone(),
                    uri: link.uri.clone(),
                },
            )?,
            ContentBlock::Resource(resource) => super::files::push_file(
                &mut input,
                &session_id.0,
                match &resource.resource {
                    EmbeddedResourceResource::TextResourceContents(text) => {
                        super::files::FileBlock::Text {
                            uri: text.uri.clone(),
                            mime: text.mime_type.as_ref().map(|mime| mime.0.to_string()),
                            text: text.text.clone(),
                        }
                    }
                    EmbeddedResourceResource::BlobResourceContents(blob) => {
                        super::files::FileBlock::Blob {
                            uri: blob.uri.clone(),
                            mime: blob.mime_type.as_ref().map(|mime| mime.0.to_string()),
                            b64: blob.blob.clone(),
                        }
                    }
                    // The enum is non_exhaustive; the SDK may add a
                    // kind before this crate updates.
                    _ => {
                        return Err(Error::invalid_request().data("unsupported resource payload"));
                    }
                },
            )?,
            // Nothing beyond text, images, and the file blocks is
            // advertised, so another block is a client bug worth
            // naming.
            _ => {
                return Err(Error::invalid_request().data(
                    "only text, image, resource and resource_link prompt blocks are supported",
                ));
            }
        }
    }
    let (prompt, images) = (input.text, input.images);
    // A fresh handle per call: the spawned turn task needs its own
    // Arc, and an AsyncFnMut closure may not give up what it captured.
    let message_id = MessageId::new(app.fresh_id());
    // Commands use the same queue as model prompts. Running one in
    // place would let its answer and Idle update interleave with the
    // foreground turn and look like that turn's own output. Plain text
    // without images steers instead, matching the TUI's live composer.
    let command = known_command(&prompt);
    if !command {
        app.remember_title(&session_id.0, &prompt);
    }
    let route = app.route_prompt_v2(&session_id.0, prompt, images, command);
    let steering = matches!(&route, Ok(Route::Steered));
    if !command && route.is_ok() {
        // The echo lands before the acceptance: the client applies its
        // own message to the history it renders, in agent order. The
        // namespaced marker records the steering route. A repeated
        // Running with the same marker later tells clients the exact
        // generation boundary where the old answer stops; older clients
        // can ignore both markers.
        let echo = UserMessage::new(message_id.clone())
            .content(MaybeUndefined::Value(request.prompt.clone()));
        let echo = if steering {
            echo.meta(serde_json::Map::from_iter([(
                "rs.rhema/steering".to_owned(),
                serde_json::json!(true),
            )]))
        } else {
            echo
        };
        send(&cx, &session_id, SessionUpdate::UserMessage(echo));
    }
    match route {
        // Parked prompts get their own Running/Idle pair later. A
        // steered prompt joins the active pair; if the old generation
        // already finished, the finish drain gives it the next pair.
        Ok(Route::Parked) | Ok(Route::Steered) => {
            let _ = responder.respond(PromptResponse::new(message_id));
        }
        Ok(Route::Run(run)) => {
            let crate::serve::app::RunRoute {
                agent,
                automatic,
                memory,
                prompt,
                images,
                responder: _,
                cancelled,
                steered,
            } = *run;
            // Routing installed the cancel watcher before acceptance:
            // a client may cancel as soon as it sees the message id.
            let _ = responder.respond(PromptResponse::new(message_id));
            // An independent tokio task, not `cx.spawn`: the SDK polls
            // its spawned tasks inside the connection future, where a
            // turn parked on a permission answer would hold the very
            // dispatch loop that must route that answer. Off the
            // connection future, the park is a plain runtime await and
            // traffic keeps flowing. The connection survives the
            // chain's end: every send below fails harmlessly once it
            // closes.
            tokio::spawn(prompt_chain(
                app.clone(),
                cx,
                session_id,
                prompt,
                images,
                automatic,
                Some((agent, memory)),
                cancelled,
                steered,
            ));
        }
        Err(err) => return Err(err),
    }
    Ok(())
}

/// Whether the first line names a real session command. Unknown slash
/// spellings remain model input and keep their user-message echo.
fn known_command(prompt: &str) -> bool {
    let Some((name, _)) = crate::serve::slash_command(prompt) else {
        return false;
    };
    App::command_specs().iter().any(|spec| spec.name == name)
}

/// Serves one prompt that names a session command, the v2 way: no
/// model call or history entry, a balanced Running/Idle turn around the
/// answer, and selects that refresh the pickers. `true` for our command.
fn split_command_v2(
    app: &Arc<App>,
    cx: &ConnectionTo<Client>,
    session_id: &SessionId,
    prompt: &str,
) -> Result<bool, Error> {
    let Some((name, args)) = crate::serve::slash_command(prompt) else {
        return Ok(false);
    };
    let answer = match app.command(&session_id.0, &name, &args) {
        // Not one of ours: model input like any other text.
        Ok(None) => return Ok(false),
        Ok(Some(answer)) => answer,
        Err(err) => return Err(err),
    };
    send(cx, session_id, running_state(false));
    send(
        cx,
        session_id,
        SessionUpdate::AgentMessageChunk(ContentChunk::new(
            ContentBlock::Text(TextContent::new(answer.message)),
            MessageId::new(app.fresh_id()),
        )),
    );
    if !answer.selects.is_empty() {
        send(
            cx,
            session_id,
            SessionUpdate::ConfigOptionUpdate(
                agent_client_protocol::v2::schema::ConfigOptionUpdate::new(selects_to_v2(
                    answer.selects,
                )),
            ),
        );
    }
    app.remember_title(&session_id.0, prompt);
    note_activity_v2(app, &session_id.0, cx);
    send(
        cx,
        session_id,
        SessionUpdate::StateUpdate(StateUpdate::Idle(
            agent_client_protocol::v2::schema::IdleStateUpdate::new(),
        )),
    );
    Ok(true)
}

/// The v2 twin of the slot's activity notice: the title (first
/// activity only) and the last-activity timestamp.
fn note_activity_v2(app: &Arc<App>, id: &str, cx: &ConnectionTo<Client>) {
    let update = {
        let mut sessions = app.lock();
        let Some(slot) = sessions.get_mut(id) else {
            return;
        };
        let mut info = agent_client_protocol::v2::schema::SessionInfoUpdate::new()
            .updated_at(super::wire::rfc3339_now());
        if let Some(title) = slot.title.clone()
            && !slot.titled
        {
            info = info.title(title);
            slot.titled = true;
        }
        SessionUpdate::SessionInfoUpdate(info)
    };
    let _ = cx.send_notification(UpdateSessionNotification::new(SessionId::new(id), update));
}

/// The idle-with-error close: the state rides an error stop reason,
/// and a notice carries the human text.
fn stop_with_error(cx: &ConnectionTo<Client>, session_id: &SessionId, message: String) {
    send(
        cx,
        session_id,
        SessionUpdate::Notice(agent_client_protocol::v2::schema::Notice::new(
            agent_client_protocol::v2::schema::NoticeSeverity::Error,
            message,
        )),
    );
    send(
        cx,
        session_id,
        SessionUpdate::StateUpdate(StateUpdate::Idle(
            agent_client_protocol::v2::schema::IdleStateUpdate::new()
                .stop_reason(StopReason::Error(ErrorStopReason::new())),
        )),
    );
}

/// Watches one session's feeds and maps finish cards to marked v2
/// notices. Idle notification lines enter the same prompt queue as the
/// client's own messages.
fn spawn_monitor(app: Arc<App>, cx: ConnectionTo<Client>, id: String) {
    if !app.claim_monitor(&id) {
        return;
    }
    tokio::spawn(async move {
        let weak = Arc::downgrade(&app);
        let session_id = SessionId::new(id.as_str());
        let mut interval = tokio::time::interval(std::time::Duration::from_millis(200));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            if cx.termination().is_some() {
                break;
            }
            let Some(app) = weak.upgrade() else {
                break;
            };
            let Some(poll) = app.poll_automatic(&id) else {
                if app.has_runtime(&id) {
                    continue;
                }
                break;
            };
            let crate::serve::app::AutomaticPoll {
                cards,
                route,
                subagent_events,
            } = poll;
            for card in cards {
                send(
                    &cx,
                    &session_id,
                    SessionUpdate::Notice(
                        Notice::new(NoticeSeverity::Info, card.text.clone())
                            .meta(super::wire::automatic_meta(&card)),
                    ),
                );
            }
            if app.subagents() {
                for event in subagent_events {
                    match event {
                        crate::serve::app::SubagentLifecycleEvent::Started {
                            child,
                            def,
                            prompt,
                        } => {
                            send(
                                &cx,
                                &session_id,
                                SessionUpdate::SubagentUpdate(
                                    super::wire::subagent_started_update_v2(&child, &def),
                                ),
                            );
                            send(
                                &cx,
                                &session_id,
                                SessionUpdate::SessionMessage(
                                    super::wire::subagent_launch_message_v2(
                                        &session_id,
                                        &child,
                                        &prompt,
                                    ),
                                ),
                            );
                        }
                        crate::serve::app::SubagentLifecycleEvent::Settled {
                            child,
                            outcome,
                        } => {
                            send(
                                &cx,
                                &session_id,
                                SessionUpdate::SubagentUpdate(
                                    super::wire::subagent_settled_update_v2(&child, &outcome),
                                ),
                            );
                        }
                    }
                }
            }
            let Some(route) = route else {
                app.flush_automatic(&id);
                continue;
            };
            // The marked notice above is the display row. An automatic
            // prompt is model input, not a user message echo.
            match route {
                Route::Parked => {}
                Route::Steered => unreachable!("automatic routes do not steer"),
                Route::Run(run) => {
                    let crate::serve::app::RunRoute {
                        agent,
                        automatic,
                        memory,
                        prompt,
                        images,
                        responder: _,
                        cancelled,
                        steered,
                    } = *run;
                    tokio::spawn(prompt_chain(
                        app.clone(),
                        cx.clone(),
                        session_id.clone(),
                        prompt,
                        images,
                        automatic,
                        Some((agent, memory)),
                        cancelled,
                        steered,
                    ));
                }
            }
            app.flush_automatic(&id);
        }
    });
}

/// One session's prompt chain, the v2 twin of the v1 chain: the
/// prompt in hand runs, then every prompt parked behind it, in
/// arrival order. Nothing is settled per turn; the idle state after
/// each turn is the client's "turn over" marker.
#[allow(clippy::too_many_arguments)]
async fn prompt_chain(
    app: Arc<App>,
    cx: ConnectionTo<Client>,
    session_id: SessionId,
    prompt: String,
    images: Vec<rhema_core::Image>,
    mut automatic: Option<rhema_runtime_kit::monitor::AutomaticPrompt>,
    taken: Option<(HostAgent, Arc<Mutex<AlwaysMemory>>)>,
    cancelled: watch::Receiver<bool>,
    mut steered: crate::serve::app::SteerReceiver,
) {
    let mut _chain = crate::serve::app::ChainRestore {
        app: app.clone(),
        id: Arc::clone(&session_id.0),
        armed: true,
    };
    let mut taken = taken;
    let mut cancelled = Some(cancelled);
    let mut prompt = prompt;
    let mut images = images;
    let mut first = true;
    loop {
        // Routing lends the chain the slot's agent. Commands switch the
        // slot's provider and thinking through the same app methods as the
        // TUI, so the agent must be home while the command runs. Model
        // turns take it straight back in run_one_turn.
        if let Some((agent, _)) = taken.take() {
            app.put_agent(&session_id.0, agent);
        }
        // Queued prompts get the same command path as the first one,
        // without running the command text as a model turn afterwards.
        let dispatch = cancelled.as_ref().and_then(|cancelled| {
            app.dispatch_if_active(&session_id.0, cancelled, || {
                if automatic.is_some() {
                    Ok(false)
                } else {
                    split_command_v2(&app, &cx, &session_id, &prompt)
                }
            })
        });
        let mut skip = false;
        let command = match dispatch {
            Some(Ok(command)) => command,
            Some(Err(_)) => false,
            None if automatic.is_some() || crate::serve::slash_command(&prompt).is_some() => {
                skip = true;
                false
            }
            None => false,
        };
        if skip {
            if first {
                // Balance the acceptance with a visible, cancelled turn
                // even when cancellation won before the first dispatch.
                send(&cx, &session_id, running_state(automatic.is_some()));
                send(
                    &cx,
                    &session_id,
                    SessionUpdate::StateUpdate(StateUpdate::Idle(
                        agent_client_protocol::v2::schema::IdleStateUpdate::new()
                            .stop_reason(StopReason::Cancelled),
                    )),
                );
            }
        } else if command {
            // The agent went home before dispatch; no model turn follows.
        } else {
            send(&cx, &session_id, running_state(automatic.is_some()));
            run_one_turn(
                &app,
                &cx,
                &session_id,
                prompt,
                images,
                automatic.take(),
                &mut taken,
                cancelled.take(),
                &mut steered,
            )
            .await;
        }
        first = false;
        match app.next_in_chain_v2(&session_id.0, &mut steered) {
            Some(super::app::ChainNext::Prompt(next, next_cancelled)) => {
                prompt = next.prompt;
                images = next.images;
                automatic = next.automatic;
                cancelled = Some(next_cancelled);
            }
            Some(super::app::ChainNext::Idle) | None => {
                _chain.armed = false;
                app.flush_automatic(&session_id.0);
                return;
            }
        }
    }
}

/// One turn, the v2 twin of the v1 turn engine: submissions, meters,
/// approvals, cancel all behave the same; the response settling is
/// gone (there is no per-turn response) and the idle state closes the
/// turn on the wire.
#[allow(clippy::too_many_lines)]
#[allow(clippy::too_many_arguments)]
async fn run_one_turn(
    app: &Arc<App>,
    cx: &ConnectionTo<Client>,
    session_id: &SessionId,
    mut prompt: String,
    mut images: Vec<rhema_core::Image>,
    mut automatic: Option<rhema_runtime_kit::monitor::AutomaticPrompt>,
    taken: &mut Option<(HostAgent, Arc<Mutex<AlwaysMemory>>)>,
    cancelled: Option<watch::Receiver<bool>>,
    steered: &mut crate::serve::app::SteerReceiver,
) {
    let (agent, memory) = taken.take().unwrap_or_else(|| {
        app.take_agent(&session_id.0).expect(
            "a chain turn finds the agent home: the chain is the only \
             taker and it puts the agent back between turns",
        )
    });
    let mut restore = SlotRestore {
        app: app.clone(),
        id: Arc::clone(&session_id.0),
        agent: Some(agent),
    };
    let (meter, context_size, pricing) = {
        let sessions = app.lock();
        let slot = sessions.get(session_id.0.as_ref());
        (
            slot.map(|slot| slot.meter.clone()),
            slot.and_then(|slot| slot.context_size),
            slot.and_then(|slot| slot.pricing),
        )
    };
    let Some(meter) = meter else {
        // The slot was evicted mid-chain, which no path reaches
        // today; if one ever does, the turn refuses and the agent
        // goes home through the guard's drop.
        send(
            cx,
            session_id,
            SessionUpdate::StateUpdate(StateUpdate::Idle(
                agent_client_protocol::v2::schema::IdleStateUpdate::new()
                    .stop_reason(StopReason::Error(ErrorStopReason::new())),
            )),
        );
        return;
    };
    let cancelled = cancelled.expect("every routed chain turn carries its cancel receiver");
    let approval = Arc::new(AcpApproval2::new(cx.clone(), session_id.clone(), memory, app.air_client()));
    let turn_submission =
        {
            let agent = restore.agent.as_mut().expect("the guard was just filled");
            agent.set_approval(approval);
            app.stamp_driver_state(&session_id.0, agent.session_mut());
            if app.base.is_some() {
                let app = Arc::clone(app);
                let slot_id = session_id.0.to_string();
                agent.set_commit_hook(Some(Box::new(move |session: &Session| {
                    app.note_history_len(&slot_id, session.history.len());
                    let mut session = session.clone();
                    let app = Arc::clone(&app);
                    let slot_id = slot_id.clone();
                    Box::pin(async move {
                        let (done_tx, done_rx) = tokio::sync::watch::channel(false);
                        // Publish before spawning: the blocking task can start
                        // on another thread immediately, and a cancel must
                        // already see the write it needs to wait for.
                        app.set_inflight_save(&slot_id, Some(done_rx));
                        let save_app = Arc::clone(&app);
                        let save_id = slot_id.clone();
                        let handle = tokio::task::spawn_blocking(move || {
                            let saved = save_app.save(&save_id, &mut session);
                            done_tx.send_replace(true);
                            saved
                        });
                        handle
                            .await
                            .map_err(|err| rhema_core::CommitError(err.to_string()))?
                            .map_err(rhema_core::CommitError)
                    })
                })));
            } else {
                let app = Arc::clone(app);
                let slot_id = session_id.0.to_string();
                agent.set_commit_hook(Some(Box::new(move |session: &Session| {
                    app.note_history_len(&slot_id, session.history.len());
                    Box::pin(async { Ok(()) })
                })));
            }
            let at = rhema_submissions::now();
            let submission =
                match rhema_submissions::turn::submit(agent.session_mut(), prompt.clone(), at) {
                    Ok(record) => record,
                    Err(err) => {
                        stop_with_error(cx, session_id, format!("cannot record the turn: {err}"));
                        return;
                    }
                };
            if let Err(err) =
                rhema_submissions::turn::start(agent.session_mut(), &submission.id, &prompt, at)
            {
                let _ = rhema_submissions::cancel(agent.session_mut(), &submission.id, at);
                stop_with_error(cx, session_id, format!("cannot record the turn: {err}"));
                return;
            }
            if let Err(err) = app.save(&session_id.0, agent.session_mut()) {
                let _ = rhema_submissions::settle(
                    agent.session_mut(),
                    &submission.id,
                    rhema_submissions::Outcome::Cancelled,
                    at,
                );
                stop_with_error(cx, session_id, format!("cannot record the turn: {err}"));
                return;
            }
            // A steered text prompt drops this future at its current await
            // and runs as the next generation on the same agent. The next
            // turn revives any committed calls, as the TUI does. An
            // interrupted generation keeps the current submission and
            // Running/Idle bracket; only the final generation settles it.
            let outcome =
                loop {
                    let answer_id = MessageId::new(app.fresh_id());
                    let mut sink = AcpSink2::new(cx.clone(), session_id.clone(), answer_id)
                        .measuring(meter.clone(), context_size, pricing);
                    let mut message = rhema_core::Message::text_with_images(
                        rhema_core::Role::User,
                        std::mem::take(&mut prompt),
                        std::mem::take(&mut images),
                    );
                    if let Some(automatic) = automatic.take() {
                        rhema_runtime_kit::monitor::annotate_automatic(&mut message, &automatic);
                    }
                    let turn = agent.turn_message(message, &mut sink);
                    tokio::pin!(turn);
                    tokio::select! {
                        biased;
                        _ = cancelled_turn(cancelled.clone()) => break None,
                        result = &mut turn => break Some(result),
                        Some(next) = steered.recv() => {
                            debug_assert!(next.responder.is_none(), "v2 answered on acceptance");
                            send(cx, session_id, steering_state());
                            prompt = next.prompt;
                            images = next.images;
                            automatic = next.automatic;
                        }
                    }
                };
            (outcome, submission.id)
        };
    let (outcome, turn_id) = turn_submission;
    if let Some(agent) = restore.agent.as_mut() {
        agent.set_commit_hook(None);
    }
    match outcome {
        Some(Ok(_output)) => {
            let mut agent = restore
                .agent
                .take()
                .expect("the guard still holds the agent");
            settle_turn(
                agent.session_mut(),
                &turn_id,
                rhema_submissions::Outcome::Done,
            );
            app.persist(&session_id.0, agent.session_mut());
            app.put_agent(&session_id.0, agent);
            note_activity_v2(app, &session_id.0, cx);
            // The turn's close: the client clears its running marker
            // and the queue's next prompt may start.
            send(
                cx,
                session_id,
                SessionUpdate::StateUpdate(StateUpdate::Idle(
                    agent_client_protocol::v2::schema::IdleStateUpdate::new(),
                )),
            );
        }
        Some(Err(err)) => {
            let mut agent = restore
                .agent
                .take()
                .expect("the guard still holds the agent");
            settle_turn(agent.session_mut(), &turn_id, failure_outcome(&err));
            app.persist(&session_id.0, agent.session_mut());
            app.put_agent(&session_id.0, agent);
            note_activity_v2(app, &session_id.0, cx);
            stop_with_error(cx, session_id, err.to_string());
        }
        // Dropped mid-turn by session/cancel: the history stays
        // load-bearing for the next prompt, and the idle close below
        // is the plain one.
        None => {
            let mut agent = restore
                .agent
                .take()
                .expect("the guard still holds the agent");
            // The settle write must land after any commit save the
            // cancel caught mid-flight: that save carries the turn
            // still running, and landing last would win the file.
            app.wait_inflight_save(&session_id.0).await;
            settle_turn(
                agent.session_mut(),
                &turn_id,
                rhema_submissions::Outcome::Cancelled,
            );
            app.persist(&session_id.0, agent.session_mut());
            rhema_core::close_orphaned_calls(&mut agent.session_mut().history);
            app.put_agent(&session_id.0, agent);
            note_activity_v2(app, &session_id.0, cx);
            send(
                cx,
                session_id,
                SessionUpdate::StateUpdate(StateUpdate::Idle(
                    agent_client_protocol::v2::schema::IdleStateUpdate::new()
                        .stop_reason(StopReason::Cancelled),
                )),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_running_state_uses_flat_namespaced_metadata() {
        let SessionUpdate::StateUpdate(StateUpdate::Running(running)) = running_state(true) else {
            panic!("automatic work opens a Running update");
        };
        let meta = running.meta.expect("automatic Running metadata");
        assert_eq!(meta["rs.rhema/automatic"], serde_json::json!(true));
        assert_eq!(meta.len(), 1);

        let SessionUpdate::StateUpdate(StateUpdate::Running(running)) = running_state(false) else {
            panic!("foreground work opens a Running update");
        };
        assert!(running.meta.is_none());

        let SessionUpdate::StateUpdate(StateUpdate::Running(running)) = steering_state() else {
            panic!("steering marks a Running generation boundary");
        };
        let meta = running.meta.expect("steering Running metadata");
        assert_eq!(meta["rs.rhema/steering"], serde_json::json!(true));
        assert_eq!(meta.len(), 1);
    }
}

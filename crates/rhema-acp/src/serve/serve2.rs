//! The protocol v2 serve path, behind the crate's `v2` feature.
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
    AbsolutePath, AgentCapabilities, AuthState, AuthStatusRequest, AuthStatusResponse,
    AvailableCommand, AvailableCommandInput, CancelSessionNotification, Command, ContentBlock,
    ContentChunk, DeleteSessionRequest, DeleteSessionResponse, ErrorStopReason, Implementation,
    InitializeRequest, InitializeResponse, ListSessionsRequest, ListSessionsResponse, MessageId,
    NewSessionRequest, NewSessionResponse, PromptCapabilities, PromptImageCapabilities,
    PromptRequest, PromptResponse, ResumeSessionRequest, SessionCapabilities,
    SessionDeleteCapabilities, SessionId, SessionInfo, SessionListCursor, SessionStatus,
    SessionStatusCapabilities, SessionStatusRequest, SessionStatusResponse, SessionUpdate,
    SetSessionConfigOptionRequest, SetSessionConfigOptionResponse, StateUpdate, StopReason,
    TextCommandInput, TextContent, UpdateSessionNotification, UserMessage,
};
use agent_client_protocol::v2::{ConnectionTo, Responder};
use agent_client_protocol::{Agent, Client, Error, on_receive_notification, on_receive_request};
use anyhow::Context;
use rhema_core::{Content, Role, Session};
use rhema_session_store::{SessionId as StoreSessionId, SessionStore};
use rhema_session_store_file::FileStore;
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
#[cfg(feature = "v2")]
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
    let result = Agent
        .v2()
        .name("rhema")
        .on_receive_request(
            async move |_request: InitializeRequest, responder, _cx| {
                responder.respond(
                    InitializeResponse::new(
                        ProtocolVersion::V2,
                        Implementation::new("rhema", env!("CARGO_PKG_VERSION")),
                    )
                    .capabilities(
                        AgentCapabilities::new().session(
                            SessionCapabilities::new()
                                .prompt(
                                    PromptCapabilities::new().image(PromptImageCapabilities::new()),
                                )
                                .delete(SessionDeleteCapabilities::new())
                                .status(SessionStatusCapabilities::new()),
                        ),
                    ),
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
    for (index, message) in session.history.iter().enumerate() {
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
                            .status(ToolCallStatus::Completed),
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
    let model = backend.model.clone();
    let provider = backend.provider.clone();
    // The catalog lands before the agent builds: its card for the
    // running model is what clamps the effort onto the levels the
    // model advertises.
    let catalog = app.catalog().await;
    let agent = HostAgent::new(app.agent_config(
        backend.provider.clone(),
        app.thinking(),
        App::reasoning_levels(&catalog, kind, &model),
        &model,
        &workspace,
        id,
    ))
    .map_err(|err| Error::internal_error().data(err.to_string()))?;
    let (context_size, pricing) = App::card_facts(&catalog, kind, &model);
    let slot = SessionSlot {
        kind,
        provider,
        agent: Some(agent),
        model,
        workspace,
        catalog_rows: catalog,
        thinking: app.thinking(),
        context_size,
        pricing,
        meter: Arc::new(Mutex::new(crate::sink::SessionMeter::default())),
        title: None,
        titled: false,
        cancel: None,
        inflight_save: None,
        queued: std::collections::VecDeque::new(),
        last_used: std::time::Instant::now(),
        memory: Arc::new(Mutex::new(AlwaysMemory::default())),
    };
    Ok((slot, backend))
}

/// One session update, with the failures a closed connection produces
/// dropped: the turn keeps running, the client just stopped listening.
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
    _cx: &ConnectionTo<Client>,
) -> Result<NewSessionResponse, Error> {
    let workspace = request.cwd.0.clone();
    let id = app.fresh_id();
    let (slot, backend) = make_slot(app, &id, workspace).await?;
    let selects = app.config_selects(
        backend.kind,
        &backend.model,
        app.thinking(),
        &slot.catalog_rows,
    );
    app.lock().insert(id.clone(), slot);
    app.evict_idle();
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
    let base = app.base.as_ref().ok_or_else(|| {
        Error::internal_error().data("no cache directory: cannot restore sessions")
    })?;
    let id = StoreSessionId::new(&*request.session_id.0).map_err(|err| {
        Error::invalid_params().data(format!("session {}: {err}", request.session_id.0))
    })?;
    let mut session = FileStore::new(base)
        .load(&id)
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
    let changes =
        rhema_submissions::reconcile(&mut session, &app.kinds(), rhema_submissions::now())
            .map_err(|err| {
                Error::internal_error().data(format!("session {}: {err}", request.session_id.0))
            })?;
    if !changes.is_empty() {
        FileStore::new(base).save(&id, &session).map_err(|err| {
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
    let agent = HostAgent::from_session(
        app.agent_config(
            backend.provider.clone(),
            app.thinking(),
            App::reasoning_levels(&catalog, backend.kind, &backend.model),
            &backend.model,
            &request.cwd.0,
            &request.session_id.0,
        ),
        session,
    )
    .map_err(|err| Error::internal_error().data(err.to_string()))?;
    replay_v2(cx, &request.session_id, agent.session());
    let selects = app.config_selects(backend.kind, &backend.model, app.thinking(), &catalog);
    let (context_size, pricing) = App::card_facts(&catalog, backend.kind, &backend.model);
    let slot = SessionSlot {
        kind: backend.kind,
        provider: backend.provider.clone(),
        agent: Some(agent),
        model: backend.model.clone(),
        workspace: request.cwd.0.clone(),
        catalog_rows: catalog,
        thinking: app.thinking(),
        context_size,
        pricing,
        meter: Arc::new(Mutex::new(crate::sink::SessionMeter::default())),
        title: restored_title.clone(),
        titled: restored_title.is_some(),
        cancel: None,
        inflight_save: None,
        queued: std::collections::VecDeque::new(),
        last_used: std::time::Instant::now(),
        memory: Arc::new(Mutex::new(AlwaysMemory::default())),
    };
    app.lock().insert(request.session_id.0.to_string(), slot);
    app.evict_idle();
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
        let Some(base) = &app.base else {
            return Err(Error::invalid_params().data(format!(
                "session {}: no saved session",
                request.session_id.0
            )));
        };
        let Ok(id) = rhema_session_store::SessionId::new(&*request.session_id.0) else {
            return Err(
                Error::invalid_params().data(format!("session {}: bad id", request.session_id.0))
            );
        };
        FileStore::new(base)
            .load(&id)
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
    Ok(SessionStatusResponse::new(status))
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
/// one runs, streams as updates. A prompt behind a running turn parks
/// in the slot's queue, answered when the running turn ends.
#[allow(clippy::too_many_lines)]
async fn prompt(
    app: Arc<App>,
    request: PromptRequest,
    responder: Responder<PromptResponse>,
    cx: ConnectionTo<Client>,
) -> Result<(), Error> {
    let session_id = request.session_id.clone();
    let mut prompt = String::new();
    let mut images = Vec::new();
    for block in &request.prompt {
        match block {
            ContentBlock::Text(text) => {
                if !prompt.is_empty() {
                    prompt.push('\n');
                }
                prompt.push_str(&text.text);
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
                images.push(rhema_core::Image::new(parsed, image.data.as_str()));
            }
            // Nothing beyond text and images is advertised, so
            // another block is a client bug worth naming.
            _ => {
                return Err(Error::invalid_request()
                    .data("only text and image prompt blocks are supported"));
            }
        }
    }
    // A fresh handle per call: the spawned turn task needs its own
    // Arc, and an AsyncFnMut closure may not give up what it captured.
    let message_id = MessageId::new(app.fresh_id());
    // A prompt whose first line names one of the session's commands
    // runs in place: the switch is answered as updates, the session
    // stays idle, and no turn enters the history. Any other slash
    // spelling is model input like any other text.
    if split_command_v2(&app, &cx, &session_id, &prompt).await? {
        return Ok(());
    }
    // The echo lands before the acceptance: the client applies its own
    // message to the history it renders, in the order the agent saw
    // it.
    send(
        &cx,
        &session_id,
        SessionUpdate::UserMessage(
            UserMessage::new(message_id.clone())
                .content(MaybeUndefined::Value(request.prompt.clone())),
        ),
    );
    send(
        &cx,
        &session_id,
        SessionUpdate::StateUpdate(StateUpdate::Running(Default::default())),
    );
    let route = app.route_prompt(&session_id.0, prompt, images, None);
    match route {
        // A turn is in flight: the prompt is parked, answered when its
        // own turn ends. The acceptance already went out.
        Ok(Route::Parked) => {
            let _ = responder.respond(PromptResponse::new(message_id));
        }
        Ok(Route::Run(run)) => {
            let crate::serve::app::RunRoute {
                agent,
                memory,
                prompt,
                images,
                responder: _,
            } = *run;
            // The cancel watcher installs before the acceptance goes
            // out: a v2 client may cancel the instant it sees the
            // message id, while the turn still runs in a task that
            // has not started yet.
            let (cancel, cancelled) = watch::channel(false);
            app.set_cancel(&session_id.0, Some(cancel));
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
                Some((agent, memory)),
                cancelled,
            ));
        }
        Err(err) => return Err(err),
    }
    Ok(())
}

/// Serves one prompt that names a session command, the v2 way: the
/// switch runs in place (no model call, no history entry), the answer
/// streams as the turn's message, and the selects ride along so
/// pickers re-render. `true` when the name was one of ours.
async fn split_command_v2(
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

/// One session's prompt chain, the v2 twin of the v1 chain: the
/// prompt in hand runs, then every prompt parked behind it, in
/// arrival order. Nothing is settled per turn; the idle state after
/// each turn is the client's "turn over" marker.
async fn prompt_chain(
    app: Arc<App>,
    cx: ConnectionTo<Client>,
    session_id: SessionId,
    prompt: String,
    images: Vec<rhema_core::Image>,
    taken: Option<(HostAgent, Arc<Mutex<AlwaysMemory>>)>,
    cancelled: watch::Receiver<bool>,
) {
    let mut taken = taken;
    let mut cancelled = Some(cancelled);
    let mut prompt = prompt;
    let mut images = images;
    loop {
        run_one_turn(
            &app,
            &cx,
            &session_id,
            prompt,
            images,
            &mut taken,
            cancelled.take(),
        )
        .await;
        // Between turns the agent goes home, so a command runs free.
        let Some(next) = app.pop_queued(&session_id.0) else {
            return;
        };
        prompt = next.prompt;
        images = next.images;
        // A parked prompt may name a command: runs in place, like a
        // direct one would, then the queue continues.
        if split_command_v2(&app, &cx, &session_id, &prompt)
            .await
            .unwrap_or(false)
        {
            continue;
        }
        // The echo and the running state, for the parked prompt the
        // client has long since seen accepted.
        send(
            &cx,
            &session_id,
            SessionUpdate::StateUpdate(StateUpdate::Running(
                agent_client_protocol::v2::schema::RunningStateUpdate::new(),
            )),
        );
    }
}

/// One turn, the v2 twin of the v1 turn engine: submissions, meters,
/// approvals, cancel all behave the same; the response settling is
/// gone (there is no per-turn response) and the idle state closes the
/// turn on the wire.
#[allow(clippy::too_many_lines)]
async fn run_one_turn(
    app: &Arc<App>,
    cx: &ConnectionTo<Client>,
    session_id: &SessionId,
    prompt: String,
    images: Vec<rhema_core::Image>,
    taken: &mut Option<(HostAgent, Arc<Mutex<AlwaysMemory>>)>,
    cancelled: Option<watch::Receiver<bool>>,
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
    let cancelled = match cancelled {
        // The prompt handler installed the watcher before the
        // acceptance went out; reuse it.
        Some(receiver) => receiver,
        // Queue-borne turns install their own: the queue's prompts
        // ran while no acceptance was outstanding.
        None => {
            let (cancel, receiver) = watch::channel(false);
            app.set_cancel(&session_id.0, Some(cancel));
            receiver
        }
    };
    let answer_id = MessageId::new(app.fresh_id());
    let mut sink = AcpSink2::new(cx.clone(), session_id.clone(), answer_id).measuring(
        meter,
        context_size,
        pricing,
    );
    let approval = Arc::new(AcpApproval2::new(cx.clone(), session_id.clone(), memory));
    let turn_submission = {
        let agent = restore.agent.as_mut().expect("the guard was just filled");
        agent.set_approval(approval);
        app.stamp_driver_state(&session_id.0, agent.session_mut());
        let commit = app
            .base
            .as_ref()
            .map(|base| Arc::new(FileStore::new(base)))
            .zip(rhema_session_store::SessionId::new(&*session_id.0).ok());
        if let Some((store, id)) = commit {
            let app = Arc::clone(app);
            let slot_id = session_id.0.to_string();
            agent.set_commit_hook(Some(Box::new(move |session: &Session| {
                let store = store.clone();
                let id = id.clone();
                let session = session.clone();
                let app = Arc::clone(&app);
                let slot_id = slot_id.clone();
                Box::pin(async move {
                    let (done_tx, done_rx) = tokio::sync::watch::channel(false);
                    let handle = tokio::task::spawn_blocking(move || {
                        let saved = store.save(&id, &session);
                        // Flipped inside the task, after the write: a
                        // cancelled turn watching the flag goes on
                        // only once this snapshot is fully on disk.
                        done_tx.send_replace(true);
                        saved
                    });
                    // Parked before the await: a cancel landing while
                    // the write runs must still find the flag.
                    app.set_inflight_save(&slot_id, Some(done_rx));
                    handle
                        .await
                        .map_err(|err| rhema_core::CommitError(err.to_string()))?
                        .map_err(Into::into)
                })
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
        if let Err(err) = app.save(&session_id.0, agent.session()) {
            let _ = rhema_submissions::settle(
                agent.session_mut(),
                &submission.id,
                rhema_submissions::Outcome::Cancelled,
                at,
            );
            stop_with_error(cx, session_id, format!("cannot record the turn: {err}"));
            return;
        }
        let turn = agent.turn_message(
            rhema_core::Message::text_with_images(rhema_core::Role::User, prompt, images),
            &mut sink,
        );
        tokio::pin!(turn);
        let outcome = tokio::select! {
            _ = cancelled_turn(cancelled) => None,
            result = &mut turn => Some(result),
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
            app.persist(&session_id.0, agent.session());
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
            app.persist(&session_id.0, agent.session());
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
            app.persist(&session_id.0, agent.session());
            rhema_core::close_orphaned_calls(&mut agent.session_mut().history);
            app.put_agent(&session_id.0, agent);
            note_activity_v2(app, &session_id.0, cx);
            send(
                cx,
                session_id,
                SessionUpdate::StateUpdate(StateUpdate::Idle(
                    agent_client_protocol::v2::schema::IdleStateUpdate::new(),
                )),
            );
        }
    }
}

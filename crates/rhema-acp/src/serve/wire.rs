//! The vocabulary translation between the engine and the wire: effort
//! and stop-reason mappings, the ACP command/select labels, the usage
//! and timestamp shapes, and the event replay a load answers with.

use super::*;

/// The reasoning effort a switch value names. `Default` parses
/// nowhere: over ACP it is not exposed, so a client cannot set it.
pub(crate) fn effort_of(value: &str) -> Option<ThinkingEffort> {
    ThinkingEffort::parse(value).filter(|effort| *effort != ThinkingEffort::Default)
}

/// A reasoning effort's value id, on the wire and in commands.
pub(crate) fn effort_id(effort: ThinkingEffort) -> &'static str {
    effort.as_str()
}

/// A reasoning effort's display name, capitalized where the wire id
/// stays lowercase.
pub(crate) fn effort_name(effort: ThinkingEffort) -> &'static str {
    match effort {
        ThinkingEffort::Default => "Default",
        ThinkingEffort::Minimal => "Minimal",
        ThinkingEffort::Low => "Low",
        ThinkingEffort::Medium => "Medium",
        ThinkingEffort::High => "High",
        ThinkingEffort::Max => "Max",
    }
}

/// The effort a client sees. `Default` is not among the exposed
/// levels, so it reads as the level an unset one resolves to.
pub(crate) fn exposed(effort: ThinkingEffort) -> ThinkingEffort {
    match effort {
        ThinkingEffort::Default => ThinkingEffort::Medium,
        named => named,
    }
}

/// A prompt's title: its first non-empty line, kept to a width a
/// session list can render.
pub(crate) fn title_of(prompt: &str) -> Option<String> {
    const MAX: usize = 77;
    let line = prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    let count = line.chars().count();
    let mut title: String = line.chars().take(MAX).collect();
    if count > MAX {
        title.push_str("...");
    }
    Some(title)
}

/// The list cursor a session row answers to: its sort position as
/// `saved_at:id`. An opaque string to the client, an orderable key
/// here, and stable across pages because rows never move in their
/// sort.
pub(crate) fn row_key(row: &rhema_session_store::Meta) -> String {
    format!("{}:{}", row.saved_at, row.id.as_str())
}

/// The wall clock of `millis` since the epoch, RFC 3339 with
/// milliseconds, UTC: the timestamp shape `SessionInfo` documents for
/// a listing row.
pub(crate) fn rfc3339_millis(millis: u64) -> String {
    rfc3339(millis / 1000, (millis % 1000) as u32)
}

/// The session's cumulative totals on the ACP usage shape: totals
/// across steps, cached prompts under the read key. `None` when the
/// session vanished under the response.
pub(crate) fn session_usage(
    app: &App,
    id: &str,
) -> Option<agent_client_protocol::v1::schema::Usage> {
    let meter = app.meter(id)?;
    let meter = meter
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (total, input, output, cached_read, _cost) = meter.totals();
    Some(
        agent_client_protocol::v1::schema::Usage::new(total, input, output)
            .cached_read_tokens(cached_read),
    )
}

/// The prompt response a turn ends with, carrying the session's
/// cumulative usage when the meter still stands.
pub(crate) fn prompt_response(stop: StopReason, app: &App, id: &str) -> PromptResponse {
    let response = PromptResponse::new(stop);
    match session_usage(app, id) {
        Some(usage) => response.usage(usage),
        None => response,
    }
}

/// The wall clock, RFC 3339 with milliseconds, UTC: the timestamp
/// shape `SessionInfoUpdate` documents. No time dependency, the
/// civil-from-days arithmetic is the whole trick.
pub(crate) fn rfc3339_now() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    rfc3339(now.as_secs(), now.subsec_millis())
}

pub(crate) fn rfc3339(secs: u64, millis: u32) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        rem / 3_600,
        (rem % 3_600) / 60,
        rem % 60
    )
}

/// The calendar date of `days` since 1970-01-01: `datealgo`'s one
/// copy of Hinnant's algorithm, saturated to its ±1.5 million-year
/// range, so no seconds value can panic a stamp.
pub(crate) fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let days = days.clamp(datealgo::RD_MIN as i64, datealgo::RD_MAX as i64) as i32;
    let (year, month, day) = datealgo::rd_to_date(days);
    (i64::from(year), u32::from(month), u32::from(day))
}

/// A model select choice's label: the display name when the listing
/// knows one, the id otherwise.
pub(crate) fn option_name(card: &rhema_provider::ModelCard) -> String {
    if card.display_name.is_empty() {
        card.id.clone()
    } else {
        card.display_name.clone()
    }
}

/// A model select choice's description: the provider kind serving the
/// model, then the card's facts, pricing and context window, when
/// the card knows them. The same line the TUI's picker renders; a
/// client shows it beside the choice's name.
pub(crate) fn card_description(provider: &str, card: &rhema_provider::ModelCard) -> String {
    let mut parts = vec![provider.to_owned()];
    if let Some(pricing) = card.pricing {
        parts.push(format!(
            "${:.2}/M in · ${:.2}/M out",
            pricing.input_per_mtok, pricing.output_per_mtok
        ));
    }
    if let Some(limit) = card.input_token_limit {
        parts.push(format!("{} ctx", format_tokens(limit)));
    }
    parts.join(" · ")
}

/// A model select choice's `_meta`: the card's facts a rich client
/// renders as picker cards. Numbers carry their unit in the key; the
/// names are the contract:
///
/// - `rhema/context_window`: the whole context, tokens
/// - `rhema/input_usd_per_mtok` / `rhema/output_usd_per_mtok`: list
///   pricing, US dollars per million tokens
/// - `rhema/vision`: the card says the model reads images; absent
///   means the card does not say
///
/// A plain client ignores `_meta` and loses nothing: the description
/// line carries the same facts as text.
pub(crate) fn card_meta(card: &rhema_provider::ModelCard) -> Option<Meta> {
    let mut meta = Meta::new();
    if let Some(limit) = card.input_token_limit {
        meta.insert("rhema/context_window".to_owned(), serde_json::json!(limit));
    }
    if let Some(pricing) = card.pricing {
        meta.insert(
            "rhema/input_usd_per_mtok".to_owned(),
            serde_json::json!(pricing.input_per_mtok),
        );
        meta.insert(
            "rhema/output_usd_per_mtok".to_owned(),
            serde_json::json!(pricing.output_per_mtok),
        );
    }
    if let Some(vision) = card.supports_vision {
        meta.insert("rhema/vision".to_owned(), serde_json::json!(vision));
    }
    if meta.is_empty() { None } else { Some(meta) }
}

/// Humanizes a token count the way the TUI's picker does: 1_048_576 →
/// "1.0M", 131_072 → "131k", small counts stay raw.
pub(crate) fn format_tokens(limit: u64) -> String {
    if limit >= 1_000_000 {
        format!("{:.1}M", limit as f64 / 1_000_000.0)
    } else if limit >= 10_000 {
        format!("{}k", limit / 1_000)
    } else {
        format!("{limit}")
    }
}

/// A driver failure on the wire: an internal error carrying the
/// driver's own text.
pub(crate) fn err_to_error(err: &HostAgentError) -> Error {
    Error::internal_error().data(err.to_string())
}

/// The engine's stop reasons on the ACP wire. A completed turn never
/// stops on `ToolUse` (the turn loop resolves those), and the remaining
/// engine reasons all read as a normal end of turn.
pub(crate) fn acp_stop(reason: &EngineStop) -> StopReason {
    match reason {
        EngineStop::MaxTokens => StopReason::MaxTokens,
        EngineStop::EndTurn | EngineStop::StopSequence | EngineStop::Other(_) => {
            StopReason::EndTurn
        }
        EngineStop::ToolUse => StopReason::EndTurn,
        // The reasons grow across releases; a reason this crate
        // predates still reads as a normal end of turn.
        _ => StopReason::EndTurn,
    }
}

/// Replays a restored history as session updates, live order, before
/// the `session/load` response: user and assistant text as message
/// chunks, calls with their results as completed or failed tool calls.
pub(crate) fn replay(cx: &ConnectionTo<Client>, session_id: &SessionId, session: &Session) {
    for message in &session.history {
        for content in &message.content {
            let update = match (message.role, content) {
                (Role::User, Content::Text(text)) => Some(SessionUpdate::UserMessageChunk(
                    ContentChunk::new(ContentBlock::Text(TextContent::new(text.clone()))),
                )),
                (Role::Assistant, Content::Text(text)) => Some(SessionUpdate::AgentMessageChunk(
                    ContentChunk::new(ContentBlock::Text(TextContent::new(text.clone()))),
                )),
                (Role::Assistant, Content::ToolCall(call)) => {
                    let title = call
                        .args
                        .get("command")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                        .unwrap_or_else(|| call.name.clone());
                    Some(SessionUpdate::ToolCall(
                        ToolCall::new(ToolCallId::new(call.id.clone()), title)
                            .name(call.name.clone())
                            .kind(tool_kind(&call.name)),
                    ))
                }
                (Role::Tool, Content::ToolResult(result)) => {
                    Some(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                        ToolCallId::new(result.id.clone()),
                        ToolCallUpdateFields::new()
                            .status(if result.is_error {
                                ToolCallStatus::Failed
                            } else {
                                ToolCallStatus::Completed
                            })
                            .content(vec![ToolCallContent::from(ContentBlock::Text(
                                TextContent::new(result.content.clone()),
                            ))]),
                    )))
                }
                _ => None,
            };
            if let Some(update) = update {
                let _ = cx.send_notification(SessionNotification::new(session_id.clone(), update));
            }
        }
    }
}

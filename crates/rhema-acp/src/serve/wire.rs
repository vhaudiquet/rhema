//! The vocabulary translation between the engine and the wire: effort
//! and stop-reason mappings, the ACP command/select labels, the usage
//! and timestamp shapes, and the event replay a load answers with.

use super::*;

/// Optional desktop features, negotiated in initialize's `_meta`.
/// Clients that do not read this object keep the baseline ACP behavior.
pub(crate) fn initialize_meta(steering: bool) -> Meta {
    Meta::from_iter([(
        "rs.rhema/capabilities".to_owned(),
        serde_json::json!({
            "version": 1,
            "steering": steering,
            "mcp": true
        }),
    )])
}

/// Detects whether the client declared the JetBrains AIR namespace in
/// its initialize `clientCapabilities._meta`. AIR clients get the
/// `_meta.jetbrains.air` extension data; every other client gets only
/// the standard ACP fields and the `rs.rhema/*` keys.
pub(crate) fn is_air_client(client_meta: Option<&Meta>) -> bool {
    client_meta
        .and_then(|meta| meta.get("jetbrains"))
        .and_then(|jb| jb.get("air"))
        .is_some()
}

/// The AIR capabilities this agent advertises to an AIR client, in the
/// initialize response `_meta.jetbrains.air`. Only capabilities that
/// are fully implemented are listed; advertising an extension without
/// implementing its wire contract misleads clients that declare it.
pub(crate) fn air_agent_capabilities() -> Vec<&'static str> {
    vec![
        "reasoningEfforts",
        "recommendedValue",
        "loadReplayEnd",
    ]
}

/// The initialize response `_meta` for an AIR client: the AIR agent
/// declaration under `_meta.jetbrains.air`, plus the shared `steering`
/// key. Rhema's own `rs.rhema/capabilities` rides alongside for clients
/// that read both namespaces.
pub(crate) fn air_initialize_meta(steering: bool) -> Meta {
    let mut meta = initialize_meta(steering);
    meta.insert(
        "jetbrains".to_owned(),
        serde_json::json!({
            "air": {
                "version": 1,
                "capabilities": air_agent_capabilities(),
            }
        }),
    );
    meta.insert(
        "steering".to_owned(),
        serde_json::json!({ "supported": steering }),
    );
    meta
}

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
/// - `rs.rhema/context_window`: the whole context, tokens
/// - `rs.rhema/input_usd_per_mtok` / `rs.rhema/output_usd_per_mtok`: list
///   pricing, US dollars per million tokens
/// - `rs.rhema/vision`: the card says the model reads images; absent
///   means the card does not say
///
/// A plain client ignores `_meta` and loses nothing: the description
/// line carries the same facts as text.
pub(crate) fn card_meta(card: &rhema_provider::ModelCard) -> Option<Meta> {
    let mut meta = Meta::new();
    if let Some(limit) = card.input_token_limit {
        meta.insert(
            "rs.rhema/context_window".to_owned(),
            serde_json::json!(limit),
        );
    }
    if let Some(pricing) = card.pricing {
        meta.insert(
            "rs.rhema/input_usd_per_mtok".to_owned(),
            serde_json::json!(pricing.input_per_mtok),
        );
        meta.insert(
            "rs.rhema/output_usd_per_mtok".to_owned(),
            serde_json::json!(pricing.output_per_mtok),
        );
    }
    if let Some(vision) = card.supports_vision {
        meta.insert("rs.rhema/vision".to_owned(), serde_json::json!(vision));
    }
    if meta.is_empty() { None } else { Some(meta) }
}

/// The AIR `reasoningEfforts` metadata for a model select option, under
/// `_meta.jetbrains.air.reasoningEfforts`. Carries the effort levels
/// the model advertises and the recommended level. Sent only to AIR
/// clients; a model with no advertised levels gets no entry.
pub(crate) fn air_reasoning_efforts_meta(
    card: &rhema_provider::ModelCard,
) -> Option<serde_json::Value> {
    if card.reasoning_levels.is_empty() {
        return None;
    }
    let values: Vec<&str> = card
        .reasoning_levels
        .iter()
        .map(|effort| effort.as_str())
        .collect();
    // The recommended level is `medium` when the model offers it, else
    // the first advertised level — the same rule the thinking select
    // uses for its default row.
    let recommended = if card
        .reasoning_levels
        .contains(&ThinkingEffort::Medium)
    {
        "medium"
    } else {
        values.first().copied().unwrap_or("medium")
    };
    Some(serde_json::json!({
        "jetbrains": {
            "air": {
                "version": 1,
                "reasoningEfforts": {
                    "values": values,
                    "recommended": recommended,
                }
            }
        }
    }))
}

/// The AIR `recommendedValue` metadata for a config option, under
/// `_meta.jetbrains.air.recommendedValue`. Marks the recommended choice
/// in a select so the client can highlight it.
pub(crate) fn air_recommended_value_meta(recommended: &str) -> serde_json::Value {
    serde_json::json!({
        "jetbrains": {
            "air": {
                "version": 1,
                "recommendedValue": recommended,
            }
        }
    })
}

/// Merges AIR metadata into an existing `_meta` map. The AIR keys live
/// under `jetbrains.air` alongside any `rs.rhema/*` keys already
/// present, so a client that reads both namespaces gets both.
pub(crate) fn merge_air_meta(meta: &mut Meta, air: serde_json::Value) {
    if let Some(obj) = air.as_object() {
        for (key, value) in obj {
            meta.insert(key.clone(), value.clone());
        }
    }
}

/// The `_meta.jetbrains.air.loadReplayEnd` marker sent in a
/// `session_info_update` after the full history replay of a loaded
/// session, telling an AIR client the load spinner can stop.
pub(crate) fn air_load_replay_end_meta() -> Meta {
    Meta::from_iter([(
        "jetbrains".to_owned(),
        serde_json::json!({
            "air": {
                "version": 1,
                "loadReplayEnd": true,
            }
        }),
    )])
}

/// The `_meta.jetbrains.air.permission` presentation hint sent on a
/// `session/request_permission` request to an AIR client. The `title`
/// is the heading of the approval dialog; `description` names the
/// reason for the prompt when one exists.
pub(crate) fn air_permission_meta(title: &str, description: Option<&str>) -> Meta {
    let mut permission = serde_json::json!({
        "version": 1,
        "title": title,
    });
    if let Some(desc) = description {
        permission["description"] = serde_json::json!(desc);
    }
    Meta::from_iter([(
        "jetbrains".to_owned(),
        serde_json::json!({
            "air": {
                "version": 1,
                "permission": permission,
            }
        }),
    )])
}

/// Builds a `SubagentUpdate` announcing a child session spawn.
/// The child is running; the title is the subagent's job label.
pub(crate) fn subagent_started_update(
    child: &rhema_session_store::SessionId,
    title: &str,
) -> agent_client_protocol::v1::schema::SubagentUpdate {
    use agent_client_protocol::v1::schema::{
        RunningStateUpdate, SessionId as AcpSessionId, StateUpdate, SubagentUpdate,
    };
    SubagentUpdate::new(AcpSessionId::new(child.as_str().to_owned()))
        .title(title.to_owned())
        .state(StateUpdate::Running(RunningStateUpdate::new()))
}

/// Builds a `SubagentUpdate` marking a child session as settled.
/// The state is `Idle` for a clean finish, with a stop reason for
/// failures or cancellation.
pub(crate) fn subagent_settled_update(
    child: &rhema_session_store::SessionId,
    outcome: &rhema_submissions::Outcome,
) -> agent_client_protocol::v1::schema::SubagentUpdate {
    use agent_client_protocol::v1::schema::{
        IdleStateUpdate, IdleStopReason, SessionId as AcpSessionId, StateUpdate, SubagentUpdate,
    };
    let idle = match outcome {
        rhema_submissions::Outcome::Done => IdleStateUpdate::new(),
        rhema_submissions::Outcome::Failed { .. } => {
            IdleStateUpdate::new().stop_reason(IdleStopReason::Refusal)
        }
        rhema_submissions::Outcome::Cancelled => {
            IdleStateUpdate::new().stop_reason(IdleStopReason::Cancelled)
        }
    };
    SubagentUpdate::new(AcpSessionId::new(child.as_str().to_owned()))
        .state(StateUpdate::Idle(idle))
}

/// Builds a `SessionMessage` carrying a subagent's launch prompt,
/// sent from the parent session to the child session.
pub(crate) fn subagent_launch_message(
    parent: &agent_client_protocol::v1::schema::SessionId,
    child: &rhema_session_store::SessionId,
    prompt: &str,
) -> agent_client_protocol::v1::schema::SessionMessage {
    use agent_client_protocol::v1::schema::{
        ContentBlock, MessageId, SessionId as AcpSessionId, SessionMessage, TextContent,
    };
    SessionMessage::new(MessageId::new(format!(
        "subagent-launch-{}",
        child.as_str()
    )))
    .sender_session_id(parent.clone())
    .recipient_session_id(AcpSessionId::new(child.as_str().to_owned()))
    .content(vec![ContentBlock::Text(TextContent::new(prompt.to_owned()))])
}

/// V2: Builds a `SubagentUpdate` announcing a child session spawn.
pub(crate) fn subagent_started_update_v2(
    child: &rhema_session_store::SessionId,
    title: &str,
) -> agent_client_protocol::v2::schema::SubagentUpdate {
    use agent_client_protocol::v2::schema::{
        RunningStateUpdate, SessionId as AcpSessionId, StateUpdate, SubagentUpdate,
    };
    SubagentUpdate::new(AcpSessionId::new(child.as_str().to_owned()))
        .title(title.to_owned())
        .state(StateUpdate::Running(RunningStateUpdate::new()))
}

/// V2: Builds a `SubagentUpdate` marking a child session as settled.
pub(crate) fn subagent_settled_update_v2(
    child: &rhema_session_store::SessionId,
    outcome: &rhema_submissions::Outcome,
) -> agent_client_protocol::v2::schema::SubagentUpdate {
    use agent_client_protocol::v2::schema::{
        IdleStateUpdate, SessionId as AcpSessionId, StateUpdate, StopReason, SubagentUpdate,
    };
    let idle = match outcome {
        rhema_submissions::Outcome::Done => IdleStateUpdate::new(),
        rhema_submissions::Outcome::Failed { .. } => {
            IdleStateUpdate::new().stop_reason(StopReason::Refusal)
        }
        rhema_submissions::Outcome::Cancelled => {
            IdleStateUpdate::new().stop_reason(StopReason::Cancelled)
        }
    };
    SubagentUpdate::new(AcpSessionId::new(child.as_str().to_owned()))
        .state(StateUpdate::Idle(idle))
}

/// V2: Builds a `SessionMessage` carrying a subagent's launch prompt.
pub(crate) fn subagent_launch_message_v2(
    parent: &agent_client_protocol::v2::schema::SessionId,
    child: &rhema_session_store::SessionId,
    prompt: &str,
) -> agent_client_protocol::v2::schema::SessionMessage {
    use agent_client_protocol::v2::schema::{
        ContentBlock, MessageId, SessionId as AcpSessionId, SessionMessage, TextContent,
    };
    SessionMessage::new(MessageId::new(format!(
        "subagent-launch-{}",
        child.as_str()
    )))
    .sender_session_id(parent.clone())
    .recipient_session_id(AcpSessionId::new(child.as_str().to_owned()))
    .content(vec![ContentBlock::Text(TextContent::new(prompt.to_owned()))])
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

const AUTOMATIC_CARDS_KEY: &str = "automatic_cards";

/// One finish card drained from a feed. Its position is captured by the
/// drain, not by the later save that happens to persist it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AutomaticCard {
    pub(crate) notice: rhema_runtime_kit::monitor::AutomaticNotice,
    /// The source job id or recovered child id, when the feed has one.
    pub(crate) id: Option<String>,
    pub(crate) after: usize,
}

/// A finish card's durable position: after this many history messages.
/// Cards detected mid-turn do not become model input, so they ride the
/// driver-owned state instead of a synthetic conversation message.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct StoredAutomaticCard {
    pub(crate) after: usize,
    pub(crate) kind: String,
    pub(crate) text: String,
    /// Older card logs have no source id. New logs use it to recognize a
    /// recovered finish without comparing its wording.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) id: Option<String>,
}

pub(crate) fn record_automatic_cards(session: &mut Session, cards: Vec<AutomaticCard>) {
    if cards.is_empty() {
        return;
    }
    if !session.driver_state.is_object() {
        session.driver_state = serde_json::Value::Object(serde_json::Map::new());
    }
    let object = session
        .driver_state
        .as_object_mut()
        .expect("object installed");
    let entries = object
        .entry(AUTOMATIC_CARDS_KEY.to_owned())
        .or_insert_with(|| serde_json::Value::Array(Vec::new()));
    if !entries.is_array() {
        *entries = serde_json::Value::Array(Vec::new());
    }
    let entries = entries.as_array_mut().expect("array installed");
    entries.extend(cards.into_iter().map(|card| {
        serde_json::to_value(StoredAutomaticCard {
            after: card.after,
            kind: card.notice.kind.as_str().to_owned(),
            text: card.notice.text,
            id: card.id,
        })
        .unwrap_or(serde_json::Value::Null)
    }));
}

/// `Some` when this session carries the durable card log, including an
/// empty log. Older automatic prompts have annotations but no log.
pub(crate) fn stored_automatic_cards(session: &Session) -> Option<Vec<StoredAutomaticCard>> {
    serde_json::from_value(session.driver_state.get(AUTOMATIC_CARDS_KEY)?.clone()).ok()
}

/// Merges the card log retained after a failed clone save into a newer
/// snapshot. Exact positions stay distinct; repeated identical finishes
/// are matched one-to-one rather than deduplicated by their text.
pub(crate) fn merge_automatic_card_checkpoint(
    session: &mut Session,
    checkpoint: &serde_json::Value,
) {
    let Some(raw) = checkpoint.get(AUTOMATIC_CARDS_KEY) else {
        return;
    };
    let Ok(durable) = serde_json::from_value::<Vec<StoredAutomaticCard>>(raw.clone()) else {
        return;
    };
    let live = stored_automatic_cards(session).unwrap_or_default();
    let mut remaining = durable.clone();
    let mut additions = Vec::new();
    for card in live {
        if let Some(index) = remaining.iter().position(|saved| *saved == card) {
            remaining.remove(index);
        } else {
            additions.push(card);
        }
    }
    let mut merged = durable;
    merged.extend(additions);
    if !session.driver_state.is_object() {
        session.driver_state = serde_json::Value::Object(serde_json::Map::new());
    }
    session.driver_state[AUTOMATIC_CARDS_KEY] =
        serde_json::to_value(merged).unwrap_or(serde_json::Value::Array(Vec::new()));
}

pub(crate) fn stored_card_notice(
    card: &StoredAutomaticCard,
) -> Option<rhema_runtime_kit::monitor::AutomaticNotice> {
    use rhema_runtime_kit::monitor::AutomaticKind;
    let kind = match card.kind.as_str() {
        "job" => AutomaticKind::Job,
        "subagent" => AutomaticKind::Subagent,
        _ => return None,
    };
    Some(rhema_runtime_kit::monitor::AutomaticNotice {
        kind,
        text: card.text.clone(),
    })
}

/// Selects automatic notices in restored history order. Durable cards
/// own their logged positions; annotations backfill only cards absent
/// from that log, while repeated annotations do not duplicate a match.
pub(crate) struct ReplayAutomatic {
    stored: Option<Vec<StoredAutomaticCard>>,
    history_len: usize,
    /// Log entries not yet matched to an annotation.
    unmatched: std::cell::RefCell<Vec<StoredAutomaticCard>>,
    /// Cards already matched across repeated automatic prompts.
    matched: std::cell::RefCell<Vec<rhema_runtime_kit::monitor::AutomaticNotice>>,
}

impl ReplayAutomatic {
    pub(crate) fn new(session: &Session) -> Self {
        let stored = stored_automatic_cards(session);
        let unmatched = stored.clone().unwrap_or_default();
        Self {
            stored,
            history_len: session.history.len(),
            unmatched: std::cell::RefCell::new(unmatched),
            matched: std::cell::RefCell::new(Vec::new()),
        }
    }

    pub(crate) fn cards_at(
        &self,
        index: usize,
    ) -> Vec<rhema_runtime_kit::monitor::AutomaticNotice> {
        self.stored
            .as_ref()
            .into_iter()
            .flatten()
            .filter(|card| card.after == index || (index == self.history_len && card.after > index))
            .filter_map(stored_card_notice)
            .collect()
    }

    /// Notices an annotated prompt contributes to the display replay.
    /// A log entry suppresses one matching annotation. Older annotations
    /// with no corresponding log entry are backfilled instead of being
    /// hidden by the presence of an unrelated log.
    pub(crate) fn notices_from_annotation(
        &self,
        prompt: rhema_runtime_kit::monitor::AutomaticPrompt,
    ) -> Vec<rhema_runtime_kit::monitor::AutomaticNotice> {
        if self.stored.is_none() {
            return prompt.notices;
        }
        let mut unmatched = self.unmatched.borrow_mut();
        let mut matched = self.matched.borrow_mut();
        let mut notices = Vec::new();
        for notice in prompt.notices {
            // Repeated lines inside one automatic prompt are repeated model
            // input for one display card, not extra display cards.
            if matched.contains(&notice) {
                continue;
            }
            let stored = unmatched
                .iter()
                .position(|card| card.kind == notice.kind.as_str() && card.text == notice.text);
            if let Some(index) = stored {
                unmatched.remove(index);
                matched.push(notice);
            } else {
                notices.push(notice);
            }
        }
        notices
    }
}

/// The extension metadata a desktop uses to render a finish as a status
/// card rather than an ordinary notice or user bubble.
pub(crate) fn automatic_meta(
    notice: &rhema_runtime_kit::monitor::AutomaticNotice,
) -> serde_json::Map<String, serde_json::Value> {
    serde_json::Map::from_iter([
        ("rs.rhema/automatic".to_owned(), serde_json::json!(true)),
        (
            "rs.rhema/kind".to_owned(),
            serde_json::json!(notice.kind.as_str()),
        ),
    ])
}

/// Replays a restored history as session updates, live order, before
/// the `session/load` response: user and assistant text as message
/// chunks, calls with their results as completed or failed tool calls.
pub(crate) fn replay(
    cx: &ConnectionTo<Client>,
    session_id: &SessionId,
    session: &Session,
    notices: bool,
) {
    let automatic = ReplayAutomatic::new(session);
    let send_notice = |notice: rhema_runtime_kit::monitor::AutomaticNotice| {
        if !notices {
            return;
        }
        let update = SessionUpdate::Notice(
            agent_client_protocol::v1::schema::Notice::new(
                agent_client_protocol::v1::schema::NoticeSeverity::Info,
                notice.text.clone(),
            )
            .meta(automatic_meta(&notice)),
        );
        let _ = cx.send_notification(SessionNotification::new(session_id.clone(), update));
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

#[cfg(test)]
mod automatic_card_tests {
    use super::*;
    use rhema_runtime_kit::monitor::{AutomaticKind, AutomaticNotice};

    #[test]
    fn automatic_wire_metadata_uses_flat_namespaced_keys() {
        let meta = automatic_meta(&AutomaticNotice {
            kind: AutomaticKind::Job,
            text: "job finished".to_owned(),
        });
        assert_eq!(
            meta,
            serde_json::Map::from_iter([
                ("rs.rhema/automatic".to_owned(), serde_json::json!(true)),
                ("rs.rhema/kind".to_owned(), serde_json::json!("job")),
            ])
        );
    }

    #[test]
    fn model_card_wire_metadata_uses_flat_namespaced_keys() {
        let card = rhema_provider::ModelCard {
            id: "mock".to_owned(),
            display_name: "Mock".to_owned(),
            description: String::new(),
            input_token_limit: Some(128_000),
            output_token_limit: None,
            supports_vision: Some(true),
            supports_chat: true,
            pricing: Some(rhema_provider::Pricing {
                input_per_mtok: 1.25,
                output_per_mtok: 5.0,
                cached_input_per_mtok: None,
            }),
            family: None,
            release_date: None,
            reasoning_levels: Vec::new(),
        };
        let meta = card_meta(&card).expect("the card has metadata");
        assert_eq!(meta["rs.rhema/context_window"], serde_json::json!(128_000));
        assert_eq!(meta["rs.rhema/vision"], serde_json::json!(true));
        assert_eq!(meta["rs.rhema/input_usd_per_mtok"], serde_json::json!(1.25));
        assert_eq!(meta["rs.rhema/output_usd_per_mtok"], serde_json::json!(5.0));
        assert_eq!(meta.len(), 4);
    }

    fn record_notices(session: &mut Session, notices: Vec<AutomaticNotice>) {
        let after = session.history.len();
        record_automatic_cards(
            session,
            notices
                .into_iter()
                .map(|notice| AutomaticCard {
                    notice,
                    id: None,
                    after,
                })
                .collect(),
        );
    }

    #[test]
    fn card_log_preserves_driver_state_and_history_positions() {
        let mut session = Session {
            history: vec![rhema_core::Message::text(Role::User, "hello")],
            driver_state: serde_json::json!({
                "submissions": [{"id": "turn-1", "status": "Running"}]
            }),
            ..Session::default()
        };
        record_notices(
            &mut session,
            vec![AutomaticNotice {
                kind: AutomaticKind::Job,
                text: "Background job abc has finished (exit 0).".to_owned(),
            }],
        );

        assert_eq!(
            session.driver_state["submissions"][0]["id"], "turn-1",
            "the card log must not replace the submission ledger"
        );
        let cards = stored_automatic_cards(&session).expect("the card log");
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].after, 1);
        let notice = stored_card_notice(&cards[0]).expect("a known kind");
        assert_eq!(notice.kind, AutomaticKind::Job);
        assert_eq!(notice.text, "Background job abc has finished (exit 0).");
    }

    #[test]
    fn a_stored_card_log_owns_positions_and_repeated_annotations_add_no_cards() {
        let logged = AutomaticNotice {
            kind: AutomaticKind::Job,
            text: "job one finished".to_owned(),
        };
        let card_only = AutomaticNotice {
            kind: AutomaticKind::Job,
            text: "job two finished".to_owned(),
        };
        let prompt = rhema_runtime_kit::monitor::AutomaticPrompt {
            notices: vec![logged.clone(), logged.clone()],
        };
        let mut message = rhema_core::Message::text(Role::User, prompt.text());
        rhema_runtime_kit::monitor::annotate_automatic(&mut message, &prompt);
        let mut session = Session::default();
        record_notices(&mut session, vec![logged.clone()]);
        session.history.push(message);
        record_notices(&mut session, vec![card_only.clone()]);

        let replay = ReplayAutomatic::new(&session);
        assert_eq!(replay.cards_at(0), vec![logged]);
        assert_eq!(replay.cards_at(1), vec![card_only]);
        assert!(
            replay.notices_from_annotation(prompt).is_empty(),
            "re-announced steering notices do not duplicate the stored card"
        );
    }

    #[test]
    fn a_steering_annotation_and_its_later_card_replay_at_the_card_offset() {
        let notice = AutomaticNotice {
            kind: AutomaticKind::Job,
            text: "job one finished".to_owned(),
        };
        let prompt = rhema_runtime_kit::monitor::AutomaticPrompt {
            notices: vec![notice.clone()],
        };
        let mut message = rhema_core::Message::text(Role::User, prompt.text());
        rhema_runtime_kit::monitor::annotate_automatic(&mut message, &prompt);
        let mut session = Session {
            history: vec![
                message,
                rhema_core::Message::text(Role::Assistant, "working"),
            ],
            ..Session::default()
        };
        record_notices(&mut session, vec![notice.clone()]);

        let replay = ReplayAutomatic::new(&session);
        assert!(replay.cards_at(0).is_empty());
        assert!(replay.cards_at(1).is_empty());
        assert_eq!(replay.cards_at(2), vec![notice]);
        assert!(replay.notices_from_annotation(prompt).is_empty());
    }

    #[test]
    fn annotations_supply_notices_when_an_older_session_has_no_card_log() {
        let notice = AutomaticNotice {
            kind: AutomaticKind::Job,
            text: "job one finished".to_owned(),
        };
        let prompt = rhema_runtime_kit::monitor::AutomaticPrompt {
            notices: vec![notice.clone()],
        };
        let replay = ReplayAutomatic::new(&Session::default());
        assert_eq!(replay.notices_from_annotation(prompt), vec![notice]);
    }

    #[test]
    fn an_older_annotation_is_backfilled_beside_an_unrelated_card_log() {
        let older = AutomaticNotice {
            kind: AutomaticKind::Job,
            text: "older job finished".to_owned(),
        };
        let logged = AutomaticNotice {
            kind: AutomaticKind::Job,
            text: "newer job finished".to_owned(),
        };
        let prompt = rhema_runtime_kit::monitor::AutomaticPrompt {
            notices: vec![older.clone()],
        };
        let mut message = rhema_core::Message::text(Role::User, prompt.text());
        rhema_runtime_kit::monitor::annotate_automatic(&mut message, &prompt);
        let mut session = Session {
            history: vec![message],
            ..Session::default()
        };
        record_automatic_cards(
            &mut session,
            vec![AutomaticCard {
                notice: logged.clone(),
                id: Some("new-job".to_owned()),
                after: 1,
            }],
        );

        let replay = ReplayAutomatic::new(&session);
        assert_eq!(replay.notices_from_annotation(prompt), vec![older]);
        assert_eq!(replay.cards_at(1), vec![logged]);
    }

    #[test]
    fn repeated_annotations_share_one_matching_log_entry() {
        let notice = AutomaticNotice {
            kind: AutomaticKind::Job,
            text: "job finished".to_owned(),
        };
        let prompt = rhema_runtime_kit::monitor::AutomaticPrompt {
            notices: vec![notice.clone()],
        };
        let mut session = Session::default();
        record_notices(&mut session, vec![notice.clone()]);
        let replay = ReplayAutomatic::new(&session);

        assert!(replay.notices_from_annotation(prompt.clone()).is_empty());
        assert!(replay.notices_from_annotation(prompt).is_empty());
    }

    #[test]
    fn one_save_preserves_cards_from_different_drain_offsets() {
        let first = AutomaticNotice {
            kind: AutomaticKind::Job,
            text: "first".to_owned(),
        };
        let second = AutomaticNotice {
            kind: AutomaticKind::Job,
            text: "second".to_owned(),
        };
        let mut session = Session {
            history: vec![
                rhema_core::Message::text(Role::User, "one"),
                rhema_core::Message::text(Role::Assistant, "two"),
            ],
            ..Session::default()
        };
        record_automatic_cards(
            &mut session,
            vec![
                AutomaticCard {
                    notice: first,
                    id: Some("first-id".to_owned()),
                    after: 0,
                },
                AutomaticCard {
                    notice: second,
                    id: Some("second-id".to_owned()),
                    after: 1,
                },
            ],
        );

        let cards = stored_automatic_cards(&session).expect("the card log");
        assert_eq!(
            cards.iter().map(|card| card.after).collect::<Vec<_>>(),
            vec![0, 1]
        );
        assert_eq!(cards[0].text, "first");
        assert_eq!(cards[1].text, "second");
        assert_eq!(cards[0].id.as_deref(), Some("first-id"));
    }

    #[test]
    fn a_card_beyond_a_stale_history_snapshot_still_replays_at_the_end() {
        let notice = AutomaticNotice {
            kind: AutomaticKind::Job,
            text: "late card".to_owned(),
        };
        let mut session = Session {
            history: vec![rhema_core::Message::text(Role::User, "short snapshot")],
            ..Session::default()
        };
        record_automatic_cards(
            &mut session,
            vec![AutomaticCard {
                notice: notice.clone(),
                id: Some("late-job".to_owned()),
                after: 3,
            }],
        );

        let replay = ReplayAutomatic::new(&session);
        assert!(replay.cards_at(0).is_empty());
        assert_eq!(replay.cards_at(1), vec![notice]);
    }

    #[test]
    fn a_malformed_card_log_reads_as_absent() {
        let session = Session {
            driver_state: serde_json::json!({"automatic_cards": {"bad": true}}),
            ..Session::default()
        };
        assert!(stored_automatic_cards(&session).is_none());
    }
}

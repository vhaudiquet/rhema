//! The connection's state: [`App`], one slot per live session, the
//! slot bookkeeping the prompt lifecycle leans on (take, put, cancel,
//! evict), and the config/select and slash-command machinery.

use super::mcp::McpState;
use super::wire::*;
use super::*;
use agent_client_protocol::v1::schema::SessionInfo;
use agent_client_protocol::v1::{ConnectionTo, Responder};
use rhema_runtime_kit::jobs::JobsHandle;
use rhema_runtime_kit::monitor::{AutomaticKind, AutomaticNotice, AutomaticPrompt};
use rhema_session_store::SessionStore;
use rhema_subagents::SubagentHandle;

use agent_client_protocol::v1::schema::PromptResponse;

/// The most live sessions one connection holds. Real clients keep a
/// handful open; the cap is the server's guard, not a quota clients
/// will feel.
const MAX_SLOTS: usize = 16;

/// The rows one `session/list` page carries. The store's listing is
/// already sorted; the page is a client-sized slice of it.
pub(crate) const LIST_PAGE: usize = 100;

/// One page of the store's listing, newest first, under the `session`
/// request's filters. `cwd` keeps only rows stamped with that exact
/// workspace root (paths compare as written: the same writer filled
/// both sides), and rows a driver never stamped cannot answer a cwd
/// filter, so they drop out of one; without a filter they list. The
/// cursor resumes after a previous page, the key being the last row's
/// `saved_at:id`; the next cursor rides when at least one row follows
/// the page, so an exhausted listing never sends the client back.
pub(crate) fn paginate_rows(
    rows: Vec<rhema_session_store::Meta>,
    cwd: Option<&std::path::Path>,
    cursor: Option<&str>,
) -> (Vec<rhema_session_store::Meta>, Option<String>) {
    paginate(rows, cwd, cursor, LIST_PAGE)
}

/// [`paginate_rows`] with the page size in hand, the test seam: the
/// wire tests drive pages without a 100-row store.
pub(crate) fn paginate(
    rows: Vec<rhema_session_store::Meta>,
    cwd: Option<&std::path::Path>,
    cursor: Option<&str>,
    page_size: usize,
) -> (Vec<rhema_session_store::Meta>, Option<String>) {
    // The cursor is the last row the previous page carried. Rows sort
    // by (saved_at desc, id asc), so the resume point is the first row
    // strictly past it in that order.
    let mut rows = rows
        .into_iter()
        .filter(|row| cursor.is_none_or(|cursor| row_key(row).as_str() < cursor))
        .filter(|row| match cwd {
            Some(cwd) => row.cwd.as_deref() == Some(cwd),
            None => true,
        });
    let page: Vec<_> = (&mut rows).take(page_size).collect();
    let next_cursor = if rows.next().is_some() {
        page.last().map(row_key)
    } else {
        None
    };
    (page, next_cursor)
}
/// A prompt that arrived while the session's turn ran, waiting for
/// the agent to come home. The responder rides along: the queue
/// answers it when its turn ends, in arrival order.
pub(crate) struct QueuedPrompt {
    pub(crate) prompt: String,
    pub(crate) automatic: Option<AutomaticPrompt>,
    pub(crate) images: Vec<rhema_core::Image>,
    /// Whether plain text may interrupt this prompt's generation.
    /// Commands and automatic job/subagent turns clear it.
    pub(crate) steerable: bool,
    /// v1 answers when the turn ends; v2 answered on acceptance, so
    /// there is nothing left to settle.
    pub(crate) responder: Option<Responder<PromptResponse>>,
}

/// The prompts one session may hold waiting for its turn. Real
/// type-ahead is a sentence or two; the cap is the guard, not a quota.
const MAX_QUEUED: usize = 8;

/// Text prompts waiting to interrupt the active generation. The TUI
/// bounds this channel separately from its finishing-race queue; ACP
/// falls back to the ordinary prompt queue when this one is full.
const STEER_QUEUE_CAP: usize = 64;

pub(crate) type SteerSender = tokio::sync::mpsc::Sender<QueuedPrompt>;
pub(crate) type SteerReceiver = tokio::sync::mpsc::Receiver<QueuedPrompt>;

/// The prompt that starts its turn now: the agent out of the slot,
/// its memory, and the prompt whole.
pub(crate) struct RunRoute {
    pub(crate) agent: HostAgent,
    pub(crate) automatic: Option<AutomaticPrompt>,
    pub(crate) memory: Arc<Mutex<AlwaysMemory>>,
    pub(crate) responder: Option<Responder<PromptResponse>>,
    pub(crate) prompt: String,
    pub(crate) images: Vec<rhema_core::Image>,
    /// Installed before the route returns, so an immediate cancel cannot
    /// fall between acceptance and the prompt task starting.
    pub(crate) cancelled: watch::Receiver<bool>,
    /// v2 text prompts sent here interrupt the active generation. The
    /// receiver stays with the whole prompt chain, including the gap
    /// between two turns, so a finishing-race submit is not lost.
    pub(crate) steered: SteerReceiver,
}

/// The next step in a prompt chain, decided under the session lock.
pub(crate) enum ChainNext {
    Prompt(Box<QueuedPrompt>, watch::Receiver<bool>),
    Idle,
}

/// What [`App::route_prompt`] did with a prompt.
pub(crate) enum Route {
    /// The session's agent, out for this prompt to run now; the
    /// prompt rides back to the caller whole, ready for its turn.
    Run(Box<RunRoute>),
    /// Parked behind a running turn; the chain answers it later.
    Parked,
    /// Accepted onto the running chain's steering channel. The active
    /// generation drops and this prompt runs next without an Idle edge.
    Steered,
}

/// One live session: the agent between turns, the cancel sender of the
/// turn in flight, the prompts waiting for it, and the `always`
/// answers the session has collected.
pub(crate) struct SessionSlot {
    /// The provider kind the session rides on, a config catalog name,
    /// or `"mock"` under the mock feature. A model switch may
    /// change it; the provider moves with it.
    pub(crate) kind: &'static str,
    /// The normalized instance namespace the model picker advertises.
    pub(crate) namespace: String,
    /// The provider the agent's turns run on; a model switch that names
    /// another kind replaces it.
    pub(crate) provider: Arc<dyn ModelProvider>,
    /// Gone while a turn runs; the prompt task puts it back after.
    pub(crate) agent: Option<HostAgent>,
    /// True from routing a chain's first prompt until that chain ends.
    /// The agent comes home between queued turns, but the chain does not.
    pub(crate) chain_active: bool,
    /// The last moment this slot served a request. Eviction reads it:
    /// the oldest idle slot goes when the map passes its cap.
    pub(crate) last_used: std::time::Instant,
    /// The model the agent runs on. A `session/set_config_option` that
    /// names a different model rebuilds the agent over the session's
    /// history; the slot's `model` is the current value the picker shows.
    pub(crate) model: String,
    /// The workspace root the agent's tools are scoped to; a model
    /// change rebuilds the agent over the same history and root.
    pub(crate) workspace: std::path::PathBuf,
    /// The catalog rows the model picker offers, every logged-in
    /// provider's, fetched once per `session/new`/`session/load`. A
    /// model switch re-renders the select from these rows without
    /// re-fetching.
    pub(crate) catalog_rows: Vec<backend::CatalogRow>,
    /// The reasoning effort the session runs on; a `thinking` switch
    /// (config option or command) rebuilds the agent over the same
    /// history and model.
    pub(crate) thinking: ThinkingEffort,
    /// The current model's context window and prices, read from its
    /// catalog card; the usage updates and the turn meter price by
    /// them. `None` when the card does not say.
    pub(crate) context_size: Option<u64>,
    pub(crate) pricing: Option<rhema_provider::Pricing>,
    /// The meter the session's turns record into: cumulative tokens
    /// and cost, alive across turns and model switches.
    pub(crate) meter: Arc<Mutex<crate::sink::SessionMeter>>,
    /// The live transcript mirror, kept beside the slot so commit-hook
    /// saves can stamp accounting while the agent is checked out.
    pub(crate) transcript: Option<Arc<Mutex<rhema_transcript::Transcript>>>,
    /// The session's title: the first prompt's first line, or the
    /// title a restored session already carries. Sent once as a
    /// `SessionInfoUpdate` and then kept, so every save volunteers it
    /// and every later connection lists it; `titled` marks the send.
    pub(crate) title: Option<String>,
    pub(crate) titled: bool,
    /// The watch sender the prompt task listens to; `None` when idle.
    pub(crate) cancel: Option<watch::Sender<bool>>,
    /// The v2 steering sender paired with the chain's receiver.
    pub(crate) steer: Option<SteerSender>,
    /// Whether the generation currently checked out accepts user steering.
    pub(crate) steerable: bool,
    /// Serializes command dispatch with cancellation. A command either
    /// finishes before cancel takes this lock or sees the cancelled flag.
    pub(crate) dispatch: Arc<Mutex<()>>,
    /// The done flag of the turn's commit-hook save still in flight,
    /// if the cancel caught one: the blocking task flips it after its
    /// write, and a cancelled turn watches it before its own settle
    /// write. Without the wait, a turn dropped mid-commit lets the
    /// stale snapshot (the turn still running) land after the settled
    /// one and win the file.
    pub(crate) inflight_save: Option<watch::Receiver<bool>>,
    /// Prompts that arrived mid-turn, oldest first, each answered
    /// when its turn ends. Empty between turns.
    pub(crate) queued: std::collections::VecDeque<QueuedPrompt>,
    /// Shared with the session's approval hooks.
    pub(crate) memory: Arc<Mutex<AlwaysMemory>>,
}

/// Clears the chain marker when a prompt task returns or unwinds. The
/// agent is home between queued turns, but new prompts must keep parking
/// until the whole chain has ended.
pub(crate) struct ChainRestore {
    pub(crate) app: Arc<App>,
    pub(crate) id: Arc<str>,
    /// False after the prompt loop atomically found an empty queue and
    /// marked the chain idle itself. A late guard drop must not clear a
    /// newer chain that started in the meantime.
    pub(crate) armed: bool,
}

impl Drop for ChainRestore {
    fn drop(&mut self) {
        if self.armed {
            // A commit hook owns a blocking clone write even after its
            // turn future unwinds. Do not reopen the slot until that
            // older snapshot has landed; a newer turn must never save
            // first and then be overwritten by it.
            self.app.wait_inflight_save_blocking(&self.id);
            self.app.end_chain(&self.id);
        }
    }
}

/// The connection-wide state every handler closes over.
/// Puts a turn's agent back in its slot however the task ends. The
/// outcome arms take the agent and restore it themselves; a panic
/// unwinding past them is what the drop covers, without it, a slot
/// whose agent never came home serves no further prompt.
pub(crate) struct SlotRestore {
    pub(crate) app: Arc<App>,
    pub(crate) id: Arc<str>,
    pub(crate) agent: Option<HostAgent>,
}

impl Drop for SlotRestore {
    fn drop(&mut self) {
        if let Some(mut agent) = self.agent.take() {
            rhema_core::close_orphaned_calls(&mut agent.session_mut().history);
            self.app.put_agent(&self.id, agent);
        }
    }
}

/// A display card waiting for its drain-time history position.
#[derive(Debug, Clone)]
struct PendingCard {
    notice: AutomaticNotice,
    id: Option<String>,
}

impl PendingCard {
    fn at(self, after: usize) -> AutomaticCard {
        AutomaticCard {
            notice: self.notice,
            id: self.id,
            after,
        }
    }
}

/// The host-side runtime one ACP session owns. Keeping the wirings beside
/// the monitor gives both the same lifetime and keeps local sessions'
/// tag files and image staging directories separate.
struct SessionRuntime {
    jobs: Option<Arc<JobsHandle>>,
    subagents: Mutex<Option<SubagentHandle>>,
    cards: Mutex<Vec<PendingCard>>,
    unsaved_cards: Mutex<Vec<AutomaticCard>>,
    /// Recovered model lines whose display card is already durable.
    pending_notifications: Mutex<Vec<PendingCard>>,
    /// The last history length seen while the agent was checked out.
    history_len: std::sync::atomic::AtomicUsize,
    /// Serializes clone checkpoints with final and idle saves.
    write_lock: Mutex<()>,
    /// The last drained driver state, retained until a file write lands.
    checkpoint: Mutex<serde_json::Value>,
    checkpoint_dirty: AtomicBool,
    monitor_running: AtomicBool,
    jobs_wiring: Option<Arc<rhema_bash::jobs::Wiring>>,
    vision_wiring: Option<Arc<rhema_bash::vision::Wiring>>,
}

impl SessionRuntime {
    fn new(session_id: &str) -> Self {
        let wiring = rhema_runtime_kit::shared::wire_local_with(session_id, |message| {
            eprintln!("rhema-acp: warning: {message}");
        });
        let jobs = if wiring.jobs.is_some() {
            JobsHandle::spawn(session_id.to_owned())
        } else {
            None
        };
        Self {
            jobs: jobs.map(Arc::new),
            subagents: Mutex::new(None),
            cards: Mutex::new(Vec::new()),
            unsaved_cards: Mutex::new(Vec::new()),
            pending_notifications: Mutex::new(Vec::new()),
            history_len: std::sync::atomic::AtomicUsize::new(0),
            write_lock: Mutex::new(()),
            checkpoint: Mutex::new(serde_json::Value::Null),
            checkpoint_dirty: AtomicBool::new(false),
            monitor_running: AtomicBool::new(false),
            jobs_wiring: wiring.jobs,
            vision_wiring: wiring.vision,
        }
    }

    /// A finish still waiting for its card or model notification pins
    /// the session slot until the monitor delivers it. Eviction also
    /// retains the runtime itself so a later producer cannot lose a feed.
    fn has_undelivered(&self) -> bool {
        if !self
            .pending_notifications
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
        {
            return true;
        }
        if !self
            .cards
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
        {
            return true;
        }
        if self
            .jobs
            .as_deref()
            .is_some_and(JobsHandle::has_undelivered)
        {
            return true;
        }
        self.subagents
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(SubagentHandle::has_undelivered)
    }

    /// Queues a recovered model line once, without queueing its display card.
    fn queue_notification(&self, card: PendingCard) {
        let mut pending = self
            .pending_notifications
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !pending
            .iter()
            .any(|queued| queued.id == card.id && queued.notice == card.notice)
        {
            pending.push(card);
        }
    }

    /// Cancel retires model lines but leaves finish cards for display and save.
    fn drain_notifications(&self) {
        self.pending_notifications
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        let subagents = self
            .subagents
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(handle) = subagents.as_ref() {
            let _ = handle.take_notifications();
        }
        if let Some(jobs) = self.jobs.as_deref() {
            let _ = jobs.take_notifications();
        }
    }

    /// Bookkeeping that a write can drain even when no card is pending.
    fn needs_save(&self) -> bool {
        self.checkpoint_dirty.load(Ordering::Acquire)
            || !self
                .unsaved_cards
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_empty()
            || self
                .jobs
                .as_deref()
                .is_some_and(JobsHandle::has_bookkeeping)
            || self
                .subagents
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
                .is_some_and(SubagentHandle::has_bookkeeping)
    }
}

/// Overlays the listing facts without discarding the driver's other
/// state. Submission records and the saved environment report live in
/// the same object, so replacing it would erase durable work on every
/// turn or model switch.
fn merge_driver_state(current: &serde_json::Value, facts: serde_json::Value) -> serde_json::Value {
    let mut merged = current.as_object().cloned().unwrap_or_default();
    if let serde_json::Value::Object(facts) = facts {
        merged.extend(facts);
    }
    serde_json::Value::Object(merged)
}

/// The listing and model facts one slot volunteers into driver state.
fn slot_facts(slot: &SessionSlot) -> serde_json::Value {
    serde_json::json!({
        "cwd": slot.workspace.to_string_lossy(),
        "title": slot.title,
        "kind": slot.kind,
        "instance": slot.namespace,
        "model": slot.model,
    })
}

/// The live accounting a save stamps while the agent is checked out.
type AccountingMirror = (
    Arc<Mutex<crate::sink::SessionMeter>>,
    Option<Arc<Mutex<rhema_transcript::Transcript>>>,
    Vec<backend::CatalogRow>,
);

/// Drains delegate spend into the session meter. Each entry prices by
/// its own model card unless the provider supplied a bill. Delegate usage
/// adds to cumulative totals but never replaces the parent's context gauge.
fn account_subagent_spend(
    runtime: Option<&SessionRuntime>,
    meter: &Arc<Mutex<crate::sink::SessionMeter>>,
    rows: &[backend::CatalogRow],
) {
    let Some(runtime) = runtime else {
        return;
    };
    let handle = runtime
        .subagents
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let Some(handle) = handle else {
        return;
    };
    let spend = handle.take_spend();
    if spend.is_empty() {
        return;
    }
    let mut meter = meter.lock().unwrap_or_else(PoisonError::into_inner);
    for (model, usage) in spend {
        let pricing = rows
            .iter()
            .find(|row| row.card.id == model)
            .and_then(|row| row.card.pricing);
        meter.record_delegate(&usage, pricing.as_ref());
    }
}

/// Stamps the live meter and transcript into a checkpoint without
/// replacing accounting a resumed session already carried.
fn stamp_accounting(
    session: &mut Session,
    meter: &Arc<Mutex<crate::sink::SessionMeter>>,
    transcript: Option<&Arc<Mutex<rhema_transcript::Transcript>>>,
    runtime: Option<&SessionRuntime>,
    rows: &[backend::CatalogRow],
) {
    account_subagent_spend(runtime, meter, rows);
    let previous = rhema_runtime_kit::accounting::from_session(session).unwrap_or_default();
    let (cost, last_turn, cumulative) = {
        let meter = meter.lock().unwrap_or_else(PoisonError::into_inner);
        (meter.cost_usd, meter.last_usage(), meter.cumulative())
    };
    let live_stats = transcript
        .map(|mirror| {
            mirror
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .stats()
        })
        .filter(|stats| {
            *stats != rhema_transcript::TranscriptStats::default() || previous.transcript.is_none()
        });
    let live_sections = transcript.map(|mirror| {
        mirror
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .saved_sections()
    });
    let stats = rhema_runtime_kit::accounting::UsageStats {
        transcript: live_stats.or(previous.transcript),
        transcript_sections: live_sections
            .filter(|sections| !sections.is_empty())
            .or(previous.transcript_sections),
        last_turn: last_turn.or(previous.last_turn),
        cumulative: (cumulative != rhema_runtime_kit::accounting::CumulativeUsage::default()
            || previous.cumulative.is_some())
        .then_some(cumulative),
    };
    session.cost_usd = session.cost_usd.max(cost);
    session.usage_stats = serde_json::to_value(stats).unwrap_or_default();
}

/// The version of the live-work object carried by session/status.
const LIVE_STATUS_VERSION: u64 = 1;

/// Milliseconds fit the wire without wrapping on any practical uptime.
fn live_age_ms(age: std::time::Duration) -> u64 {
    u64::try_from(age.as_millis()).unwrap_or(u64::MAX)
}

/// Builds the versioned live-work metadata from the same registries the
/// terminal's pinned status rows read. Optional figures are null when the
/// catalog or provider cannot supply them.
fn live_status_meta(
    jobs: Vec<rhema_runtime_kit::jobs::JobEntry>,
    subagents: Vec<rhema_subagents::JobStatus>,
    catalog: &[backend::CatalogRow],
) -> Meta {
    let jobs: Vec<serde_json::Value> = jobs
        .into_iter()
        .map(|entry| {
            serde_json::json!({
                "id": entry.row.id,
                "runKey": entry.row.run_key,
                "command": entry.row.command,
                "status": entry.row.status,
                "ageMs": live_age_ms(entry.age),
            })
        })
        .collect();
    let subagents: Vec<serde_json::Value> = subagents
        .into_iter()
        .map(|subagent| {
            let card = subagent.model.as_deref().and_then(|model| {
                catalog
                    .iter()
                    .find(|row| row.card.id == model)
                    .map(|row| &row.card)
            });
            let context_tokens = subagent
                .context
                .map(|usage| u64::from(usage.input_tokens) + u64::from(usage.output_tokens));
            let context_window = card.and_then(|card| card.input_token_limit);
            let cost_usd = subagent.spent.and_then(|spent| {
                spent.cost_usd.or_else(|| {
                    let pricing = card?.pricing?;
                    Some(pricing.cost(
                        u64::from(spent.input_tokens),
                        u64::from(spent.output_tokens),
                        u64::from(spent.cached_input_tokens),
                    ))
                })
            });
            serde_json::json!({
                "id": subagent.id,
                "name": subagent.name,
                "phase": subagent.phase,
                "ageMs": live_age_ms(subagent.started_at.elapsed()),
                "contextTokens": context_tokens,
                "contextWindow": context_window,
                "costUsd": cost_usd,
            })
        })
        .collect();
    Meta::from_iter([(
        "rs.rhema/live_status".to_owned(),
        serde_json::json!({
            "version": LIVE_STATUS_VERSION,
            "subagents": subagents,
            "jobs": jobs,
        }),
    )])
}

/// One monitor tick's output: cards are detected whether or not a turn
/// runs; only an idle session takes the lines that become its next prompt.
pub(crate) struct AutomaticPoll {
    pub(crate) cards: Vec<AutomaticNotice>,
    /// The prompt is routed in the same critical section that drained
    /// the feeds. No client prompt or eviction can slip between them.
    pub(crate) route: Option<Route>,
    /// Subagent lifecycle events drained this tick: starts (child
    /// spawned) and settles (child finished). The ledger submission
    /// already happened inside `poll_automatic`; these are for the
    /// monitor to announce as `SubagentUpdate` / `session_message`.
    pub(crate) subagent_events: Vec<SubagentLifecycleEvent>,
}

/// One subagent lifecycle transition drained from the registry.
pub(crate) enum SubagentLifecycleEvent {
    /// A child session spawned: announce it with `SubagentUpdate`
    /// (state=running) and send its launch prompt as `session_message`.
    Started {
        child: rhema_session_store::SessionId,
        def: String,
        prompt: String,
    },
    /// A child session settled: update its `SubagentUpdate` state.
    Settled {
        child: rhema_session_store::SessionId,
        outcome: rhema_submissions::Outcome,
    },
}

pub(crate) struct App {
    options: AcpOptions,
    /// The profile resolved once at startup: credentials, model, thinking.
    effective: rhema_config::Profile,
    /// The secret store the profile's `secret_ref`s resolve through;
    /// `None` when no home resolves, leaving the literal tier.
    secrets: Option<std::sync::Arc<dyn rhema_config::secrets::SecretStore>>,
    /// The rendered base prompt from the user's SYSTEM.md, when present.
    base_system: Option<String>,
    /// The settings' subagent concurrency cap, when they carry one.
    subagent_jobs: Option<usize>,
    /// Skill folder names the persisted settings switch off.
    skills_disabled: std::collections::BTreeSet<String>,
    /// The local MCP store and the global settings its mutes persist into.
    pub(crate) mcp: Mutex<McpState>,
    /// The home that supplied the settings, MCP files, and user prompt.
    pub(crate) home: Option<rhema_config::Home>,
    /// Whether this connection's client accepts v1 notice updates. V2
    /// notices need no capability negotiation.
    notices: AtomicBool,
    /// Whether this connection's client declared the JetBrains AIR
    /// namespace in its initialize `clientCapabilities._meta`. AIR
    /// clients get `_meta.jetbrains.air` extension data alongside the
    /// standard ACP fields; every other client gets only the standard
    /// fields and the `rs.rhema/*` keys.
    air_client: AtomicBool,
    /// Whether this connection's client advertised the `subagents`
    /// capability in `clientCapabilities`. When true, subagent child
    /// sessions are announced via `SubagentUpdate` and their traffic
    /// is routed under the child's session id.
    subagents: AtomicBool,
    /// The native saved-session root (`~/.cache/rhema/sessions`), where
    /// TUI and ACP sessions share workspace-scoped buckets. `None` when
    /// no cache dir exists (turns still run; only `session/load` across
    /// restarts is lost).
    pub(crate) base: Option<std::path::PathBuf>,
    /// The old flat ACP store (`~/.cache/rhema/acp-sessions`), read as
    /// legacy when the native root has no matching session. An explicit
    /// [`AcpOptions::session_dir`] keeps its own flat files readable
    /// too, so an old isolated store still opens.
    legacy: Option<std::path::PathBuf>,
    sessions: Mutex<HashMap<String, SessionSlot>>,
    /// The monitor and local shell state for each live session.
    runtimes: Mutex<HashMap<String, Arc<SessionRuntime>>>,
    /// The placed vision kit this connection owns; dropping the app
    /// removes its init directory.
    kits: rhema_bash::placement::Registry,
    next_id: AtomicU64,
}

impl App {
    /// The config in force: the test override when one is injected,
    /// the stored file otherwise.
    #[cfg(feature = "mock")]
    pub(crate) fn load_config(
        options: &AcpOptions,
    ) -> Result<rhema_config::SettingsDocument, rhema_config::ConfigError> {
        if let Some(config) = &options.config {
            return Ok(rhema_config::SettingsDocument {
                settings: config.clone(),
                rest: serde_json::Map::new(),
            });
        }
        match &options.home {
            Some(home) => rhema_config::SettingsDocument::load_from(&home.config_file()),
            None => rhema_config::SettingsDocument::load(),
        }
    }

    #[cfg(not(feature = "mock"))]
    pub(crate) fn load_config(
        _options: &AcpOptions,
    ) -> Result<rhema_config::SettingsDocument, rhema_config::ConfigError> {
        // The whole document loads: the file carries the terminal's
        // look and feel beside the section served here.
        rhema_config::SettingsDocument::load()
    }

    pub(crate) fn new(options: AcpOptions) -> Self {
        let document = match Self::load_config(&options) {
            Ok(document) => document,
            Err(err) => {
                eprintln!("rhema-acp: warning: ignoring unreadable rhema config: {err}");
                rhema_config::SettingsDocument::default()
            }
        };
        let config = document.settings.clone();
        #[cfg(feature = "mock")]
        let home = options
            .home
            .clone()
            .or_else(|| rhema_config::Home::discover().ok());
        #[cfg(not(feature = "mock"))]
        let home = rhema_config::Home::discover().ok();
        let secrets = home.as_ref().map(|home| home.secret_store());
        // The same one-way keyring import the TUI and headless runs
        // use. An injected config or scripted provider is a test, not a
        // startup: never touch the machine's keyring there.
        #[cfg(feature = "mock")]
        let injected = options.config.is_some() || options.mock_replies.is_some();
        #[cfg(not(feature = "mock"))]
        let injected = false;
        if !injected && let (Some(home), Some(secrets)) = (&home, &secrets) {
            let imported = config.import_legacy_secrets(
                &rhema_config::secrets::KeyringSecretReader::for_home(home),
                secrets.as_ref(),
            );
            if imported > 0 {
                eprintln!(
                    "rhema-acp: copied {imported} key(s) from the OS keyring into the encrypted store"
                );
            }
        }
        let effective = config.effective(options.profile.as_deref());
        let base_system = home
            .as_ref()
            .map(|home| home.system_prompt())
            .and_then(|path| std::fs::read_to_string(path).ok());
        let base = options
            .session_dir
            .clone()
            .or_else(|| home.as_ref().map(|home| home.cache.join("sessions")))
            .or_else(|| native_base_dir().ok());
        let legacy = if options.session_dir.is_some() {
            base.clone()
        } else {
            home.as_ref()
                .map(|home| home.cache.join("acp-sessions"))
                .or_else(|| legacy_base_dir().ok())
        };
        let mcp = McpState::local(home.as_ref(), document);
        Self {
            options,
            effective,
            secrets,
            subagent_jobs: config.subagent_jobs,
            skills_disabled: config.skills_disabled,
            mcp: Mutex::new(mcp),
            home,
            notices: AtomicBool::new(false),
            air_client: AtomicBool::new(false),
            subagents: AtomicBool::new(false),
            base_system,
            base,
            legacy,
            sessions: Mutex::new(HashMap::new()),
            runtimes: Mutex::new(HashMap::new()),
            kits: rhema_bash::placement::Registry::new(),
            next_id: AtomicU64::new(0),
        }
    }

    /// The backend the startup options and stored config resolve to;
    /// `None` is `auth_required` to the client. Under the `mock`
    /// feature, a scripted provider replaces resolution entirely.
    pub(crate) fn backend(&self) -> Option<backend::Resolved> {
        #[cfg(feature = "mock")]
        if let Some(replies) = &self.options.mock_replies {
            return Some(backend::Resolved {
                kind: "mock",
                namespace: "mock".to_owned(),
                provider: Arc::new(rhema_core::MockProvider::new(replies.iter().cloned())),
                model: self
                    .options
                    .model
                    .clone()
                    .unwrap_or_else(|| "mock".to_owned()),
            });
        }
        // A configuration problem (nothing configured, an unknown
        // stored spelling) is reported on stderr, the one channel left
        //, and reads to the client as `None`: `auth_required`, the
        // honest answer for a session that cannot start either way.
        match backend::resolve(
            &self.effective,
            self.options.provider.as_deref(),
            self.options.model.as_deref(),
            self.options.llama_url.as_deref(),
            self.secrets.as_ref(),
        ) {
            Ok(resolved) => resolved,
            Err(err) => {
                eprintln!("rhema-acp: {err}");
                None
            }
        }
    }

    /// The catalog rows the session's model picker offers: every
    /// provider the profile holds credentials for (the same set the
    /// TUI's `/model` picker offers). A scripted provider under the
    /// `mock` feature stands in for the backend, so the scripted model
    /// alone is the row; a mock build facing a real provider still
    /// fetches the real rows.
    pub(crate) async fn catalog(&self) -> Vec<backend::CatalogRow> {
        #[cfg(feature = "mock")]
        {
            // The mock row only stands when a scripted provider is
            // actually configured; a real backend that resolved beside
            // it is not ours to fake a catalog for — it still lists
            // itself, or the picker and the models pane go blind.
            if self.options.mock_replies.as_ref().is_some() {
                let model = self
                    .options
                    .model
                    .clone()
                    .unwrap_or_else(|| "mock".to_owned());
                return vec![backend::CatalogRow {
                    provider: "mock",
                    namespace: "mock".to_owned(),
                    card: rhema_provider::ModelCard {
                        id: model.clone(),
                        display_name: model,
                        description: String::new(),
                        // A fake-but-plausible window and rate
                        // card, so the usage updates and the cost
                        // math have something to ride on in tests.
                        input_token_limit: Some(200_000),
                        output_token_limit: None,
                        supports_vision: None,
                        supports_chat: true,
                        pricing: Some(rhema_provider::Pricing {
                            input_per_mtok: 1.0,
                            output_per_mtok: 3.0,
                            cached_input_per_mtok: None,
                        }),
                        family: None,
                        release_date: None,
                        reasoning_levels: Vec::new(),
                    },
                }];
            }
        }
        backend::catalog(
            &self.effective,
            self.options.llama_url.as_deref(),
            self.secrets.as_ref(),
        )
        .await
    }

    /// The submission kinds this build links: the built-in turn kind.
    /// An extension that lands here registers its own.
    pub(crate) fn kinds(&self) -> rhema_submissions::Kinds {
        rhema_submissions::Kinds::new().with(Arc::new(rhema_submissions::turn::Turn))
    }

    /// The submission kinds one session can reconcile at load. Creating
    /// the runtime here starts its job subscription before recovery, so
    /// a finished record can re-enter the same feed as a live finish.
    pub(crate) fn kinds_for(
        &self,
        id: &str,
        workspace: &std::path::Path,
    ) -> rhema_submissions::Kinds {
        let mut kinds = self.kinds();
        if let Some(base) = &self.base
            && let Ok(parent) = rhema_session_store::SessionId::new(id)
        {
            let store: Arc<dyn rhema_session_store::SessionStore> =
                Arc::new(rhema_session_store_file::FileStore::scoped(base, workspace));
            kinds = kinds.with(Arc::new(rhema_subagents::SubagentKind::new(store, parent)));
        }
        let runtime = self.runtime_for(id);
        if let Some(jobs) = runtime.jobs.as_deref()
            && !jobs.is_remote()
        {
            kinds = kinds.with(Arc::new(rhema_bash::jobs::kind::JobKind::at(
                jobs.tag(),
                std::path::PathBuf::from(rhema_bash::jobs::BACKEND),
                workspace.to_path_buf(),
            )));
        }
        kinds
    }

    pub(crate) fn thinking(&self) -> ThinkingEffort {
        self.options
            .thinking
            .unwrap_or_else(|| self.effective.thinking_effort())
    }

    /// The agent config one session runs on. `reasoning_levels` is the
    /// running model's advertised list, [`Self::reasoning_levels`] over
    /// the session's catalog: the agent clamps `thinking` onto it, so a
    /// level the model does not speak never reaches the wire. An empty
    /// list leaves the choice as made (unknown, not "none").
    pub(crate) fn agent_config(
        &self,
        provider: Arc<dyn ModelProvider>,
        thinking: ThinkingEffort,
        reasoning_levels: Vec<ThinkingEffort>,
        model: &str,
        workspace: &std::path::Path,
        session_id: &str,
    ) -> HostAgentConfig {
        let mut config = HostAgentConfig {
            max_turn_steps: self
                .options
                .max_steps
                .unwrap_or(HostAgentConfig::DEFAULT_MAX_TURN_STEPS),
            thinking,
            reasoning_levels,
            base_system: self.base_system.clone(),
            // The prompt handler installs the session's real hook with
            // `set_approval` before each turn; until one runs, deny.
            ..HostAgentConfig::new(provider, model, workspace, rhema_host_agent::DenyAll)
        };
        // The client's session id is the conversation's stable key: it
        // survives config switches and a `session/load` across
        // restarts, so a resumed conversation keeps its sticky bucket.
        config.session_id = Some(session_id.to_owned());
        config.subagent_jobs = self.subagent_jobs;
        config.disabled_skills = self.skills_disabled.clone();
        let runtime = self.runtime_for(session_id);
        // The session's shell kits, placed together: one placement
        // writes the one init file `BASH_ENV` names, so jobs and vision
        // ride the same shell preamble. The prompt sections land after,
        // each from its own wiring.
        let mut kits = Vec::new();
        let mut jobs_section = None;
        let mut vision_section = None;
        if let Some(wiring) = runtime.jobs_wiring.as_ref() {
            let vars = wiring
                .shell_env
                .iter()
                .filter(|(name, _)| name.as_str() != "BASH_ENV")
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect();
            kits.push(
                rhema_bash::runtime::Kit::new(
                    rhema_bash::runtime::Feature::Jobs,
                    Vec::new(),
                    rhema_bash::runtime::Needs::MACRO,
                )
                .with_shell(rhema_bash::jobs::shell())
                .with_vars(vars),
            );
            jobs_section = Some(wiring.section.to_owned());
        }
        if let Some(wiring) = runtime.vision_wiring.as_ref() {
            let vars = wiring
                .shell_env
                .iter()
                .filter(|(name, _)| name.as_str() != "BASH_ENV")
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect();
            kits.push(
                rhema_bash::runtime::Kit::new(
                    rhema_bash::runtime::Feature::Vision,
                    Vec::new(),
                    rhema_bash::runtime::Needs::SHELL_STATE,
                )
                .with_shell(
                    rhema_bash::runtime::Shell::new(
                        rhema_bash::vision::NAME,
                        rhema_bash::vision::SHELL_BODY,
                    )
                    .expect("the vision macro is valid shell"),
                )
                .with_vars(vars),
            );
            vision_section = Some(wiring.section.to_owned());
        }
        let host_calls = rhema_host_calls::wire(
            session_id,
            &self.effective,
            self.secrets.as_deref(),
            rhema_host_calls::Route::Local,
        );
        host_calls.keep(&self.kits);
        kits.extend(host_calls.kits());
        let search_section = host_calls
            .search
            .as_ref()
            .map(|wiring| wiring.section.to_owned());
        let decision_section = host_calls
            .decision
            .as_ref()
            .map(|wiring| wiring.section.to_owned());
        if !kits.is_empty() {
            let inherited = std::env::var_os("BASH_ENV");
            if let Some(placed) = self.kits.place(&kits, inherited.as_deref()) {
                config.shell_env = placed.env.clone();
                config.jobs = jobs_section;
                config.vision = vision_section;
                config.websearch = search_section;
                config.decision = decision_section;
            }
        }
        let mcp = self.mcp.lock().unwrap_or_else(PoisonError::into_inner);
        config.shell_env.extend(mcp.store.env.clone());
        config.mcp = mcp.store.prompt.clone();
        drop(mcp);
        // The environment probe and the user's preferences, the same
        // prompt sections the TUI stamps: what machine the model is
        // on, and who it is on the machine for.
        let harness = concat!("rhema ", env!("CARGO_PKG_VERSION"));
        let host = rhema_host_agent::host_environment(workspace, model, harness);
        config.environment = Some(host.report);
        config.user_preferences = self
            .home
            .as_ref()
            .and_then(|home| std::fs::read_to_string(home.config.join("USER.md")).ok())
            .filter(|text| !text.trim().is_empty());
        // The subagent tool: cross-provider namespaces resolve through
        // the same instance answers the session's own backend did.
        config.subagent_model = self.effective.subagent_model.clone();
        config.subagent_providers = Some(subagent_providers(
            &self.effective,
            self.secrets.clone(),
            self.options.llama_url.as_deref(),
        ));
        let previous = runtime
            .subagents
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let (mut config, subagents) = match previous {
            Some(previous) => rhema_subagents::wire::rewire(config, &previous),
            None => rhema_subagents::wire(config),
        };
        if let Some(base) = &self.base
            && let Ok(parent) = rhema_session_store::SessionId::new(session_id)
        {
            let store: Arc<dyn rhema_session_store::SessionStore> =
                Arc::new(rhema_session_store_file::FileStore::scoped(base, workspace));
            subagents.attach_store(store, parent);
        }
        *runtime
            .subagents
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(subagents);
        config.steering = match (config.steering.take(), runtime.jobs.as_ref()) {
            (Some(subagents), Some(jobs)) => {
                Some(Arc::new(rhema_host_agent::SteeringChain::new(vec![
                    subagents,
                    jobs.steering(),
                ])))
            }
            (steering, None) => steering,
            (None, Some(jobs)) => Some(jobs.steering()),
        };
        config
    }

    /// The card of the model a session runs on, from its catalog rows.
    pub(crate) fn card_for<'a>(
        rows: &'a [backend::CatalogRow],
        namespace: &str,
        model: &str,
    ) -> Option<&'a rhema_provider::ModelCard> {
        rows.iter()
            .find(|row| row.namespace == namespace && row.card.id == model)
            .map(|row| &row.card)
    }

    /// The reasoning levels the model advertises, from the session's
    /// rows: the same lookup [`Self::card_for`] makes. Empty is
    /// unknown, not "none reasoning".
    pub(crate) fn reasoning_levels(
        rows: &[backend::CatalogRow],
        namespace: &str,
        model: &str,
    ) -> Vec<ThinkingEffort> {
        Self::card_for(rows, namespace, model)
            .map(|card| card.reasoning_levels.clone())
            .unwrap_or_default()
    }

    /// The current model's window and prices, from the session's rows.
    pub(crate) fn card_facts(
        rows: &[backend::CatalogRow],
        namespace: &str,
        model: &str,
    ) -> (Option<u64>, Option<rhema_provider::Pricing>) {
        match Self::card_for(rows, namespace, model) {
            Some(card) => (card.input_token_limit, card.pricing),
            None => (None, None),
        }
    }

    /// Both selects a session carries, current values first rendered:
    /// the model it runs on and the effort it thinks with.
    pub(crate) fn config_selects(
        &self,
        namespace: &str,
        model: &str,
        thinking: ThinkingEffort,
        rows: &[backend::CatalogRow],
    ) -> Vec<SessionConfigOption> {
        let mut selects = self.model_select(namespace, model, rows);
        // The select shows the level the request will carry, not the raw
        // stored one: a `medium` on a model advertising only
        // low/high/max reads and rebuilds as `high`.
        selects.push(
            self.thinking_select(thinking.nearest(&Self::reasoning_levels(rows, namespace, model))),
        );
        selects
    }

    /// The `Thinking` select: the session's current effort and the
    /// levels a client can pick, each naming its tradeoff. `Default`
    /// is not exposed: a session stored at default reads as `Medium`,
    /// the level an unset one resolves to. Display names are
    /// capitalized; the wire ids stay lowercase.
    pub(crate) fn thinking_select(&self, current: ThinkingEffort) -> SessionConfigOption {
        let choices = [
            (
                ThinkingEffort::Minimal,
                "Minimal thinking effort, the fastest answers.",
            ),
            (
                ThinkingEffort::Low,
                "Low thinking effort, faster answers, smaller problems.",
            ),
            (ThinkingEffort::Medium, "Default. Adapted for most."),
            (
                ThinkingEffort::High,
                "High thinking effort, slower answers, bigger problems.",
            ),
            (
                ThinkingEffort::Max,
                "Max thinking effort, the slowest answers, the hardest problems.",
            ),
        ];
        let air = self.air_client();
        let options: Vec<SessionConfigSelectOption> = choices
            .iter()
            .map(|(effort, description)| {
                let mut opt = SessionConfigSelectOption::new(effort_id(*effort), effort_name(*effort))
                    .description(*description);
                if air {
                    // AIR clients get a recommendedValue hint on the
                    // medium option, matching the AIR convention.
                    if *effort == ThinkingEffort::Medium {
                        let mut meta = Meta::new();
                        merge_air_meta(&mut meta, air_recommended_value_meta("medium"));
                        opt = opt.meta(Some(meta));
                    }
                }
                opt
            })
            .collect();
        SessionConfigOption::select("thinking", "Thinking", effort_id(exposed(current)), options)
            .category(Some(SessionConfigOptionCategory::ThoughtLevel))
    }

    /// The `Model` select one session carries: the model it runs on is
    /// the current value, `<instance>/<model>`, and every catalog row is
    /// a choice, led by the current model when the catalog does not
    /// list it (a `--model` override, or its provider's slice failed to
    /// fetch). Each choice's description carries its provider and the
    /// card's facts, the same line the TUI's picker renders, so the
    /// client can show pricing and context window beside the name.
    pub(crate) fn model_select(
        &self,
        namespace: &str,
        model: &str,
        rows: &[backend::CatalogRow],
    ) -> Vec<SessionConfigOption> {
        let air = self.air_client();
        let current = format!("{namespace}/{model}");
        let mut options = Vec::with_capacity(rows.len() + 1);
        let current_row = rows
            .iter()
            .find(|row| row.namespace == namespace && row.card.id == model);
        let current_card = current_row.map(|row| &row.card);

        // Build the meta for the current model option: rhema card facts
        // plus AIR reasoningEfforts when the client is AIR.
        let current_meta = current_card.and_then(|card| {
            let mut meta = card_meta(card).unwrap_or_default();
            if air
                && let Some(air_meta) = air_reasoning_efforts_meta(card)
            {
                merge_air_meta(&mut meta, air_meta);
            }
            if meta.is_empty() { None } else { Some(meta) }
        });

        options.push(
            SessionConfigSelectOption::new(
                current.clone(),
                current_card
                    .map(option_name)
                    .unwrap_or_else(|| model.to_owned()),
            )
            .description(match current_row {
                Some(row) => card_description(row.provider, &row.card),
                None => namespace.to_owned(),
            })
            .meta(current_meta),
        );
        for row in rows {
            let value = row.qualified();
            if value == current {
                continue;
            }
            let mut meta = card_meta(&row.card).unwrap_or_default();
            if air
                && let Some(air_meta) = air_reasoning_efforts_meta(&row.card)
            {
                merge_air_meta(&mut meta, air_meta);
            }
            let meta = if meta.is_empty() { None } else { Some(meta) };
            options.push(
                SessionConfigSelectOption::new(value, option_name(&row.card))
                    .description(card_description(row.provider, &row.card))
                    .meta(meta),
            );
        }
        vec![
            SessionConfigOption::select("model", "Model", current, options)
                .category(Some(SessionConfigOptionCategory::Model)),
        ]
    }

    /// A fresh, unique, file-safe session id.
    pub(crate) fn fresh_id(&self) -> String {
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|since| since.as_millis())
            .unwrap_or(0);
        let n = self.next_id.fetch_add(1, Ordering::Relaxed);
        format!("rhema-{millis:016x}-{n:03}")
    }

    fn runtime(&self, session_id: &str) -> Option<Arc<SessionRuntime>> {
        self.runtimes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(session_id)
            .cloned()
    }

    pub(crate) fn has_runtime(&self, session_id: &str) -> bool {
        self.runtimes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(session_id)
    }

    /// A side-effect-free snapshot of this session's working jobs and
    /// subagents. Saved sessions and sessions without a runtime answer an
    /// empty snapshot; status never creates or resumes one.
    pub(crate) fn live_status_meta(&self, session_id: &str) -> Meta {
        let empty = || live_status_meta(Vec::new(), Vec::new(), &[]);
        let Some(runtime) = self.runtime(session_id) else {
            return empty();
        };
        let (catalog, subagents) = {
            let sessions = self.lock();
            let Some(slot) = sessions.get(session_id) else {
                return empty();
            };
            let subagents = runtime
                .subagents
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            (slot.catalog_rows.clone(), subagents)
        };
        let jobs = runtime
            .jobs
            .as_deref()
            .map(JobsHandle::entries)
            .unwrap_or_default();
        let subagents = subagents
            .as_ref()
            .map(SubagentHandle::status)
            .unwrap_or_default();
        live_status_meta(jobs, subagents, &catalog)
    }

    pub(crate) fn note_history_len(&self, session_id: &str, len: usize) {
        if let Some(runtime) = self.runtime(session_id) {
            runtime.history_len.store(len, Ordering::Release);
        }
    }

    fn dispatch_lock(&self, session_id: &str) -> Option<Arc<Mutex<()>>> {
        self.lock()
            .get(session_id)
            .map(|slot| Arc::clone(&slot.dispatch))
    }

    /// Runs command dispatch only if this prompt's cancel generation is live.
    /// Cancel takes the same lock before flipping the flag, so the check and
    /// dispatch have a definite order.
    pub(crate) fn dispatch_if_active<T>(
        &self,
        session_id: &str,
        cancelled: &watch::Receiver<bool>,
        dispatch: impl FnOnce() -> T,
    ) -> Option<T> {
        let lock = self.dispatch_lock(session_id)?;
        let _guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
        if *cancelled.borrow() {
            None
        } else {
            Some(dispatch())
        }
    }

    /// Returns the one runtime for `session_id`, creating it on first use.
    fn runtime_busy(&self, session_id: &str) -> bool {
        let runtime = self
            .runtimes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(session_id)
            .cloned();
        let Some(runtime) = runtime else {
            return false;
        };
        if runtime.jobs.as_deref().is_some_and(|jobs| {
            jobs.entries()
                .iter()
                .any(|entry| entry.row.status.starts_with("running"))
        }) {
            return true;
        }
        if runtime
            .subagents
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(|subagents| !subagents.status().is_empty())
        {
            return true;
        }
        runtime.has_undelivered()
    }

    fn runtime_for(&self, session_id: &str) -> Arc<SessionRuntime> {
        let mut runtimes = self.runtimes.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(runtime) = runtimes.get(session_id) {
            return runtime.clone();
        }
        let runtime = Arc::new(SessionRuntime::new(session_id));
        runtimes.insert(session_id.to_owned(), runtime.clone());
        runtime
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, HashMap<String, SessionSlot>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the agent out for a turn; `None` when the session is
    /// unknown or already running one.
    pub(crate) fn take_agent(&self, id: &str) -> Option<(HostAgent, Arc<Mutex<AlwaysMemory>>)> {
        let mut sessions = self.lock();
        let slot = sessions.get_mut(id)?;
        let agent = slot.agent.take()?;
        self.note_history_len(id, agent.session().history.len());
        slot.last_used = std::time::Instant::now();
        Some((agent, slot.memory.clone()))
    }

    /// Drops idle slots past [`MAX_SLOTS`], least recently used
    /// first, never one whose turn is in flight (its agent is checked
    /// out, its cancel armed). A session dropped here is not lost: any
    /// session that ran a turn was persisted at the turn's end, and
    /// `session/load` rebuilds the slot from disk. The map is a
    /// server's whole working set; without this, one long-lived
    /// connection holds every session's agent forever. The runtime stays
    /// after its slot leaves: an independent producer can queue a finish
    /// after the liveness check, and the retained feed must not lose it.
    pub(crate) fn evict_idle(&self) {
        let mut sessions = self.lock();
        while sessions.len() > MAX_SLOTS {
            let oldest = sessions
                .iter()
                .filter(|(_, slot)| {
                    slot.agent.is_some() && !slot.chain_active && slot.cancel.is_none()
                })
                .filter(|(id, _)| !self.runtime_busy(id))
                .min_by_key(|(_, slot)| slot.last_used)
                .map(|(id, _)| id.clone());
            let Some(oldest) = oldest else {
                // Every slot is mid-turn; try again at the next install.
                return;
            };
            let runtime = self
                .runtimes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&oldest)
                .cloned();
            let needs_flush = runtime.as_ref().is_some_and(|runtime| runtime.needs_save());
            if needs_flush {
                let runtime = runtime.expect("the flush check found a runtime");
                let result = {
                    let slot = sessions
                        .get_mut(&oldest)
                        .expect("the eviction candidate exists");
                    let accounting = (
                        slot.meter.clone(),
                        slot.transcript.clone(),
                        slot.catalog_rows.clone(),
                    );
                    let facts = slot_facts(slot);
                    let workspace = slot.workspace.clone();
                    let agent = slot.agent.as_mut().expect("eviction requires a home agent");
                    self.write_session(
                        &oldest,
                        agent.session_mut(),
                        Some(runtime),
                        Some(accounting),
                        Some(facts),
                        Some(workspace),
                    )
                };
                if let Err(err) = result {
                    // Keep the slot and its retained checkpoint. A later
                    // install or monitor tick retries instead of dropping
                    // the only copy of an undrained finish or submission.
                    eprintln!(
                        "rhema-acp: warning: session {oldest} was not saved before eviction: {err}"
                    );
                    return;
                }
            }
            sessions.remove(&oldest);
        }
    }

    /// Routes a v1 prompt. V1 keeps its original park-and-answer
    /// contract; v2 opts into steering through [`Self::route_prompt_v2`].
    pub(crate) fn route_prompt(
        &self,
        id: &str,
        prompt: String,
        images: Vec<rhema_core::Image>,
        responder: Option<Responder<PromptResponse>>,
    ) -> Result<Route, Error> {
        self.route_prompt_inner(id, prompt, images, responder, false, false)
    }

    /// Routes a v2 prompt. Plain text can interrupt an active user
    /// generation when no earlier prompt is parked. Commands, images,
    /// and text behind them keep their arrival order on the ordinary
    /// queue. `command` also marks the new generation as not steerable
    /// while it runs.
    pub(crate) fn route_prompt_v2(
        &self,
        id: &str,
        prompt: String,
        images: Vec<rhema_core::Image>,
        command: bool,
    ) -> Result<Route, Error> {
        let allow_steer = !command && images.is_empty();
        self.route_prompt_inner(id, prompt, images, None, allow_steer, !command)
    }

    /// The route, agent take, cancel installation, and steering send
    /// share one lock. That makes the finishing race explicit: either
    /// the chain receives the prompt before it marks itself idle, or a
    /// later route starts a fresh chain.
    fn route_prompt_inner(
        &self,
        id: &str,
        prompt: String,
        images: Vec<rhema_core::Image>,
        responder: Option<Responder<PromptResponse>>,
        allow_steer: bool,
        steerable: bool,
    ) -> Result<Route, Error> {
        let mut sessions = self.lock();
        let Some(slot) = sessions.get_mut(id) else {
            return Err(Error::invalid_request()
                .data("unknown session, or a turn is already running for it"));
        };
        slot.last_used = std::time::Instant::now();
        if !slot.chain_active
            && let Some(agent) = slot.agent.take()
        {
            self.note_history_len(id, agent.session().history.len());
            slot.chain_active = true;
            let (cancel, cancelled) = watch::channel(false);
            let (steer, steered) = tokio::sync::mpsc::channel(STEER_QUEUE_CAP);
            slot.cancel = Some(cancel);
            slot.steer = Some(steer);
            slot.steerable = steerable;
            return Ok(Route::Run(Box::new(RunRoute {
                agent,
                automatic: None,
                memory: slot.memory.clone(),
                responder,
                prompt,
                images,
                cancelled,
                steered,
            })));
        }
        let mut queued = QueuedPrompt {
            prompt,
            automatic: None,
            images,
            responder,
            steerable,
        };
        let cancelled = slot
            .cancel
            .as_ref()
            .is_some_and(|cancel| *cancel.subscribe().borrow());
        // A prompt submitted after cancel joins the ordinary queue. The
        // old chain discards only steering buffered before that cancel,
        // then gives this prompt a fresh cancel generation.
        if allow_steer
            && slot.steerable
            && slot.queued.is_empty()
            && !cancelled
            && queued.images.is_empty()
            && let Some(steer) = slot.steer.as_ref()
        {
            match steer.try_send(queued) {
                Ok(()) => return Ok(Route::Steered),
                Err(tokio::sync::mpsc::error::TrySendError::Full(returned)) => {
                    queued = returned;
                }
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                    return Err(Error::invalid_request().data(format!(
                        "session {id} is finishing its turn; send the prompt again"
                    )));
                }
            }
        }
        if slot.queued.len() >= MAX_QUEUED {
            return Err(Error::invalid_request().data(format!(
                "session {id} already holds {MAX_QUEUED} prompts; wait for one to finish"
            )));
        }
        slot.queued.push_back(queued);
        Ok(Route::Parked)
    }

    /// Pops the next parked prompt, or marks the chain idle when the
    /// queue is empty. Routing takes the same lock, so no prompt can slip
    /// between an empty check and the idle marker.
    pub(crate) fn next_in_chain(&self, id: &str) -> Option<ChainNext> {
        let mut sessions = self.lock();
        let slot = sessions.get_mut(id)?;
        Some(Self::next_locked(slot))
    }

    /// V2's chain also drains text that raced the previous generation's
    /// completion. The drain and the next/idle decision share the route
    /// lock, so a sender cannot land between an empty check and Idle.
    /// Cancellation discards buffered steering instead of running it.
    pub(crate) fn next_in_chain_v2(
        &self,
        id: &str,
        steered: &mut SteerReceiver,
    ) -> Option<ChainNext> {
        let mut sessions = self.lock();
        let slot = sessions.get_mut(id)?;
        let cancelled = slot
            .cancel
            .as_ref()
            .is_some_and(|cancel| *cancel.subscribe().borrow());
        // Accepted work is drained without the new-arrival cap. These
        // prompts already have acceptance responses; leaving one in the
        // receiver could drop it when the chain closes.
        let mut buffered = Vec::new();
        while let Ok(queued) = steered.try_recv() {
            // V2 answered on acceptance, so a steered prompt has no
            // responder left to settle when cancel drops it. Post-cancel
            // prompts never enter this channel; routing parks them.
            if !cancelled {
                buffered.push(queued);
            }
        }
        // Steering requires the ordinary queue to be empty at arrival.
        // Every prompt parked since then is therefore newer than all the
        // buffered steering work, even when this finish won the race.
        for queued in buffered.into_iter().rev() {
            slot.queued.push_front(queued);
        }
        Some(Self::next_locked(slot))
    }

    fn next_locked(slot: &mut SessionSlot) -> ChainNext {
        if let Some(queued) = slot.queued.pop_front() {
            slot.steerable = queued.steerable;
            // The old turn's sender may already be cancelled. Install
            // this prompt's receiver before it leaves the queue so a
            // cancel in the between-turn gap cannot be lost.
            let (cancel, cancelled) = watch::channel(false);
            slot.cancel = Some(cancel);
            return ChainNext::Prompt(Box::new(queued), cancelled);
        }
        slot.chain_active = false;
        slot.cancel = None;
        slot.steer = None;
        slot.steerable = false;
        ChainNext::Idle
    }

    /// Parks the done flag of the commit-hook save that just
    /// spawned, replacing the previous commit's, long since done.
    pub(crate) fn set_inflight_save(&self, id: &str, done: Option<watch::Receiver<bool>>) {
        if let Some(slot) = self.lock().get_mut(id) {
            slot.inflight_save = done;
        }
    }

    /// Waits out the turn's in-flight commit-hook save. A cancel
    /// drops the turn future wherever it stood, mid-commit included:
    /// the blocking write outlives the drop, and the caller's own
    /// save must land after it, or the older snapshot overwrites the
    /// newer one on disk. A sender that died with its task ends the
    /// wait: that save writes nothing further.
    pub(crate) async fn wait_inflight_save(&self, id: &str) {
        let mut done = self
            .lock()
            .get_mut(id)
            .and_then(|slot| slot.inflight_save.take());
        let Some(done) = done.as_mut() else {
            return;
        };
        while !*done.borrow_and_update() {
            if done.changed().await.is_err() {
                return;
            }
        }
    }

    /// Blocking twin used only by unwind cleanup. The write itself is
    /// already on a blocking task; waiting here keeps its older clone
    /// from landing after the next turn's save. A dropped sender means
    /// the write task ended without another value to wait for.
    fn wait_inflight_save_blocking(&self, id: &str) {
        let done = self
            .lock()
            .get_mut(id)
            .and_then(|slot| slot.inflight_save.take());
        let Some(mut done) = done else {
            return;
        };
        loop {
            if *done.borrow_and_update() || done.has_changed().is_err() {
                return;
            }
            std::thread::yield_now();
        }
    }

    /// Fires the cancel flag of the session's running turn, answers
    /// every prompt parked behind it, and retires pending feed-backed
    /// automatic notifications. Display cards remain for replay. A
    /// client's stop is a stop, not a stop-then-run-the-rest; cancellation
    /// is idempotent by protocol.
    pub(crate) fn cancel(&self, id: &str) {
        let runtime = self.runtime(id);
        let dispatch = self.dispatch_lock(id);
        let _dispatch = dispatch
            .as_ref()
            .map(|lock| lock.lock().unwrap_or_else(PoisonError::into_inner));
        let parked: Vec<QueuedPrompt> = {
            let mut sessions = self.lock();
            let Some(slot) = sessions.get_mut(id) else {
                if let Some(runtime) = runtime.as_ref() {
                    runtime.drain_notifications();
                }
                return;
            };
            // Signalling and draining are one transition. Otherwise a
            // dequeue can install the next receiver between them and
            // escape both the old turn's signal and the queue drain.
            if let Some(cancel) = &slot.cancel {
                let _ = cancel.send(true);
            }
            let parked = slot.queued.drain(..).collect();
            if let Some(runtime) = runtime.as_ref() {
                runtime.drain_notifications();
            }
            parked
        };
        for queued in parked {
            if let Some(responder) = queued.responder {
                let _ = responder.respond(prompt_response(StopReason::Cancelled, self, id));
            }
        }
    }

    /// Puts the agent back after one turn. The chain marker and cancel
    /// sender stay until the prompt chain itself ends.
    pub(crate) fn put_agent(&self, id: &str, agent: HostAgent) {
        let history_len = agent.session().history.len();
        let mut sessions = self.lock();
        if let Some(slot) = sessions.get_mut(id) {
            slot.agent = Some(agent);
            self.note_history_len(id, history_len);
        }
    }

    fn end_chain(&self, id: &str) {
        let parked = {
            let mut sessions = self.lock();
            let Some(slot) = sessions.get_mut(id) else {
                return;
            };
            slot.chain_active = false;
            slot.cancel = None;
            slot.steer = None;
            slot.steerable = false;
            // This cleanup runs only when a chain unwinds. Its parked
            // prompts have no task left to run them, so cancel them
            // instead of letting a later chain execute them out of order.
            slot.queued.drain(..).collect::<Vec<_>>()
        };
        for queued in parked {
            if let Some(responder) = queued.responder {
                let _ = responder.respond(prompt_response(StopReason::Cancelled, self, id));
            }
        }
        // A finish polled just after the turn's final save must not
        // wait for another prompt to become durable.
        self.flush_automatic(id);
    }

    /// Swaps the session's model and, when the choice names another
    /// instance, the provider with it. The agent is rebuilt over the
    /// session's existing history. Returns both selects with their new
    /// current values. An unknown session or a turn in flight is
    /// `invalid_request`; a bad choice or missing credentials is
    /// `invalid_params` naming the fix.
    pub(crate) fn switch_model(
        &self,
        id: &str,
        value: &str,
    ) -> Result<Vec<SessionConfigOption>, Error> {
        // The swap runs under the lock; the selects are built once it
        // is released, since `model_select` borrows `self` again.
        let (namespace, model, thinking, rows) = {
            let mut sessions = self.lock();
            let slot = sessions.get_mut(id).ok_or_else(|| {
                Error::invalid_request()
                    .data("unknown session, or a turn is already running for it")
            })?;
            let (namespace, model) = backend::split_switch(value, &slot.namespace)
                .map_err(|message| Error::invalid_params().data(message))?;
            let resolved = match namespace {
                Some(namespace) => backend::resolve_qualified(
                    namespace,
                    model,
                    &self.effective,
                    self.options.llama_url.as_deref(),
                    self.secrets.as_ref(),
                )
                .map_err(|message| Error::invalid_params().data(message))?
                .ok_or_else(|| {
                    Error::invalid_params().data(format!(
                        "no usable credentials for {namespace}; log in once with the \
                         rhema TUI or set its API key"
                    ))
                })?,
                None => backend::Resolved {
                    kind: slot.kind,
                    namespace: slot.namespace.clone(),
                    provider: slot.provider.clone(),
                    model,
                },
            };
            let kind = resolved.kind;
            let namespace = resolved.namespace;
            let provider = resolved.provider;
            let model = resolved.model;
            let previous_agent = slot.agent.as_ref().ok_or_else(|| {
                Error::invalid_request()
                    .data("unknown session, or a turn is already running for it")
            })?;
            let mut session = previous_agent.session().clone();
            stamp_accounting(
                &mut session,
                &slot.meter,
                previous_agent.transcript_mirror().as_ref(),
                self.runtimes
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get(id)
                    .map(Arc::as_ref),
                &slot.catalog_rows,
            );
            let mut agent = HostAgent::from_session(
                self.agent_config(
                    provider.clone(),
                    slot.thinking,
                    Self::reasoning_levels(&slot.catalog_rows, &namespace, &model),
                    &model,
                    &slot.workspace,
                    id,
                ),
                session,
            )
            .map_err(|err| Error::internal_error().data(err.to_string()))?;
            slot.kind = kind;
            slot.namespace = namespace.clone();
            slot.provider = provider;
            slot.model = model.clone();
            // Stamp from the slot already in hand: `stamp_driver_state`
            // locks again, and this block holds the lock.
            let saved_accounting = rhema_runtime_kit::accounting::from_session(agent.session());
            rhema_runtime_kit::accounting::restore(&mut agent, saved_accounting.as_ref());
            let facts = serde_json::json!({
                "cwd": slot.workspace.to_string_lossy(),
                "title": slot.title,
                "kind": slot.kind,
                "instance": slot.namespace,
                "model": slot.model,
            });
            agent.session_mut().driver_state =
                merge_driver_state(&agent.session().driver_state, facts);
            slot.transcript = agent.transcript_mirror();
            slot.agent = Some(agent);
            let rows = slot.catalog_rows.clone();
            let (context_size, pricing) = Self::card_facts(&rows, &namespace, &model);
            slot.context_size = context_size;
            slot.pricing = pricing;
            let thinking = slot.thinking;
            (namespace, model, thinking, rows)
        };
        Ok(self.config_selects(&namespace, &model, thinking, &rows))
    }

    /// Swaps the session's reasoning effort: the agent is rebuilt over
    /// the session's existing history and current model, so only the
    /// thinking changes. Returns the effort that took, for callers
    /// that echo it, beside the selects, as a model switch returns
    /// them: the parse happened once, here.
    pub(crate) fn switch_thinking(
        &self,
        id: &str,
        value: &str,
    ) -> Result<(ThinkingEffort, Vec<SessionConfigOption>), Error> {
        let effort = effort_of(value).ok_or_else(|| {
            Error::invalid_params().data(format!(
                "thinking expects minimal, low, medium, high, or max; got {value:?}"
            ))
        })?;
        // The swap runs under the lock, as a model switch does.
        let (namespace, model, rows, effort) = {
            let mut sessions = self.lock();
            let slot = sessions.get_mut(id).ok_or_else(|| {
                Error::invalid_request()
                    .data("unknown session, or a turn is already running for it")
            })?;
            let previous_agent = slot.agent.as_ref().ok_or_else(|| {
                Error::invalid_request()
                    .data("unknown session, or a turn is already running for it")
            })?;
            let mut session = previous_agent.session().clone();
            stamp_accounting(
                &mut session,
                &slot.meter,
                previous_agent.transcript_mirror().as_ref(),
                self.runtimes
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get(id)
                    .map(Arc::as_ref),
                &slot.catalog_rows,
            );
            // The model's card is the authority on what it speaks: a
            // level outside its list moves to the nearest one it does
            // (`medium` -> `high` on a low/high/max model), so the slot,
            // the echoed answer, and the request all read one level.
            let levels = Self::reasoning_levels(&slot.catalog_rows, &slot.namespace, &slot.model);
            let effort = effort.nearest(&levels);
            let mut agent = HostAgent::from_session(
                self.agent_config(
                    slot.provider.clone(),
                    effort,
                    levels,
                    &slot.model,
                    &slot.workspace,
                    id,
                ),
                session,
            )
            .map_err(|err| Error::internal_error().data(err.to_string()))?;
            let saved_accounting = rhema_runtime_kit::accounting::from_session(agent.session());
            rhema_runtime_kit::accounting::restore(&mut agent, saved_accounting.as_ref());
            slot.thinking = effort;
            slot.transcript = agent.transcript_mirror();
            slot.agent = Some(agent);
            (
                slot.namespace.clone(),
                slot.model.clone(),
                slot.catalog_rows.clone(),
                effort,
            )
        };
        Ok((
            effort,
            self.config_selects(&namespace, &model, effort, &rows),
        ))
    }

    /// The commands a prompt's first line can name. A client lists
    /// them from this update; the same names route in `session/prompt`.
    pub(crate) fn available_commands(&self) -> AvailableCommandsUpdate {
        AvailableCommandsUpdate::new(
            Self::command_specs()
                .into_iter()
                .map(spec_command)
                .collect(),
        )
    }

    /// The session's commands, protocol-neutral: each serve path maps
    /// these into its schema's `AvailableCommand`.
    pub(crate) fn command_specs() -> Vec<CommandSpec> {
        vec![
            CommandSpec::new(
                "thinking",
                "Switch the reasoning effort this session thinks with",
                "minimal, low, medium, high, or max",
            ),
            CommandSpec::new(
                "model",
                "Switch the model this session runs on",
                "instance/model, as the model picker lists them",
            ),
        ]
    }

    /// Runs a prompt whose first line names one of the session's
    /// commands: the effort or model switch happens in place (no model
    /// call, no history entry), the answer streams as the turn's
    /// message, and the selects ride along so pickers re-render.
    /// `None` when the name is not one of ours, the prompt then runs
    /// as a normal turn.
    pub(crate) fn command(
        &self,
        id: &str,
        name: &str,
        args: &str,
    ) -> Result<Option<CommandAnswer>, Error> {
        match name {
            "thinking" => Ok(Some(self.thinking_command(id, args)?)),
            "model" => Ok(Some(self.model_command(id, args)?)),
            _ => Ok(None),
        }
    }

    /// `/thinking`: no argument names the current effort, an argument
    /// switches it; a bad argument answers with the valid ones.
    pub(crate) fn thinking_command(&self, id: &str, args: &str) -> Result<CommandAnswer, Error> {
        if args.is_empty() {
            let (thinking, selects) = {
                let sessions = self.lock();
                let slot = sessions.get(id).ok_or_else(|| {
                    Error::invalid_request()
                        .data("unknown session, or a turn is already running for it")
                })?;
                let selects = self.config_selects(
                    &slot.namespace,
                    &slot.model,
                    slot.thinking,
                    &slot.catalog_rows,
                );
                (slot.thinking, selects)
            };
            return Ok(CommandAnswer {
                message: format!(
                    "reasoning effort is {}, pass one of minimal, low, medium, high, max to switch",
                    effort_id(exposed(thinking))
                ),
                selects,
            });
        }
        match self.switch_thinking(id, args) {
            Ok((effort, selects)) => Ok(CommandAnswer {
                message: format!("reasoning effort set to {}", effort_id(exposed(effort))),
                selects,
            }),
            // A switch that cannot run (a turn in flight, an unknown
            // session) answers as an error; a bad argument answers in
            // band with the valid ones.
            Err(err) => Ok(CommandAnswer {
                message: format!("{err}"),
                selects: Vec::new(),
            }),
        }
    }

    /// `/model`: no argument names the current model and every choice
    /// the picker offers, an argument switches to it; a bad argument
    /// answers with the failure the switch names.
    pub(crate) fn model_command(&self, id: &str, args: &str) -> Result<CommandAnswer, Error> {
        if args.is_empty() {
            let (namespace, model, rows, selects) = {
                let sessions = self.lock();
                let slot = sessions.get(id).ok_or_else(|| {
                    Error::invalid_request()
                        .data("unknown session, or a turn is already running for it")
                })?;
                let selects = self.config_selects(
                    &slot.namespace,
                    &slot.model,
                    slot.thinking,
                    &slot.catalog_rows,
                );
                (
                    slot.namespace.clone(),
                    slot.model.clone(),
                    slot.catalog_rows.clone(),
                    selects,
                )
            };
            let mut choices: Vec<String> = rows.iter().map(|row| row.qualified()).collect();
            let current = format!("{namespace}/{model}");
            choices.retain(|choice| *choice != current);
            choices.insert(0, current);
            return Ok(CommandAnswer {
                message: format!(
                    "model is {}, pass one of: {}",
                    choices[0],
                    choices.join(", ")
                ),
                selects,
            });
        }
        match self.switch_model(id, args) {
            Ok(selects) => {
                let current = selects
                    .iter()
                    .find(|option| option.id.0.as_ref() == "model")
                    .and_then(|option| match &option.kind {
                        agent_client_protocol::v1::schema::SessionConfigKind::Select(select) => {
                            Some(select.current_value.0.as_ref())
                        }
                        _ => None,
                    })
                    .unwrap_or(args);
                Ok(CommandAnswer {
                    message: format!("model switched to {current}"),
                    selects,
                })
            }
            Err(err) => Ok(CommandAnswer {
                message: format!("{err}"),
                selects: Vec::new(),
            }),
        }
    }

    /// Remembers the title the session's first prompt earns: its first
    /// non-empty line, kept to a client-friendly width. Later prompts
    /// leave the title alone.
    pub(crate) fn remember_title(&self, id: &str, prompt: &str) {
        let mut sessions = self.lock();
        if let Some(slot) = sessions.get_mut(id)
            && slot.title.is_none()
        {
            slot.title = title_of(prompt);
        }
    }

    /// Reports the session's activity: the title (the first activity
    /// only) and the last-activity timestamp, for clients that list
    /// sessions. The title stays in the slot: the turn stamp writes it
    /// into the saved record, so the next connection lists it.
    pub(crate) fn note_activity(&self, id: &str, cx: &ConnectionTo<Client>) {
        let update = {
            let mut sessions = self.lock();
            let Some(slot) = sessions.get_mut(id) else {
                return;
            };
            let mut info = SessionInfoUpdate::new().updated_at(rfc3339_now());
            if let Some(title) = slot.title.clone()
                && !slot.titled
            {
                info = info.title(title);
                slot.titled = true;
            }
            SessionUpdate::SessionInfoUpdate(info)
        };
        let _ = cx.send_notification(SessionNotification::new(SessionId::new(id), update));
    }

    /// Recovered work re-enters the live feeds after a load. Done work
    /// becomes an automatic prompt; interrupted and failed subagents are
    /// cards only, matching the TUI's decision not to steer with them.
    pub(crate) fn announce_changes(
        &self,
        id: &str,
        workspace: &std::path::Path,
        session: &Session,
        changes: &[rhema_submissions::Change],
    ) {
        let Some(runtime) = self.runtime(id) else {
            return;
        };
        let Ok(snapshot) = rhema_submissions::snapshot(session) else {
            return;
        };
        let logged = stored_automatic_cards(session).unwrap_or_default();
        let already_logged = |kind: &str, source_id: &str, text: &str| {
            logged.iter().any(|card| {
                card.kind == kind
                    && match card.id.as_deref() {
                        Some(logged_id) => logged_id == source_id,
                        None => card.text == text,
                    }
            })
        };
        let subagents = runtime
            .subagents
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        for change in changes {
            let rhema_submissions::Change::Recovered { id, kind, to } = change else {
                continue;
            };
            let Some(record) = snapshot.get(id) else {
                continue;
            };
            match kind.as_str() {
                "job" if *to == rhema_submissions::Status::Done => {
                    let Ok(payload) = serde_json::from_value::<rhema_bash::jobs::kind::Payload>(
                        record.payload.clone(),
                    ) else {
                        continue;
                    };
                    let rows = rhema_bash::jobs::rows_for(
                        std::path::Path::new(rhema_bash::jobs::BACKEND),
                        workspace,
                        &payload.tag,
                    )
                    .unwrap_or_default();
                    let row = rows.iter().find(|row| row.id == payload.id);
                    let command = row.map_or(payload.command.clone(), |row| row.command.clone());
                    let exit_code = row.and_then(|row| row.exit_code);
                    let line =
                        rhema_runtime_kit::jobs::announcement(&payload.id, &command, exit_code);
                    let notice = AutomaticNotice {
                        kind: AutomaticKind::Job,
                        text: line.clone(),
                    };
                    if already_logged("job", &payload.id, &line) {
                        runtime.queue_notification(PendingCard {
                            notice,
                            id: Some(payload.id),
                        });
                    } else if let Some(jobs) = runtime.jobs.as_deref() {
                        jobs.note_finished(rhema_runtime_kit::jobs::JobFinished {
                            id: payload.id,
                            line,
                            command,
                            exit_code,
                        });
                    } else {
                        runtime
                            .cards
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push(PendingCard {
                                notice: notice.clone(),
                                id: Some(payload.id.clone()),
                            });
                        runtime.queue_notification(PendingCard {
                            notice,
                            id: Some(payload.id),
                        });
                    }
                }
                "subagent" => {
                    let Ok(payload) =
                        serde_json::from_value::<rhema_subagents::Payload>(record.payload.clone())
                    else {
                        continue;
                    };
                    let child = payload.child.to_string();
                    let line = match to {
                        rhema_submissions::Status::Done => {
                            format!("Subagent {} ({child}) has finished.", payload.def)
                        }
                        rhema_submissions::Status::Failed => {
                            format!(
                                "subagent {} ({child}) failed; it is not started again",
                                payload.def
                            )
                        }
                        _ => format!(
                            "subagent {} ({child}) is interrupted; it is not started, and a later request can resume it",
                            payload.def
                        ),
                    };
                    let notice = AutomaticNotice {
                        kind: AutomaticKind::Subagent,
                        text: line.clone(),
                    };
                    let done = *to == rhema_submissions::Status::Done;
                    if already_logged("subagent", &child, &line) {
                        if done {
                            runtime.queue_notification(PendingCard {
                                notice,
                                id: Some(child),
                            });
                        }
                    } else if done && let Some(handle) = subagents.as_ref() {
                        handle.note_finished(rhema_subagents::JobFinished {
                            id: child,
                            name: payload.def,
                            line,
                        });
                    } else {
                        runtime
                            .cards
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push(PendingCard {
                                notice: notice.clone(),
                                id: Some(child.clone()),
                            });
                        if done {
                            runtime.queue_notification(PendingCard {
                                notice,
                                id: Some(child),
                            });
                        }
                    }
                }
                _ => {}
            }
        }
    }

    pub(crate) fn set_notices(&self, enabled: bool) {
        self.notices.store(enabled, Ordering::Relaxed);
    }

    pub(crate) fn notices(&self) -> bool {
        self.notices.load(Ordering::Relaxed)
    }

    pub(crate) fn set_air_client(&self, enabled: bool) {
        self.air_client.store(enabled, Ordering::Relaxed);
    }

    pub(crate) fn air_client(&self) -> bool {
        self.air_client.load(Ordering::Relaxed)
    }

    pub(crate) fn set_subagents(&self, enabled: bool) {
        self.subagents.store(enabled, Ordering::Relaxed);
    }

    pub(crate) fn subagents(&self) -> bool {
        self.subagents.load(Ordering::Relaxed)
    }

    /// Claims the one monitor task a session runtime may have.
    pub(crate) fn claim_monitor(&self, id: &str) -> bool {
        self.runtime_for(id)
            .monitor_running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// Drains finish cards and, only while the session is idle, the
    /// notification lines that become one automatic prompt. Subagents
    /// stay ahead of jobs, as they are in the TUI's steering chain.
    pub(crate) fn poll_automatic(&self, id: &str) -> Option<AutomaticPoll> {
        let runtime = self.runtime(id)?;
        // Eviction, deletion, client routing, and this drain all use the
        // session lock. In particular, do not consume a feed and only
        // afterwards discover that the slot was evicted or that another
        // prompt took the idle route.
        let mut sessions = self.lock();
        let slot = sessions.get_mut(id)?;
        let promptable =
            slot.agent.is_some() && !slot.chain_active && slot.queued.len() < MAX_QUEUED;
        let after = slot.agent.as_ref().map_or_else(
            || runtime.history_len.load(Ordering::Acquire),
            |agent| agent.session().history.len(),
        );
        runtime.history_len.store(after, Ordering::Release);
        let subagents = runtime
            .subagents
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let mut cards: Vec<AutomaticCard> =
            std::mem::take(&mut *runtime.cards.lock().unwrap_or_else(PoisonError::into_inner))
                .into_iter()
                .map(|card| card.at(after))
                .collect();
        let mut lines = Vec::new();
        let mut subagent_events: Vec<SubagentLifecycleEvent> = Vec::new();
        if let Some(handle) = subagents.as_ref() {
            cards.extend(
                handle
                    .take_finished()
                    .into_iter()
                    .map(|finished| AutomaticCard {
                        notice: AutomaticNotice {
                            kind: AutomaticKind::Subagent,
                            text: finished.line,
                        },
                        id: Some(finished.id),
                        after,
                    }),
            );
            if promptable {
                lines.extend(
                    handle
                        .take_notifications()
                        .into_iter()
                        .map(|text| AutomaticNotice {
                            kind: AutomaticKind::Subagent,
                            text,
                        }),
                );
            }
            // Drain subagent lifecycle events for SubagentUpdate
            // announcements. Only when the agent is home: the ledger
            // submission needs `agent.session_mut()`, and a destructive
            // read while the agent is checked out would lose the events.
            if let Some(agent) = slot.agent.as_mut() {
                for start in handle.take_starts() {
                    let payload = serde_json::to_value(rhema_subagents::Payload {
                        child: start.child.clone(),
                        def: start.def.clone(),
                        prompt: start.prompt.clone(),
                        model: start.model.clone(),
                    })
                    .unwrap_or(serde_json::Value::Null);
                    let at = rhema_submissions::now();
                    if let Ok(record) = rhema_submissions::submit(
                        agent.session_mut(),
                        rhema_subagents::kind::kind(),
                        payload,
                        at,
                    ) {
                        let _ = rhema_submissions::start(
                            agent.session_mut(),
                            &record.id,
                            at,
                            None,
                        );
                    }
                    subagent_events.push(SubagentLifecycleEvent::Started {
                        child: start.child,
                        def: start.def,
                        prompt: start.prompt,
                    });
                }
                let settled = handle.take_settled();
                if !settled.is_empty() {
                    let running: Vec<(
                        rhema_submissions::SubmissionId,
                        rhema_session_store::SessionId,
                    )> = rhema_submissions::snapshot(agent.session())
                        .map(|snapshot| {
                            snapshot
                                .iter()
                                .filter(|record| {
                                    record.kind.as_str() == rhema_subagents::kind::NAME
                                        && record.status == rhema_submissions::Status::Running
                                })
                                .filter_map(|record| {
                                    serde_json::from_value::<rhema_subagents::Payload>(
                                        record.payload.clone(),
                                    )
                                    .ok()
                                    .map(|payload| (record.id.clone(), payload.child))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    for finish in settled {
                        subagent_events.push(SubagentLifecycleEvent::Settled {
                            child: finish.child.clone(),
                            outcome: finish.outcome.clone(),
                        });
                        let Some((id, _)) =
                            running.iter().find(|(_, child)| child == &finish.child)
                        else {
                            continue;
                        };
                        let at = rhema_submissions::now();
                        let mut result = rhema_submissions::settle(
                            agent.session_mut(),
                            id,
                            finish.outcome.clone(),
                            at,
                        );
                        if result.is_err() {
                            let _ = rhema_submissions::retry(agent.session_mut(), id, at);
                            result = rhema_submissions::settle(
                                agent.session_mut(),
                                id,
                                finish.outcome.clone(),
                                at,
                            );
                        }
                    }
                }
            }
        }
        if let Some(handle) = runtime.jobs.as_deref() {
            cards.extend(
                handle
                    .take_finished()
                    .into_iter()
                    .map(|finished| AutomaticCard {
                        notice: AutomaticNotice {
                            kind: AutomaticKind::Job,
                            text: finished.line,
                        },
                        id: Some(finished.id),
                        after,
                    }),
            );
            if promptable {
                lines.extend(
                    handle
                        .take_notifications()
                        .into_iter()
                        .map(|text| AutomaticNotice {
                            kind: AutomaticKind::Job,
                            text,
                        }),
                );
            }
        }
        if promptable {
            let pending = std::mem::take(
                &mut *runtime
                    .pending_notifications
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner),
            );
            lines.extend(pending.into_iter().map(|card| card.notice));
        }
        runtime
            .unsaved_cards
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(cards.iter().cloned());
        let route = (!lines.is_empty()).then(|| {
            let automatic = AutomaticPrompt { notices: lines };
            let prompt = automatic.text();
            let agent = slot
                .agent
                .take()
                .expect("promptable automatic work has a home agent");
            slot.chain_active = true;
            slot.last_used = std::time::Instant::now();
            let (cancel, cancelled) = watch::channel(false);
            let (steer, steered) = tokio::sync::mpsc::channel(STEER_QUEUE_CAP);
            slot.cancel = Some(cancel);
            slot.steer = Some(steer);
            slot.steerable = false;
            Route::Run(Box::new(RunRoute {
                agent,
                automatic: Some(automatic),
                memory: slot.memory.clone(),
                responder: None,
                prompt,
                images: Vec::new(),
                cancelled,
                steered,
            }))
        });
        let cards = cards.into_iter().map(|card| card.notice).collect();
        Some(AutomaticPoll {
            cards,
            route,
            subagent_events,
        })
    }

    /// Volunteers the slot's listing facts into the session's
    /// driver-owned state: the workspace root, the title, the model
    /// and kind the session runs on. The store's listing reads the
    /// first two (see `rhema_session_store::driver_facts`); the last
    /// two are this driver's own record, read back by nothing today
    /// but on disk for whoever asks next. Written once per turn,
    /// before the turn's first save, so every commit hook that
    /// persists a boundary carries them.
    pub(crate) fn stamp_driver_state(&self, id: &str, session: &mut Session) {
        let facts = {
            let sessions = self.lock();
            let Some(slot) = sessions.get(id) else {
                return;
            };
            slot_facts(slot)
        };
        session.driver_state = merge_driver_state(&session.driver_state, facts);
    }

    /// The session's cumulative meter, for the turn about to run.
    pub(crate) fn meter(&self, id: &str) -> Option<Arc<Mutex<crate::sink::SessionMeter>>> {
        self.lock().get(id).map(|slot| slot.meter.clone())
    }

    /// Persists a session after a completed turn. Best effort: a failed
    /// write warns on stderr and the turn still succeeds; stdout stays
    /// reserved for protocol traffic.
    pub(crate) fn persist(&self, id: &str, session: &mut Session) {
        // A turn that succeeded must still write once more: the sink's
        // meter records cost on StepEnd, and the engine's last commit
        // fires before that event, so the final totals reach disk only
        // through this call.
        if let Err(err) = self.save(id, session) {
            eprintln!("rhema-acp: warning: session {id} was not saved: {err}");
        }
    }

    /// The saved sessions a `session/list` reports, newest first, one
    /// page of [`LIST_PAGE`] rows: every workspace bucket of the native
    /// store plus the legacy flat ACP store, deduplicated by id and
    /// without subagent child sessions. `cwd` filters to one workspace
    /// root (paths compare as written); a row from a workspace bucket
    /// inherits that bucket's path when its body carries none, while a
    /// legacy flat row that never stamped a workspace drops out of a
    /// filter. `cursor` resumes after a previous page, the key being
    /// the last row's `saved_at:id`. Each protocol version maps these
    /// into its own `SessionInfo`.
    pub(crate) fn list_rows(
        &self,
        cwd: Option<&std::path::Path>,
        cursor: Option<&str>,
    ) -> Result<(Vec<rhema_session_store::Meta>, Option<String>), Error> {
        let Some(base) = &self.base else {
            return Ok((Vec::new(), None));
        };
        let mut rows = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for (workspace, store) in
            scoped_stores(base).map_err(|err| Error::internal_error().data(err.to_string()))?
        {
            let listed = store
                .list()
                .map_err(|err| Error::internal_error().data(err.to_string()))?;
            for mut row in listed {
                // A subagent's session is a real file beside its parent;
                // the conversation picker must not offer it.
                if rhema_subagents::is_child(&row.id) {
                    continue;
                }
                // Native TUI records live under their workspace bucket
                // and do not stamp driver_state themselves. The directory
                // is the workspace when the body names none, and the
                // opening prompt stands in for a title the TUI never set.
                if !seen.insert(row.id.as_str().to_owned()) {
                    continue;
                }
                if row.cwd.is_none() {
                    row.cwd = Some(workspace.clone());
                }
                if row.title.is_none() {
                    row.title = row.opening_prompt.clone();
                }
                rows.push(row);
            }
        }
        if let Some(legacy) = &self.legacy {
            let listed = rhema_session_store_file::FileStore::new(legacy)
                .list()
                .map_err(|err| Error::internal_error().data(err.to_string()))?;
            for mut row in listed {
                if rhema_subagents::is_child(&row.id) {
                    continue;
                }
                // The native scoped copy shadows a legacy row with the
                // same id once a resumed conversation saves again.
                if !seen.insert(row.id.as_str().to_owned()) {
                    continue;
                }
                if row.title.is_none() {
                    row.title = row.opening_prompt.clone();
                }
                rows.push(row);
            }
        }
        rows.sort_by(|a, b| {
            b.saved_at
                .cmp(&a.saved_at)
                .then_with(|| a.id.as_str().cmp(b.id.as_str()))
        });
        Ok(paginate_rows(rows, cwd, cursor))
    }

    /// Allocates a new session id in the native workspace layout. The
    /// store's timestamp ids keep the TUI and ACP histories one shape;
    /// without a store the old per-connection id keeps turns working.
    pub(crate) fn allocate_session_id(&self, workspace: &std::path::Path) -> String {
        if let Some(base) = &self.base
            && let Ok(id) = rhema_session_store_file::FileStore::scoped(base, workspace).next_id()
        {
            return id.as_str().to_owned();
        }
        self.fresh_id()
    }

    /// Reads one saved session by id: the requested workspace bucket
    /// first, then every workspace bucket, then the legacy flat store.
    pub(crate) fn load_stored(
        &self,
        id: &rhema_session_store::SessionId,
        workspace: Option<&std::path::Path>,
    ) -> Result<Option<Session>, rhema_session_store::StoreError> {
        let Some(base) = &self.base else {
            return Ok(None);
        };
        if let Some(workspace) = workspace
            && let Some(session) =
                rhema_session_store_file::FileStore::scoped(base, workspace).load(id)?
        {
            return Ok(Some(session));
        }
        for (_, store) in scoped_stores(base)? {
            if let Some(session) = store.load(id)? {
                return Ok(Some(session));
            }
        }
        if let Some(legacy) = &self.legacy
            && let Some(session) = rhema_session_store_file::FileStore::new(legacy).load(id)?
        {
            return Ok(Some(session));
        }
        Ok(None)
    }

    /// Writes a session into its workspace's native bucket. A record
    /// read from the legacy flat store lands here on its next save,
    /// where the native copy shadows it in every listing.
    pub(crate) fn save_stored(
        &self,
        id: &rhema_session_store::SessionId,
        workspace: &std::path::Path,
        session: &Session,
    ) -> Result<(), rhema_session_store::StoreError> {
        let Some(base) = &self.base else {
            return Ok(());
        };
        rhema_session_store_file::FileStore::scoped(base, workspace).save(id, session)
    }

    /// Writes a resumed session after recovery bookkeeping while keeping
    /// the file's previous modification time. Opening a session is not a
    /// message write, so its sidebar date must not move.
    pub(crate) fn save_stored_keeping_mtime(
        &self,
        id: &rhema_session_store::SessionId,
        workspace: &std::path::Path,
        session: &Session,
    ) -> Result<(), rhema_session_store::StoreError> {
        let previous = self.stored_mtime(id, Some(workspace));
        self.save_stored(id, workspace, session)?;
        if let Some(modified) = previous
            && let Some(base) = &self.base
        {
            let path = rhema_session_store_file::FileStore::scoped(base, workspace).path_for(id);
            std::fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .and_then(|file| file.set_modified(modified))
                .map_err(|source| rhema_session_store::StoreError::Io { path, source })?;
        }
        Ok(())
    }

    /// The modification time of the file `load_stored` reads for `id`.
    fn stored_mtime(
        &self,
        id: &rhema_session_store::SessionId,
        workspace: Option<&std::path::Path>,
    ) -> Option<std::time::SystemTime> {
        let base = self.base.as_ref()?;
        if let Some(workspace) = workspace {
            let path = rhema_session_store_file::FileStore::scoped(base, workspace).path_for(id);
            if let Ok(meta) = std::fs::metadata(&path) {
                return meta.modified().ok();
            }
        }
        for (_, store) in scoped_stores(base).ok()? {
            let path = store.path_for(id);
            if let Ok(meta) = std::fs::metadata(&path) {
                return meta.modified().ok();
            }
        }
        if let Some(legacy) = &self.legacy {
            let path = rhema_session_store_file::FileStore::new(legacy).path_for(id);
            if let Ok(meta) = std::fs::metadata(&path) {
                return meta.modified().ok();
            }
        }
        None
    }

    /// Deletes a session wherever it lives: every workspace bucket and
    /// the legacy flat store. Returns whether any file was removed.
    pub(crate) fn delete_stored(
        &self,
        id: &rhema_session_store::SessionId,
    ) -> Result<bool, rhema_session_store::StoreError> {
        let Some(base) = &self.base else {
            return Ok(false);
        };
        let mut deleted = false;
        for (_, store) in scoped_stores(base)? {
            if store.path_for(id).exists() {
                deleted |= store.delete(id)?;
            }
        }
        if let Some(legacy) = &self.legacy {
            let store = rhema_session_store_file::FileStore::new(legacy);
            if store.path_for(id).exists() {
                deleted |= store.delete(id)?;
            }
        }
        Ok(deleted)
    }

    pub(crate) fn list_sessions(
        &self,
        cwd: Option<&std::path::Path>,
        cursor: Option<&str>,
    ) -> Result<(Vec<SessionInfo>, Option<String>), Error> {
        let (page, next_cursor) = self.list_rows(cwd, cursor)?;
        let sessions = page
            .into_iter()
            .map(|row| {
                let cwd = row.cwd.unwrap_or_default();
                SessionInfo::new(SessionId::new(row.id.as_str()), cwd)
                    .title(row.title)
                    .updated_at(rfc3339_millis(row.saved_at))
            })
            .collect();
        Ok((sessions, next_cursor))
    }

    /// Deletes a saved session, dropping its live slot first: a
    /// session in the middle of a turn refuses, one between turns
    /// forgets everything. `Ok(false)` is a session the store never
    /// had, still a successful delete (idempotent by protocol).
    pub(crate) fn delete_session(&self, id: &str) -> Result<bool, Error> {
        {
            let sessions = self.lock();
            if sessions
                .get(id)
                .is_some_and(|slot| slot.agent.is_none() || slot.chain_active)
            {
                return Err(
                    Error::invalid_request().data("a turn is already running for this session")
                );
            }
        }
        self.lock().remove(id);
        self.runtimes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id);
        let Ok(store_id) = rhema_session_store::SessionId::new(id) else {
            return Err(Error::invalid_params().data(format!("session {id}: bad id")));
        };
        self.delete_stored(&store_id)
            .map_err(|err| Error::internal_error().data(err.to_string()))
    }

    /// Saves `session` under `id`, naming the failure.
    ///
    /// The prompt path uses this before the turn runs: a submission
    /// transition that did not become durable must not start work.
    pub(crate) fn save(&self, id: &str, session: &mut Session) -> Result<(), String> {
        let runtime = self
            .runtimes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .cloned();
        let (accounting, facts, workspace) = {
            let sessions = self.lock();
            sessions.get(id).map_or((None, None, None), |slot| {
                (
                    Some((
                        slot.meter.clone(),
                        slot.transcript.clone(),
                        slot.catalog_rows.clone(),
                    )),
                    Some(slot_facts(slot)),
                    Some(slot.workspace.clone()),
                )
            })
        };
        self.write_session(id, session, runtime, accounting, facts, workspace)
    }

    /// The save common to turn checkpoints and the idle card flush.
    /// The caller supplies the slot facts so this never re-locks the
    /// session map; the idle flush holds that lock across its write.
    fn write_session(
        &self,
        id: &str,
        session: &mut Session,
        runtime: Option<Arc<SessionRuntime>>,
        accounting: Option<AccountingMirror>,
        facts: Option<serde_json::Value>,
        workspace: Option<std::path::PathBuf>,
    ) -> Result<(), String> {
        // A commit hook saves a clone while the final save writes the live
        // session. Serializing them keeps an older clone from landing last.
        let _write_guard = runtime.as_ref().map(|runtime| {
            runtime
                .write_lock
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        });
        if let Some(runtime) = &runtime {
            // A clone save can finish after a newer live checkpoint.
            // Never let that older write move the drain position back.
            runtime
                .history_len
                .fetch_max(session.history.len(), Ordering::AcqRel);
            let retained = runtime
                .checkpoint
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            if retained.is_object() {
                rhema_submissions::merge_checkpoint(session, &retained)
                    .map_err(|err| err.to_string())?;
                super::wire::merge_automatic_card_checkpoint(session, &retained);
            }
            let subagents = runtime
                .subagents
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            rhema_runtime_kit::monitor::drain_submissions(
                session,
                runtime.jobs.as_deref(),
                subagents.as_ref(),
            );
            let cards = std::mem::take(
                &mut *runtime
                    .unsaved_cards
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner),
            );
            super::wire::record_automatic_cards(session, cards);
        }
        if let Some(facts) = facts {
            session.driver_state = merge_driver_state(&session.driver_state, facts);
        }
        let workspace = workspace.or_else(|| rhema_session_store::driver_facts(session).0);
        if let Some((meter, transcript, rows)) = accounting {
            stamp_accounting(
                session,
                &meter,
                transcript.as_ref(),
                runtime.as_deref(),
                &rows,
            );
        }
        let Some(base) = &self.base else {
            return Ok(());
        };
        let workspace =
            workspace.ok_or_else(|| format!("session {id}: no workspace to save under"))?;
        let store_id = rhema_session_store::SessionId::new(id).map_err(|err| err.to_string())?;
        if let Some(runtime) = &runtime {
            *runtime
                .checkpoint
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = session.driver_state.clone();
            runtime.checkpoint_dirty.store(true, Ordering::Release);
        }
        let result = rhema_session_store_file::FileStore::scoped(base, &workspace)
            .save(&store_id, session)
            .map_err(|err| err.to_string());
        if result.is_ok()
            && let Some(runtime) = &runtime
        {
            runtime.checkpoint_dirty.store(false, Ordering::Release);
        }
        result
    }

    /// Persists finish cards an idle monitor has already delivered.
    /// While a turn is checked out its own commit and final saves do
    /// this work; `end_chain` calls here for a finish that landed just
    /// after the final save. The session lock stays held across the
    /// write so a new prompt cannot take the agent halfway through it.
    pub(crate) fn flush_automatic(&self, id: &str) {
        let runtime = self
            .runtimes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .cloned();
        let Some(runtime) = runtime else {
            return;
        };
        if runtime
            .unsaved_cards
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
            && !runtime.checkpoint_dirty.load(Ordering::Acquire)
        {
            return;
        }
        let mut sessions = self.lock();
        let Some(slot) = sessions.get_mut(id) else {
            return;
        };
        if slot.chain_active || slot.agent.is_none() {
            return;
        }
        let accounting = (
            slot.meter.clone(),
            slot.transcript.clone(),
            slot.catalog_rows.clone(),
        );
        let facts = slot_facts(slot);
        let workspace = slot.workspace.clone();
        let agent = slot.agent.as_mut().expect("the idle agent is home");
        if let Err(err) = self.write_session(
            id,
            agent.session_mut(),
            Some(runtime),
            Some(accounting),
            Some(facts),
            Some(workspace),
        ) {
            eprintln!("rhema-acp: warning: session {id} cards were not saved: {err}");
        }
    }
}

/// Maps a protocol-neutral spec into the v1 `AvailableCommand`.
pub(crate) fn spec_command(
    spec: crate::serve::CommandSpec,
) -> agent_client_protocol::v1::schema::AvailableCommand {
    agent_client_protocol::v1::schema::AvailableCommand::new(spec.name, spec.description).input(
        agent_client_protocol::v1::schema::AvailableCommandInput::Unstructured(
            agent_client_protocol::v1::schema::UnstructuredCommandInput::new(spec.hint),
        ),
    )
}

/// The answer a command turn streams: the text and the selects that
/// keep the client's pickers current.
pub(crate) struct CommandAnswer {
    pub(crate) message: String,
    pub(crate) selects: Vec<SessionConfigOption>,
}

/// The native saved-session root, the same `$XDG_CACHE_HOME/rhema/sessions`
/// the TUI and embedded desktop backend use. A cache, like the TUI's
/// saved sessions: losing it loses history, never settings.
/// `AcpOptions::session_dir` overrides it.
fn native_base_dir() -> std::io::Result<std::path::PathBuf> {
    match rhema_config::Home::discover() {
        Ok(home) => Ok(home.cache.join("sessions")),
        Err(err) => Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            err.to_string(),
        )),
    }
}

/// The old ACP-only session cache, read as legacy. Nothing new is
/// written there: a resumed conversation saves into the native store.
fn legacy_base_dir() -> std::io::Result<std::path::PathBuf> {
    match rhema_config::Home::discover() {
        Ok(home) => Ok(home.cache.join("acp-sessions")),
        Err(err) => Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            err.to_string(),
        )),
    }
}

/// Every workspace bucket under a native session root, with the
/// workspace path its directory encodes.
fn scoped_stores(
    base: &std::path::Path,
) -> Result<
    Vec<(std::path::PathBuf, rhema_session_store_file::FileStore)>,
    rhema_session_store::StoreError,
> {
    let entries = match std::fs::read_dir(base) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(rhema_session_store::StoreError::Io {
                path: base.to_path_buf(),
                source,
            });
        }
    };
    let mut stores = Vec::new();
    for entry in entries.flatten() {
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') {
            continue;
        }
        let workspace = rhema_session_store_file::decode_workspace(&name)
            .unwrap_or_else(|| std::path::PathBuf::from(name.as_ref()));
        stores.push((
            workspace,
            rhema_session_store_file::FileStore::new(entry.path()),
        ));
    }
    Ok(stores)
}

/// The subagent wire's namespace resolver: the same instance answers
/// the model picker's catalog reads. A normalized instance name maps
/// to that instance's backend, a provider kind falls back to the
/// profile's answer for it, and the configured default subagent model
/// rides beside it. Credential resolution stays with the backend
/// helpers; this carries the answers, not the policy.
pub(crate) fn subagent_providers(
    profile: &rhema_config::Profile,
    secrets: Option<std::sync::Arc<dyn rhema_config::secrets::SecretStore>>,
    llama_url: Option<&str>,
) -> rhema_host_agent::SubagentProviders {
    let llama_url = llama_url.map(str::to_owned);
    let mut namespaces = Vec::new();
    for (name, _) in profile.instance_entries() {
        if backend::provider_for_instance(name, profile, llama_url.as_deref(), secrets.as_ref())
            .is_some()
        {
            let namespace = backend::normalize_instance_name(name);
            if !namespaces.contains(&namespace) {
                namespaces.push(namespace);
            }
        }
    }
    let active = profile.provider_name();
    for info in rhema_config::PROVIDERS {
        let kind = info.name;
        // A local server is an address to point at, not a login: list it
        // only when the profile runs it, or the local kinds would all
        // appear against the same default port.
        if !info.login && active.as_deref().is_none_or(|active| active != kind) {
            continue;
        }
        let has_instance = profile
            .instance_entries()
            .iter()
            .any(|(_, instance)| instance.provider == kind);
        if !has_instance
            && !namespaces.iter().any(|name| name == kind)
            && backend::provider_for(kind, profile, llama_url.as_deref(), secrets.as_ref())
                .ok()
                .flatten()
                .is_some()
        {
            namespaces.push(kind.to_owned());
        }
    }
    let learned = namespaces.clone();
    let owned = profile.clone();
    rhema_host_agent::SubagentProviders::new(
        move |namespace: &str| {
            if let Some((name, _)) = owned
                .instance_entries()
                .into_iter()
                .find(|(name, _)| backend::normalize_instance_name(name) == namespace)
            {
                return backend::provider_for_instance(
                    name,
                    &owned,
                    llama_url.as_deref(),
                    secrets.as_ref(),
                );
            }
            if rhema_config::provider_info(namespace).is_some() {
                return backend::provider_for(
                    namespace,
                    &owned,
                    llama_url.as_deref(),
                    secrets.as_ref(),
                )
                .ok()
                .flatten();
            }
            None
        },
        learned,
    )
}

#[cfg(test)]
mod wiring_tests {
    use super::*;

    #[test]
    fn live_status_carries_job_and_subagent_facts() {
        let job = rhema_runtime_kit::jobs::JobEntry {
            row: rhema_bash::jobs::JobRow {
                id: "shell-1".to_owned(),
                run_key: None,
                status: "running".to_owned(),
                exit_code: None,
                command: "cargo test --workspace".to_owned(),
                session: None,
                started_at: None,
            },
            age: std::time::Duration::from_secs(12),
        };
        let usage = |input, output, cached| rhema_core::Usage {
            input_tokens: input,
            output_tokens: output,
            cached_input_tokens: cached,
            cost_usd: None,
        };
        let subagent = rhema_subagents::JobStatus {
            id: "job-7".to_owned(),
            name: "reviewer".to_owned(),
            phase: "thinking".to_owned(),
            context: Some(usage(5_000, 500, 1_000)),
            spent: Some(usage(1_000, 100, 400)),
            model: Some("mock".to_owned()),
            started_at: std::time::Instant::now() - std::time::Duration::from_secs(65),
        };
        let catalog = vec![backend::CatalogRow {
            provider: "mock",
            namespace: "mock".to_owned(),
            card: rhema_provider::ModelCard {
                id: "mock".to_owned(),
                display_name: "Mock".to_owned(),
                description: String::new(),
                input_token_limit: Some(200_000),
                output_token_limit: None,
                supports_vision: None,
                supports_chat: true,
                pricing: Some(rhema_provider::Pricing {
                    input_per_mtok: 1.0,
                    output_per_mtok: 3.0,
                    cached_input_per_mtok: None,
                }),
                family: None,
                release_date: None,
                reasoning_levels: Vec::new(),
            },
        }];

        let meta = live_status_meta(vec![job], vec![subagent], &catalog);
        let live = &meta["rs.rhema/live_status"];
        assert_eq!(live["version"], LIVE_STATUS_VERSION);
        assert_eq!(live["jobs"][0]["id"], "shell-1");
        assert_eq!(live["jobs"][0]["runKey"], serde_json::Value::Null);
        assert_eq!(live["jobs"][0]["command"], "cargo test --workspace");
        assert_eq!(live["jobs"][0]["ageMs"], 12_000);
        assert_eq!(live["subagents"][0]["name"], "reviewer");
        assert_eq!(live["subagents"][0]["phase"], "thinking");
        assert_eq!(live["subagents"][0]["contextTokens"], 5_500);
        assert_eq!(live["subagents"][0]["contextWindow"], 200_000);
        assert!(
            live["subagents"][0]["ageMs"].as_u64().unwrap() >= 65_000,
            "the subagent age came from its start instant"
        );
        let cost = live["subagents"][0]["costUsd"].as_f64().unwrap();
        assert!((cost - 0.001).abs() < 1e-9, "{cost}");

        let empty = live_status_meta(Vec::new(), Vec::new(), &[]);
        assert_eq!(empty["rs.rhema/live_status"]["jobs"], serde_json::json!([]));
        assert_eq!(
            empty["rs.rhema/live_status"]["subagents"],
            serde_json::json!([])
        );
    }

    #[test]
    fn live_status_preserves_finishes_and_does_not_create_a_runtime() {
        let app = mock_app();
        let missing = "acp-status-missing";
        let meta = app.live_status_meta(missing);
        assert_eq!(meta["rs.rhema/live_status"]["jobs"], serde_json::json!([]));
        assert!(!app.has_runtime(missing));

        let id = "acp-status-read-only";
        let line = "Background job abc has finished (exit 0).".to_owned();
        let jobs = Arc::new(JobsHandle::stub(vec![rhema_runtime_kit::jobs::JobEntry {
            row: rhema_bash::jobs::JobRow {
                id: "shell-live".to_owned(),
                run_key: Some("shell-live-run-2".to_owned()),
                status: "running".to_owned(),
                exit_code: None,
                command: "cargo test --workspace".to_owned(),
                session: None,
                started_at: None,
            },
            age: std::time::Duration::from_secs(12),
        }]));
        jobs.note_finished(rhema_runtime_kit::jobs::JobFinished {
            id: "abc".to_owned(),
            command: "cargo test".to_owned(),
            exit_code: Some(0),
            line: line.clone(),
        });
        app.runtimes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id.to_owned(), Arc::new(test_runtime(Some(jobs.clone()))));
        app.lock().insert(
            id.to_owned(),
            test_slot(&app, id, std::env::temp_dir(), true),
        );
        let runtime = app.runtime(id).expect("the runtime");
        runtime.cards.lock().unwrap().push(PendingCard {
            notice: AutomaticNotice {
                kind: AutomaticKind::Job,
                text: "pending card".to_owned(),
            },
            id: Some("abc".to_owned()),
        });
        runtime.queue_notification(PendingCard {
            notice: AutomaticNotice {
                kind: AutomaticKind::Job,
                text: line.clone(),
            },
            id: Some("abc".to_owned()),
        });
        runtime.checkpoint_dirty.store(true, Ordering::Release);

        let first = app.live_status_meta(id);
        let second = app.live_status_meta(id);
        for meta in [&first, &second] {
            let job = &meta["rs.rhema/live_status"]["jobs"][0];
            assert_eq!(job["id"], "shell-live");
            assert_eq!(job["runKey"], "shell-live-run-2");
            assert_eq!(job["command"], "cargo test --workspace");
            assert!(job["ageMs"].as_u64().unwrap() >= 12_000);
        }
        assert!(jobs.has_undelivered());
        assert!(jobs.has_bookkeeping());
        assert_eq!(runtime.cards.lock().unwrap().len(), 1);
        assert_eq!(runtime.pending_notifications.lock().unwrap().len(), 1);
        assert!(runtime.checkpoint_dirty.load(Ordering::Acquire));
        assert_eq!(jobs.take_finished().len(), 1);
        assert_eq!(jobs.take_notifications(), vec![line]);
    }

    fn test_slot(app: &App, id: &str, workspace: std::path::PathBuf, home: bool) -> SessionSlot {
        let provider: Arc<dyn ModelProvider> =
            Arc::new(rhema_core::MockProvider::new(std::iter::empty()));
        let config = app.agent_config(
            provider.clone(),
            ThinkingEffort::Default,
            Vec::new(),
            "test-model",
            &workspace,
            id,
        );
        let agent = HostAgent::new(config).expect("the host agent");
        SessionSlot {
            transcript: agent.transcript_mirror(),
            meter: Arc::new(Mutex::new(crate::sink::SessionMeter::from_session(
                agent.session(),
            ))),
            chain_active: !home,
            kind: "mock",
            namespace: "mock".to_owned(),
            provider,
            agent: home.then_some(agent),
            model: "test-model".to_owned(),
            workspace,
            catalog_rows: Vec::new(),
            thinking: ThinkingEffort::Default,
            context_size: None,
            pricing: None,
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
        }
    }

    fn test_runtime(jobs: Option<Arc<JobsHandle>>) -> SessionRuntime {
        SessionRuntime {
            jobs,
            subagents: Mutex::new(None),
            cards: Mutex::new(Vec::new()),
            unsaved_cards: Mutex::new(Vec::new()),
            pending_notifications: Mutex::new(Vec::new()),
            history_len: std::sync::atomic::AtomicUsize::new(0),
            write_lock: Mutex::new(()),
            checkpoint: Mutex::new(serde_json::Value::Null),
            checkpoint_dirty: AtomicBool::new(false),
            monitor_running: AtomicBool::new(false),
            jobs_wiring: None,
            vision_wiring: None,
        }
    }

    fn mock_app() -> App {
        App::new(AcpOptions {
            mock_replies: Some(Vec::new()),
            config: Some(rhema_config::Settings::default()),
            ..AcpOptions::default()
        })
    }

    #[test]
    fn model_switch_uses_the_selected_instance_namespace() {
        let mut settings = rhema_config::Settings::default();
        settings.set_for_profile(None, |profile| {
            profile.provider = Some("zai".to_owned());
            profile.instance = Some("GLM Coding Plan".to_owned());
            for name in ["GLM Coding Plan", "Zai Backup"] {
                profile.upsert_instance(
                    name,
                    rhema_config::ProviderInstance {
                        provider: "zai".to_owned(),
                        api_key: Some("zkey".to_owned()),
                        ..rhema_config::ProviderInstance::default()
                    },
                );
            }
        });
        let app = App::new(AcpOptions {
            mock_replies: Some(Vec::new()),
            config: Some(settings),
            ..AcpOptions::default()
        });
        let dir = tempfile::tempdir().expect("a temporary workspace");
        let id = "instance-switch";
        let mut slot = test_slot(&app, id, dir.path().to_path_buf(), true);
        let card = |limit| rhema_provider::ModelCard {
            id: "shared".to_owned(),
            display_name: "Shared".to_owned(),
            description: String::new(),
            input_token_limit: Some(limit),
            output_token_limit: None,
            supports_vision: None,
            supports_chat: true,
            pricing: None,
            family: None,
            release_date: None,
            reasoning_levels: Vec::new(),
        };
        slot.catalog_rows = vec![
            backend::CatalogRow {
                provider: "zai",
                namespace: "glm-coding-plan".to_owned(),
                card: card(100_000),
            },
            backend::CatalogRow {
                provider: "zai",
                namespace: "zai-backup".to_owned(),
                card: card(200_000),
            },
        ];
        app.lock().insert(id.to_owned(), slot);

        let answer = app
            .model_command(id, "zai/shared")
            .expect("a legacy kind switch answers");
        assert_eq!(answer.message, "model switched to glm-coding-plan/shared");
        let current = answer
            .selects
            .iter()
            .find(|option| option.id.0.as_ref() == "model")
            .expect("the switch returns the model select");
        let agent_client_protocol::v1::schema::SessionConfigKind::Select(select) = &current.kind
        else {
            panic!("the model option is a select");
        };
        assert_eq!(select.current_value.0.as_ref(), "glm-coding-plan/shared");

        let selects = app
            .switch_model(id, "zai-backup/shared")
            .expect("the second instance accepts the switch");
        let model = selects
            .iter()
            .find(|option| option.category.as_ref() == Some(&SessionConfigOptionCategory::Model))
            .expect("the model select");
        let agent_client_protocol::v1::schema::SessionConfigKind::Select(select) = &model.kind
        else {
            panic!("the model option is a select");
        };
        assert_eq!(select.current_value.0.as_ref(), "zai-backup/shared");
        let agent_client_protocol::v1::schema::SessionConfigSelectOptions::Ungrouped(choices) =
            &select.options
        else {
            panic!("the model choices are ungrouped");
        };
        let mut values: Vec<&str> = choices
            .iter()
            .map(|choice| choice.value.0.as_ref())
            .collect();
        values.sort_unstable();
        assert_eq!(values, ["glm-coding-plan/shared", "zai-backup/shared"]);
        let current = choices
            .iter()
            .find(|choice| choice.value.0.as_ref() == "zai-backup/shared")
            .expect("the selected model stays listed");
        assert_eq!(current.name, "Shared");

        let sessions = app.lock();
        let slot = sessions.get(id).expect("the switched slot");
        assert_eq!(slot.kind, "zai");
        assert_eq!(slot.namespace, "zai-backup");
        assert_eq!(slot.model, "shared");
        assert_eq!(slot.context_size, Some(200_000));
        let agent = slot.agent.as_ref().expect("the rebuilt agent");
        assert_eq!(
            agent.session().driver_state["instance"],
            serde_json::json!("zai-backup")
        );
    }

    #[test]
    fn driver_state_stamps_preserve_submissions_and_environment() {
        let current = serde_json::json!({
            "cwd": "/old",
            "submissions": [{ "id": "turn-1", "status": "Running" }],
            "environment": "host report",
            "transcript": { "sections": ["compaction"] }
        });
        let merged = merge_driver_state(
            &current,
            serde_json::json!({ "cwd": "/new", "title": "A session", "model": "m" }),
        );
        assert_eq!(merged["cwd"], "/new");
        assert_eq!(merged["title"], "A session");
        assert_eq!(merged["submissions"], current["submissions"]);
        assert_eq!(merged["environment"], "host report");
        assert_eq!(merged["transcript"], current["transcript"]);
    }

    /// A session's agent config carries the wiring rhema code's TUI
    /// assembles: the jobs kit, the vision kit, the environment probe,
    /// and the subagent tool with its namespace resolver. The store
    /// and the catalog are the protocol's concern; this pins the
    /// agent's, so a wiring dropped here fails a test instead of
    /// quietly narrowing the desktop.
    #[test]
    fn the_agent_config_wires_the_session_kits() {
        let mut settings = rhema_config::Settings::default();
        settings.skills_disabled.insert("commit".to_owned());
        settings.subagent_jobs = Some(3);
        settings.set_for_profile(None, |profile| {
            profile.websearch.insert(
                "brave-main".into(),
                rhema_config::WebSearchInstance {
                    provider: "brave".into(),
                    api_key: Some("search-literal-key".into()),
                    secret_ref: None,
                    base_url: None,
                },
            );
            profile.websearch_order = vec!["brave-main".into()];
            profile.decision = Some(rhema_config::DecisionSettings {
                instances: std::collections::BTreeMap::from([(
                    "local".into(),
                    rhema_config::DecisionInstance {
                        provider: "jev".into(),
                        api_key: Some("decision-literal-key".into()),
                        ..rhema_config::DecisionInstance::default()
                    },
                )]),
                ..rhema_config::DecisionSettings::default()
            });
        });
        let options = AcpOptions {
            mock_replies: Some(Vec::new()),
            config: Some(settings),
            ..AcpOptions::default()
        };
        let dir = tempfile::tempdir().unwrap();
        let app = App::new(options);
        let id = "session-wiring-test";
        // Supply the local wiring directly so the test does not depend on
        // the host having a compatible gob installation.
        let mut runtime = test_runtime(None);
        runtime.jobs_wiring = Some(Arc::new(
            rhema_bash::jobs::provision_shared(dir.path().join("jobs"), id).unwrap(),
        ));
        runtime.vision_wiring = Some(Arc::new(
            rhema_bash::vision::provision_shared(dir.path().join("vision")).unwrap(),
        ));
        app.runtimes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id.to_owned(), Arc::new(runtime));
        let workspace = std::env::temp_dir();
        let config = app.agent_config(
            Arc::new(rhema_core::MockProvider::new(std::iter::empty())),
            ThinkingEffort::Default,
            Vec::new(),
            "test-model",
            &workspace,
            id,
        );
        assert_eq!(
            config.disabled_skills,
            std::collections::BTreeSet::from(["commit".to_owned()]),
            "the persisted skill switches do not reach the agent"
        );
        assert_eq!(config.subagent_jobs, Some(3));
        assert!(config.jobs.is_some(), "the jobs kit is not wired");
        assert!(config.vision.is_some(), "the vision kit is not wired");
        assert!(config.websearch.is_some(), "the search kit is not wired");
        assert!(config.decision.is_some(), "the decision kit is not wired");
        assert!(
            config.shell_env.contains_key("RHEMA_CAP_SOCKET"),
            "the host-call socket is not in the shell environment"
        );
        assert!(
            config.shell_env.contains_key("RHEMA_CAP_TOKEN"),
            "the host-call token is not in the shell environment"
        );
        assert!(
            config
                .shell_env
                .values()
                .all(|value| !value.contains("literal-key")),
            "a provider key leaked into the shell environment"
        );
        let init = std::fs::read_to_string(config.shell_env.get("BASH_ENV").unwrap()).unwrap();
        assert!(
            init.contains("search()"),
            "the init file has no search function"
        );
        assert!(
            init.contains("decide()"),
            "the init file has no decide function"
        );
        assert!(
            config
                .environment
                .as_ref()
                .is_some_and(|report| report.contains("test-model")),
            "the environment probe did not stamp the model"
        );
        assert!(
            config.subagent_providers.is_some(),
            "the subagent tool is not wired"
        );
        assert_eq!(
            config.session_id.as_deref(),
            Some("session-wiring-test"),
            "the conversation key is not stamped"
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_agent_config_wires_mcp_even_without_placed_kits() {
        let dir = tempfile::tempdir().unwrap();
        let home = crate::serve::mcp::test_support::home(dir.path());
        let config_path = home.config.join("mcp/config.json");
        std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
        std::fs::write(
            &config_path,
            r#"{"servers":{"jira":{"description":"Jira","command":["fake"]}}}"#,
        )
        .unwrap();
        let mut settings = rhema_config::Settings::default();
        settings.disabled_mcp_servers.insert("jira".to_owned());
        let app = crate::serve::mcp::test_support::app(&home, settings);
        let id = "acp-mcp-without-kits";
        app.runtimes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                id.to_owned(),
                Arc::new(SessionRuntime {
                    jobs: None,
                    subagents: Mutex::new(None),
                    cards: Mutex::new(Vec::new()),
                    unsaved_cards: Mutex::new(Vec::new()),
                    pending_notifications: Mutex::new(Vec::new()),
                    history_len: std::sync::atomic::AtomicUsize::new(0),
                    write_lock: Mutex::new(()),
                    checkpoint: Mutex::new(serde_json::Value::Null),
                    checkpoint_dirty: AtomicBool::new(false),
                    monitor_running: AtomicBool::new(false),
                    jobs_wiring: None,
                    vision_wiring: None,
                }),
            );

        let config = app.agent_config(
            Arc::new(rhema_core::MockProvider::new(std::iter::empty())),
            ThinkingEffort::Default,
            Vec::new(),
            "test-model",
            dir.path(),
            id,
        );
        assert!(!config.shell_env.contains_key("BASH_ENV"));
        assert_eq!(
            config.shell_env.get("MCP_CONFIG").map(String::as_str),
            config_path.to_str()
        );
        assert_eq!(
            config.shell_env.get("MCP_DISABLED").map(String::as_str),
            Some("jira")
        );
        assert_eq!(
            config.shell_env.get("MCP_MEDIA_DIR").map(String::as_str),
            home.cache.join("mcp/media").to_str()
        );
        let prompt = config.mcp.expect("the store prompt reaches the agent");
        assert!(prompt.contains("fake MCP prompt"), "{prompt}");
        assert!(prompt.contains("disabled=jira"), "{prompt}");
    }

    #[test]
    fn a_session_runtime_steers_job_finishes() {
        let app = App::new(AcpOptions {
            mock_replies: Some(Vec::new()),
            config: Some(rhema_config::Settings::default()),
            ..AcpOptions::default()
        });
        let line = "Background job abc (\"cargo test\") has finished (exit 0).".to_owned();
        let jobs = JobsHandle::stub_with_finished(vec![rhema_runtime_kit::jobs::JobFinished {
            id: "abc".to_owned(),
            command: "cargo test".to_owned(),
            exit_code: Some(0),
            line: line.clone(),
        }]);
        app.runtimes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                "acp-job-steering".to_owned(),
                Arc::new(SessionRuntime {
                    jobs: Some(Arc::new(jobs)),
                    subagents: Mutex::new(None),
                    cards: Mutex::new(Vec::new()),
                    unsaved_cards: Mutex::new(Vec::new()),
                    pending_notifications: Mutex::new(Vec::new()),
                    history_len: std::sync::atomic::AtomicUsize::new(0),
                    write_lock: Mutex::new(()),
                    checkpoint: Mutex::new(serde_json::Value::Null),
                    checkpoint_dirty: AtomicBool::new(false),
                    monitor_running: AtomicBool::new(false),
                    jobs_wiring: None,
                    vision_wiring: None,
                }),
            );
        assert!(
            app.runtime_busy("acp-job-steering"),
            "an undelivered finish pins the runtime against eviction"
        );
        let config = app.agent_config(
            Arc::new(rhema_core::MockProvider::new(std::iter::empty())),
            ThinkingEffort::Default,
            Vec::new(),
            "test-model",
            &std::env::temp_dir(),
            "acp-job-steering",
        );
        let steering = config.steering.expect("the job steering chain");
        assert_eq!(steering.drain(), vec![line]);
        assert!(steering.drain().is_empty());
        assert!(
            app.runtime_busy("acp-job-steering"),
            "steering does not retire the finish card"
        );

        app.lock().insert(
            "acp-job-steering".to_owned(),
            test_slot(&app, "acp-job-steering", std::env::temp_dir(), true),
        );
        let poll = app.poll_automatic("acp-job-steering").unwrap();
        assert_eq!(poll.cards.len(), 1);
        assert!(poll.route.is_none());
        assert!(!app.runtime_busy("acp-job-steering"));
        let runtime = app
            .runtimes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get("acp-job-steering")
            .cloned()
            .unwrap();
        assert!(
            runtime.needs_save(),
            "the delivered card still needs its durable write"
        );
    }

    #[test]
    fn a_save_drains_job_records_and_cards_without_replacing_driver_state() {
        let dir = tempfile::tempdir().unwrap();
        let app = App::new(AcpOptions {
            session_dir: Some(dir.path().to_path_buf()),
            mock_replies: Some(Vec::new()),
            config: Some(rhema_config::Settings::default()),
            ..AcpOptions::default()
        });
        let id = "acp-job-save";
        let line = "Background job abc (\"cargo test\") has finished (exit 0).".to_owned();
        let jobs = Arc::new(JobsHandle::stub(Vec::new()));
        jobs.note_started(rhema_runtime_kit::jobs::JobStarted {
            id: "abc".to_owned(),
            command: "cargo test".to_owned(),
        });
        jobs.note_finished(rhema_runtime_kit::jobs::JobFinished {
            id: "abc".to_owned(),
            command: "cargo test".to_owned(),
            exit_code: Some(0),
            line: line.clone(),
        });
        app.runtimes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                id.to_owned(),
                Arc::new(SessionRuntime {
                    jobs: Some(jobs.clone()),
                    subagents: Mutex::new(None),
                    cards: Mutex::new(Vec::new()),
                    unsaved_cards: Mutex::new(Vec::new()),
                    pending_notifications: Mutex::new(Vec::new()),
                    history_len: std::sync::atomic::AtomicUsize::new(0),
                    write_lock: Mutex::new(()),
                    checkpoint: Mutex::new(serde_json::Value::Null),
                    checkpoint_dirty: AtomicBool::new(false),
                    monitor_running: AtomicBool::new(false),
                    jobs_wiring: None,
                    vision_wiring: None,
                }),
            );

        // A checked-out agent: the finish card is visible, but its
        // steering line stays for the host agent's own steering chain.
        app.lock().insert(
            id.to_owned(),
            test_slot(&app, id, dir.path().to_path_buf(), false),
        );
        let poll = app.poll_automatic(id).expect("the session runtime");
        assert_eq!(poll.cards.len(), 1);
        assert!(poll.route.is_none());
        assert_eq!(jobs.take_notifications(), vec![line.clone()]);

        let store_id = rhema_session_store::SessionId::new(id).unwrap();
        let mut session = rhema_core::Session {
            driver_state: serde_json::json!({"environment": "keep me"}),
            ..rhema_core::Session::default()
        };
        app.save(id, &mut session).expect("the session saves");
        let saved = rhema_session_store_file::FileStore::scoped(dir.path(), dir.path())
            .load(&store_id)
            .unwrap()
            .expect("the saved session");
        assert_eq!(saved.driver_state["environment"], "keep me");
        assert_eq!(saved.driver_state["automatic_cards"][0]["text"], line);
        let ledger = rhema_submissions::snapshot(&saved).expect("the job ledger");
        assert_eq!(ledger.len(), 1);
        let record = ledger.iter().next().unwrap();
        assert_eq!(record.kind.as_str(), "job");
        assert_eq!(record.status, rhema_submissions::Status::Done);
    }

    #[test]
    fn an_idle_card_flush_saves_without_waiting_for_another_turn() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let session_dir = dir.path().join("sessions");
        let app = App::new(AcpOptions {
            session_dir: Some(session_dir.clone()),
            mock_replies: Some(Vec::new()),
            config: Some(rhema_config::Settings::default()),
            ..AcpOptions::default()
        });
        let id = "acp-idle-card-flush";
        let provider: Arc<dyn rhema_core::ModelProvider> =
            Arc::new(rhema_core::MockProvider::new(std::iter::empty()));
        let config = app.agent_config(
            provider.clone(),
            ThinkingEffort::Default,
            Vec::new(),
            "test-model",
            &workspace,
            id,
        );
        let mut agent = HostAgent::new(config).expect("the host agent");
        agent.session_mut().driver_state = serde_json::json!({"environment": "keep me"});
        let slot = SessionSlot {
            transcript: agent.transcript_mirror(),
            meter: Arc::new(Mutex::new(crate::sink::SessionMeter::from_session(
                agent.session(),
            ))),
            chain_active: false,
            kind: "mock",
            namespace: "mock".to_owned(),
            provider,
            agent: Some(agent),
            model: "test-model".to_owned(),
            workspace,
            catalog_rows: Vec::new(),
            thinking: ThinkingEffort::Default,
            context_size: None,
            pricing: None,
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
        app.lock().insert(id.to_owned(), slot);
        let line = "Subagent child-1 has finished.".to_owned();
        app.runtimes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                id.to_owned(),
                Arc::new(SessionRuntime {
                    jobs: None,
                    subagents: Mutex::new(None),
                    cards: Mutex::new(Vec::new()),
                    unsaved_cards: Mutex::new(vec![AutomaticCard {
                        notice: AutomaticNotice {
                            kind: rhema_runtime_kit::monitor::AutomaticKind::Subagent,
                            text: line.clone(),
                        },
                        id: Some("child-1".to_owned()),
                        after: 0,
                    }]),
                    pending_notifications: Mutex::new(Vec::new()),
                    history_len: std::sync::atomic::AtomicUsize::new(0),
                    write_lock: Mutex::new(()),
                    checkpoint: Mutex::new(serde_json::Value::Null),
                    checkpoint_dirty: AtomicBool::new(false),
                    monitor_running: AtomicBool::new(false),
                    jobs_wiring: None,
                    vision_wiring: None,
                }),
            );

        app.flush_automatic(id);

        let saved =
            rhema_session_store_file::FileStore::scoped(&session_dir, &dir.path().join("ws"))
                .load(&rhema_session_store::SessionId::new(id).unwrap())
                .unwrap()
                .expect("the idle flush saved the session");
        assert_eq!(saved.driver_state["environment"], "keep me");
        assert_eq!(saved.driver_state["automatic_cards"][0]["text"], line);
        let sessions = app.lock();
        let slot = sessions.get(id).unwrap();
        assert!(slot.agent.is_some(), "the flush leaves the agent home");
        assert!(!slot.chain_active, "the flush leaves the session idle");
    }

    #[test]
    fn automatic_poll_routes_before_a_client_prompt_can_take_the_slot() {
        let app = App::new(AcpOptions {
            mock_replies: Some(Vec::new()),
            config: Some(rhema_config::Settings::default()),
            ..AcpOptions::default()
        });
        let id = "acp-automatic-route";
        let line = "Background job abc has finished (exit 0).".to_owned();
        let jobs = JobsHandle::stub_with_finished(vec![rhema_runtime_kit::jobs::JobFinished {
            id: "abc".to_owned(),
            command: "cargo test".to_owned(),
            exit_code: Some(0),
            line: line.clone(),
        }]);
        app.runtimes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                id.to_owned(),
                Arc::new(SessionRuntime {
                    jobs: Some(Arc::new(jobs)),
                    subagents: Mutex::new(None),
                    cards: Mutex::new(Vec::new()),
                    unsaved_cards: Mutex::new(Vec::new()),
                    pending_notifications: Mutex::new(Vec::new()),
                    history_len: std::sync::atomic::AtomicUsize::new(0),
                    write_lock: Mutex::new(()),
                    checkpoint: Mutex::new(serde_json::Value::Null),
                    checkpoint_dirty: AtomicBool::new(false),
                    monitor_running: AtomicBool::new(false),
                    jobs_wiring: None,
                    vision_wiring: None,
                }),
            );
        app.lock().insert(
            id.to_owned(),
            test_slot(&app, id, std::env::temp_dir(), true),
        );

        let poll = app.poll_automatic(id).expect("the live session");
        assert_eq!(poll.cards.len(), 1);
        let Some(Route::Run(run)) = poll.route else {
            panic!("idle automatic work routes in the poll itself");
        };
        assert_eq!(run.prompt, line);
        assert_eq!(
            run.automatic.expect("the automatic annotation").notices[0].text,
            line
        );
        assert!(
            matches!(
                app.route_prompt(id, "client".to_owned(), Vec::new(), None),
                Ok(Route::Parked)
            ),
            "the client parks behind the already-routed automatic turn"
        );
        let sessions = app.lock();
        let slot = sessions.get(id).unwrap();
        assert!(slot.chain_active);
        assert!(slot.agent.is_none());
        assert!(slot.cancel.is_some());
    }

    #[test]
    fn a_full_queue_keeps_automatic_lines_until_they_can_route() {
        let app = App::new(AcpOptions {
            mock_replies: Some(Vec::new()),
            config: Some(rhema_config::Settings::default()),
            ..AcpOptions::default()
        });
        let id = "acp-automatic-capacity";
        let line = "Background job abc has finished (exit 0).".to_owned();
        let jobs = Arc::new(JobsHandle::stub_with_finished(vec![
            rhema_runtime_kit::jobs::JobFinished {
                id: "abc".to_owned(),
                command: "cargo test".to_owned(),
                exit_code: Some(0),
                line: line.clone(),
            },
        ]));
        app.runtimes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                id.to_owned(),
                Arc::new(SessionRuntime {
                    jobs: Some(jobs.clone()),
                    subagents: Mutex::new(None),
                    cards: Mutex::new(Vec::new()),
                    unsaved_cards: Mutex::new(Vec::new()),
                    pending_notifications: Mutex::new(Vec::new()),
                    history_len: std::sync::atomic::AtomicUsize::new(0),
                    write_lock: Mutex::new(()),
                    checkpoint: Mutex::new(serde_json::Value::Null),
                    checkpoint_dirty: AtomicBool::new(false),
                    monitor_running: AtomicBool::new(false),
                    jobs_wiring: None,
                    vision_wiring: None,
                }),
            );
        let mut slot = test_slot(&app, id, std::env::temp_dir(), true);
        let agent = slot.agent.take();
        slot.chain_active = true;
        app.lock().insert(id.to_owned(), slot);
        for index in 0..MAX_QUEUED {
            assert!(matches!(
                app.route_prompt(id, format!("client {index}"), Vec::new(), None),
                Ok(Route::Parked)
            ));
        }

        let poll = app.poll_automatic(id).expect("the live session");
        assert_eq!(poll.cards.len(), 1, "the finish card is not stuck");
        assert!(poll.route.is_none());
        assert!(
            jobs.has_undelivered(),
            "the notification line remains pending at capacity"
        );

        {
            let mut sessions = app.lock();
            let slot = sessions.get_mut(id).unwrap();
            slot.queued.clear();
            slot.chain_active = false;
            slot.agent = agent;
        }
        let poll = app.poll_automatic(id).expect("the live session");
        let Some(Route::Run(run)) = poll.route else {
            panic!("the retained line routes once the session is idle");
        };
        assert_eq!(run.prompt, line);
    }

    #[test]
    fn a_removed_slot_is_never_drained() {
        let app = App::new(AcpOptions {
            mock_replies: Some(Vec::new()),
            config: Some(rhema_config::Settings::default()),
            ..AcpOptions::default()
        });
        let id = "acp-removed-slot";
        let line = "Background job abc has finished (exit 0).".to_owned();
        let jobs = Arc::new(JobsHandle::stub_with_finished(vec![
            rhema_runtime_kit::jobs::JobFinished {
                id: "abc".to_owned(),
                command: "cargo test".to_owned(),
                exit_code: Some(0),
                line: line.clone(),
            },
        ]));
        app.runtimes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                id.to_owned(),
                Arc::new(SessionRuntime {
                    jobs: Some(jobs.clone()),
                    subagents: Mutex::new(None),
                    cards: Mutex::new(Vec::new()),
                    unsaved_cards: Mutex::new(Vec::new()),
                    pending_notifications: Mutex::new(Vec::new()),
                    history_len: std::sync::atomic::AtomicUsize::new(0),
                    write_lock: Mutex::new(()),
                    checkpoint: Mutex::new(serde_json::Value::Null),
                    checkpoint_dirty: AtomicBool::new(false),
                    monitor_running: AtomicBool::new(false),
                    jobs_wiring: None,
                    vision_wiring: None,
                }),
            );

        assert!(app.poll_automatic(id).is_none());
        assert_eq!(jobs.take_finished().len(), 1);
        assert_eq!(jobs.take_notifications(), vec![line]);
    }

    #[test]
    fn a_prompt_after_cancel_survives_the_discarded_steering_buffer() {
        let app = App::new(AcpOptions {
            mock_replies: Some(Vec::new()),
            config: Some(rhema_config::Settings::default()),
            ..AcpOptions::default()
        });
        let id = "acp-post-cancel-steering";
        app.lock().insert(
            id.to_owned(),
            test_slot(&app, id, std::env::temp_dir(), true),
        );
        let Ok(Route::Run(run)) = app.route_prompt_v2(id, "first".to_owned(), Vec::new(), false)
        else {
            panic!("the first prompt runs");
        };
        let RunRoute { mut steered, .. } = *run;
        assert!(matches!(
            app.route_prompt_v2(id, "before cancel".to_owned(), Vec::new(), false),
            Ok(Route::Steered)
        ));
        app.cancel(id);
        assert!(
            matches!(
                app.route_prompt_v2(id, "after cancel".to_owned(), Vec::new(), false),
                Ok(Route::Parked)
            ),
            "post-cancel input must not join the discarded steering buffer"
        );

        let Some(ChainNext::Prompt(queued, cancelled)) = app.next_in_chain_v2(id, &mut steered)
        else {
            panic!("the post-cancel prompt dequeues");
        };
        assert_eq!(queued.prompt, "after cancel");
        assert!(!*cancelled.borrow(), "it gets a fresh cancel generation");
        assert!(
            steered.try_recv().is_err(),
            "pre-cancel steering was dropped"
        );
    }

    #[test]
    fn the_finish_drain_preserves_every_accepted_steering_prompt() {
        let app = App::new(AcpOptions {
            mock_replies: Some(Vec::new()),
            config: Some(rhema_config::Settings::default()),
            ..AcpOptions::default()
        });
        let id = "acp-steering-finish-drain";
        app.lock().insert(
            id.to_owned(),
            test_slot(&app, id, std::env::temp_dir(), true),
        );
        let Ok(Route::Run(run)) = app.route_prompt_v2(id, "first".to_owned(), Vec::new(), false)
        else {
            panic!("the first prompt runs");
        };
        let RunRoute { mut steered, .. } = *run;
        for index in 0..(MAX_QUEUED + 4) {
            assert!(matches!(
                app.route_prompt_v2(id, format!("steer {index}"), Vec::new(), false),
                Ok(Route::Steered)
            ));
        }

        let mut prompts = Vec::new();
        loop {
            match app.next_in_chain_v2(id, &mut steered) {
                Some(ChainNext::Prompt(queued, _)) => prompts.push(queued.prompt),
                Some(ChainNext::Idle) => break,
                None => panic!("the slot disappears"),
            }
        }
        let expected = (0..(MAX_QUEUED + 4))
            .map(|index| format!("steer {index}"))
            .collect::<Vec<_>>();
        assert_eq!(prompts, expected);
    }

    #[test]
    fn the_finish_drain_precedes_later_parked_prompts() {
        let app = App::new(AcpOptions {
            mock_replies: Some(Vec::new()),
            config: Some(rhema_config::Settings::default()),
            ..AcpOptions::default()
        });
        let id = "acp-steering-finish-order";
        app.lock().insert(
            id.to_owned(),
            test_slot(&app, id, std::env::temp_dir(), true),
        );
        let Ok(Route::Run(run)) = app.route_prompt_v2(id, "first".to_owned(), Vec::new(), false)
        else {
            panic!("the first prompt runs");
        };
        let RunRoute { mut steered, .. } = *run;
        assert!(matches!(
            app.route_prompt_v2(id, "accepted steer".to_owned(), Vec::new(), false),
            Ok(Route::Steered)
        ));
        assert!(matches!(
            app.route_prompt_v2(id, "/model".to_owned(), Vec::new(), true),
            Ok(Route::Parked)
        ));

        // The old generation finishes before its task receives the steer.
        let mut prompts = Vec::new();
        for _ in 0..2 {
            let Some(ChainNext::Prompt(queued, _)) = app.next_in_chain_v2(id, &mut steered) else {
                panic!("both accepted prompts dequeue");
            };
            prompts.push(queued.prompt);
        }
        assert_eq!(prompts, vec!["accepted steer", "/model"]);
    }

    #[test]
    fn a_non_steerable_generation_parks_plain_text() {
        let app = App::new(AcpOptions {
            mock_replies: Some(Vec::new()),
            config: Some(rhema_config::Settings::default()),
            ..AcpOptions::default()
        });
        let id = "acp-automatic-not-steerable";
        app.lock().insert(
            id.to_owned(),
            test_slot(&app, id, std::env::temp_dir(), true),
        );
        let Ok(Route::Run(run)) = app.route_prompt_v2(id, "/model".to_owned(), Vec::new(), true)
        else {
            panic!("the command route runs");
        };
        let RunRoute { mut steered, .. } = *run;
        assert!(matches!(
            app.route_prompt_v2(id, "user text".to_owned(), Vec::new(), false),
            Ok(Route::Parked)
        ));
        let Some(ChainNext::Prompt(queued, _)) = app.next_in_chain_v2(id, &mut steered) else {
            panic!("the parked user text dequeues");
        };
        assert_eq!(queued.prompt, "user text");
    }

    #[test]
    fn text_behind_a_parked_prompt_keeps_arrival_order() {
        let app = App::new(AcpOptions {
            mock_replies: Some(Vec::new()),
            config: Some(rhema_config::Settings::default()),
            ..AcpOptions::default()
        });
        let id = "acp-steering-behind-parked-prompt";
        app.lock().insert(
            id.to_owned(),
            test_slot(&app, id, std::env::temp_dir(), true),
        );
        let Ok(Route::Run(run)) = app.route_prompt_v2(id, "first".to_owned(), Vec::new(), false)
        else {
            panic!("the first prompt runs");
        };
        let RunRoute { mut steered, .. } = *run;
        assert!(matches!(
            app.route_prompt_v2(id, "/model".to_owned(), Vec::new(), true),
            Ok(Route::Parked)
        ));
        assert!(
            matches!(
                app.route_prompt_v2(id, "later text".to_owned(), Vec::new(), false),
                Ok(Route::Parked)
            ),
            "text must not jump ahead of an earlier parked prompt"
        );

        let mut prompts = Vec::new();
        for _ in 0..2 {
            let Some(ChainNext::Prompt(queued, _)) = app.next_in_chain_v2(id, &mut steered) else {
                panic!("both parked prompts dequeue");
            };
            prompts.push(queued.prompt);
        }
        assert_eq!(prompts, vec!["/model", "later text"]);
        assert!(steered.try_recv().is_err(), "nothing bypassed the queue");
    }

    #[test]
    fn a_dequeued_prompt_gets_a_fresh_cancel_generation() {
        let app = App::new(AcpOptions {
            mock_replies: Some(Vec::new()),
            config: Some(rhema_config::Settings::default()),
            ..AcpOptions::default()
        });
        let id = "acp-cancel-generation";
        app.lock().insert(
            id.to_owned(),
            test_slot(&app, id, std::env::temp_dir(), true),
        );
        let Ok(Route::Run(run)) = app.route_prompt(id, "first".to_owned(), Vec::new(), None) else {
            panic!("the first prompt runs");
        };
        let RunRoute {
            agent,
            cancelled: first_cancelled,
            ..
        } = *run;
        assert!(matches!(
            app.route_prompt(id, "second".to_owned(), Vec::new(), None),
            Ok(Route::Parked)
        ));
        app.put_agent(id, agent);

        let Some(ChainNext::Prompt(queued, next_cancelled)) = app.next_in_chain(id) else {
            panic!("the second prompt dequeues");
        };
        assert_eq!(queued.prompt, "second");
        app.cancel(id);
        assert!(
            *next_cancelled.borrow(),
            "cancel reaches the receiver installed at dequeue"
        );
        assert!(
            !*first_cancelled.borrow(),
            "the previous turn's sender is not reused"
        );
    }

    #[test]
    fn unwind_cleanup_waits_for_the_older_commit_write() {
        let app = Arc::new(App::new(AcpOptions {
            mock_replies: Some(Vec::new()),
            config: Some(rhema_config::Settings::default()),
            ..AcpOptions::default()
        }));
        let id = "acp-unwind-save";
        let mut slot = test_slot(&app, id, std::env::temp_dir(), true);
        slot.chain_active = true;
        app.lock().insert(id.to_owned(), slot);
        let (done_tx, done_rx) = watch::channel(false);
        app.set_inflight_save(id, Some(done_rx));
        let written = Arc::new(AtomicBool::new(false));
        let thread_written = written.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(30));
            thread_written.store(true, Ordering::Release);
            done_tx.send(true).unwrap();
        });

        drop(ChainRestore {
            app: app.clone(),
            id: Arc::from(id),
            armed: true,
        });

        assert!(
            written.load(Ordering::Acquire),
            "the slot reopens only after the older clone write lands"
        );
        assert!(!app.lock().get(id).unwrap().chain_active);
    }

    #[test]
    fn a_cancelled_generation_never_dispatches_a_command() {
        let app = mock_app();
        let id = "acp-cancelled-command";
        app.lock().insert(
            id.to_owned(),
            test_slot(&app, id, std::env::temp_dir(), true),
        );
        let (cancel, cancelled) = watch::channel(false);
        assert_eq!(
            app.dispatch_if_active(id, &cancelled, || "dispatch"),
            Some("dispatch")
        );

        cancel.send(true).unwrap();
        let called = AtomicBool::new(false);
        let dispatched = app.dispatch_if_active(id, &cancelled, || {
            called.store(true, Ordering::Release);
            "must not run"
        });
        assert!(dispatched.is_none());
        assert!(!called.load(Ordering::Acquire));
    }

    #[test]
    fn cancel_drains_job_subagent_and_recovered_notifications() {
        let app = mock_app();
        let id = "acp-cancel-feeds";
        let job_line = "Background job abc has finished (exit 0).".to_owned();
        let jobs = Arc::new(JobsHandle::stub_with_finished(vec![
            rhema_runtime_kit::jobs::JobFinished {
                id: "abc".to_owned(),
                command: "cargo test".to_owned(),
                exit_code: Some(0),
                line: job_line,
            },
        ]));
        app.runtimes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id.to_owned(), Arc::new(test_runtime(Some(jobs.clone()))));
        app.lock().insert(
            id.to_owned(),
            test_slot(&app, id, std::env::temp_dir(), true),
        );
        let runtime = app.runtime(id).expect("the runtime");
        let subagents = runtime
            .subagents
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .expect("the subagent wiring");
        subagents.note_finished(rhema_subagents::JobFinished {
            id: "child-1".to_owned(),
            name: "worker".to_owned(),
            line: "Subagent worker (child-1) has finished.".to_owned(),
        });
        runtime.queue_notification(PendingCard {
            notice: AutomaticNotice {
                kind: AutomaticKind::Subagent,
                text: "recovered notification".to_owned(),
            },
            id: Some("child-2".to_owned()),
        });

        app.cancel(id);

        let poll = app.poll_automatic(id).expect("the live session");
        assert!(poll.route.is_none(), "cancel leaves no automatic turn");
        assert_eq!(poll.cards.len(), 2, "cancel leaves display cards intact");
        assert!(jobs.take_notifications().is_empty());
        assert!(subagents.take_notifications().is_empty());
        assert!(
            runtime
                .pending_notifications
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_empty()
        );
    }

    #[test]
    fn eviction_retains_a_runtime_for_a_finish_that_arrives_late() {
        let dir = tempfile::tempdir().unwrap();
        let app = App::new(AcpOptions {
            session_dir: Some(dir.path().to_path_buf()),
            mock_replies: Some(Vec::new()),
            config: Some(rhema_config::Settings::default()),
            ..AcpOptions::default()
        });
        let oldest = "acp-eviction-0".to_owned();
        let jobs = Arc::new(JobsHandle::stub(Vec::new()));
        for index in 0..=MAX_SLOTS {
            let id = format!("acp-eviction-{index}");
            if index == 0 {
                app.runtimes
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(id.clone(), Arc::new(test_runtime(Some(jobs.clone()))));
            }
            app.lock().insert(
                id.clone(),
                test_slot(&app, &id, dir.path().to_path_buf(), true),
            );
        }
        app.lock()
            .get_mut(&oldest)
            .expect("the oldest slot")
            .last_used = std::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(60))
            .expect("the instant is representable");

        app.evict_idle();

        assert_eq!(app.lock().len(), MAX_SLOTS);
        assert!(!app.lock().contains_key(&oldest));
        assert!(app.has_runtime(&oldest), "the feed survives its slot");
        let line = "Background job late has finished (exit 0).".to_owned();
        jobs.note_finished(rhema_runtime_kit::jobs::JobFinished {
            id: "late".to_owned(),
            command: "cargo test".to_owned(),
            exit_code: Some(0),
            line: line.clone(),
        });
        assert!(app.poll_automatic(&oldest).is_none());
        assert!(jobs.has_undelivered(), "the late finish is not drained");

        app.lock().insert(
            oldest.clone(),
            test_slot(&app, &oldest, dir.path().to_path_buf(), true),
        );
        let poll = app.poll_automatic(&oldest).expect("the reloaded slot");
        assert_eq!(poll.cards.len(), 1);
        let Some(Route::Run(run)) = poll.route else {
            panic!("the retained finish routes after the slot returns");
        };
        assert_eq!(run.prompt, line);
    }

    #[test]
    fn recovered_subagent_card_dedupes_by_child_and_keeps_its_notification() {
        let app = mock_app();
        let id = "acp-recovered-dedupe";
        app.runtimes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id.to_owned(), Arc::new(test_runtime(None)));
        let child =
            rhema_session_store::SessionId::new("parent.sub-0000000000000000-0000").unwrap();
        let payload = rhema_subagents::Payload {
            child: child.clone(),
            def: "worker".to_owned(),
            prompt: "work".to_owned(),
            model: None,
        };
        let mut session = Session::default();
        let record = rhema_submissions::submit(
            &mut session,
            rhema_submissions::KindName::new("subagent").unwrap(),
            serde_json::to_value(payload).unwrap(),
            1,
        )
        .unwrap();
        record_automatic_cards(
            &mut session,
            vec![AutomaticCard {
                notice: AutomaticNotice {
                    kind: AutomaticKind::Subagent,
                    text: "durable wording".to_owned(),
                },
                id: Some(child.to_string()),
                after: 0,
            }],
        );
        let changes = [rhema_submissions::Change::Recovered {
            id: record.id,
            kind: record.kind,
            to: rhema_submissions::Status::Done,
        }];

        app.announce_changes(id, std::path::Path::new("/ws"), &session, &changes);
        app.lock().insert(
            id.to_owned(),
            test_slot(&app, id, std::env::temp_dir(), true),
        );
        let poll = app.poll_automatic(id).expect("the live session");

        assert!(
            poll.cards.is_empty(),
            "the durable display card is not repeated"
        );
        let Some(Route::Run(run)) = poll.route else {
            panic!("the recovered model notification remains pending");
        };
        let line = format!("Subagent worker ({child}) has finished.");
        assert_eq!(run.prompt, line);
        assert_eq!(
            run.automatic.expect("the automatic annotation").notices[0].text,
            line
        );
    }

    #[test]
    fn cards_keep_their_drain_offsets_when_one_save_persists_them() {
        let dir = tempfile::tempdir().unwrap();
        let session_dir = dir.path().join("sessions");
        let app = App::new(AcpOptions {
            session_dir: Some(session_dir.clone()),
            mock_replies: Some(Vec::new()),
            config: Some(rhema_config::Settings::default()),
            ..AcpOptions::default()
        });
        let id = "acp-drain-offsets";
        app.lock().insert(
            id.to_owned(),
            test_slot(&app, id, dir.path().to_path_buf(), true),
        );
        let runtime = app.runtime(id).expect("the runtime");
        {
            let mut sessions = app.lock();
            let agent = sessions.get_mut(id).unwrap().agent.as_mut().unwrap();
            agent
                .session_mut()
                .history
                .push(rhema_core::Message::text(rhema_core::Role::User, "one"));
        }
        runtime.cards.lock().unwrap().push(PendingCard {
            notice: AutomaticNotice {
                kind: AutomaticKind::Job,
                text: "first".to_owned(),
            },
            id: Some("job-1".to_owned()),
        });
        assert_eq!(app.poll_automatic(id).unwrap().cards.len(), 1);

        {
            let mut sessions = app.lock();
            let agent = sessions.get_mut(id).unwrap().agent.as_mut().unwrap();
            agent.session_mut().history.push(rhema_core::Message::text(
                rhema_core::Role::Assistant,
                "two",
            ));
        }
        runtime.cards.lock().unwrap().push(PendingCard {
            notice: AutomaticNotice {
                kind: AutomaticKind::Job,
                text: "second".to_owned(),
            },
            id: Some("job-2".to_owned()),
        });
        assert_eq!(app.poll_automatic(id).unwrap().cards.len(), 1);

        app.flush_automatic(id);

        let saved = rhema_session_store_file::FileStore::scoped(&session_dir, dir.path())
            .load(&rhema_session_store::SessionId::new(id).unwrap())
            .unwrap()
            .expect("the saved session");
        let cards = stored_automatic_cards(&saved).expect("the card log");
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].after, 1);
        assert_eq!(cards[1].after, 2);
        assert_eq!(cards[0].text, "first");
        assert_eq!(cards[1].text, "second");
        assert_eq!(cards[0].id.as_deref(), Some("job-1"));
        assert_eq!(cards[1].id.as_deref(), Some("job-2"));
    }

    #[test]
    fn checked_out_cards_use_each_published_history_offset() {
        let dir = tempfile::tempdir().unwrap();
        let session_dir = dir.path().join("sessions");
        let app = App::new(AcpOptions {
            session_dir: Some(session_dir.clone()),
            mock_replies: Some(Vec::new()),
            config: Some(rhema_config::Settings::default()),
            ..AcpOptions::default()
        });
        let id = "acp-checked-out-offsets";
        app.lock().insert(
            id.to_owned(),
            test_slot(&app, id, dir.path().to_path_buf(), true),
        );
        let runtime = app.runtime(id).expect("the runtime");
        let (mut agent, _) = app.take_agent(id).expect("the checked-out agent");
        for (index, offset) in [1, 3].into_iter().enumerate() {
            runtime.history_len.store(offset, Ordering::Release);
            runtime.cards.lock().unwrap().push(PendingCard {
                notice: AutomaticNotice {
                    kind: AutomaticKind::Job,
                    text: format!("card-{index}"),
                },
                id: Some(format!("job-{index}")),
            });
            assert_eq!(app.poll_automatic(id).unwrap().cards.len(), 1);
        }
        for index in 0..3 {
            agent.session_mut().history.push(rhema_core::Message::text(
                rhema_core::Role::User,
                format!("message-{index}"),
            ));
        }

        app.save(id, agent.session_mut()).unwrap();

        let saved = rhema_session_store_file::FileStore::scoped(&session_dir, dir.path())
            .load(&rhema_session_store::SessionId::new(id).unwrap())
            .unwrap()
            .expect("the saved session");
        let cards = stored_automatic_cards(&saved).expect("the card log");
        assert_eq!(
            cards.iter().map(|card| card.after).collect::<Vec<_>>(),
            vec![1, 3]
        );
        assert_eq!(cards[0].text, "card-0");
        assert_eq!(cards[1].text, "card-1");
    }

    #[test]
    fn session_runtimes_are_reused_without_sharing_shell_state() {
        let app = App::new(AcpOptions {
            mock_replies: Some(Vec::new()),
            config: Some(rhema_config::Settings::default()),
            ..AcpOptions::default()
        });
        let workspace = std::env::temp_dir();
        let config = |session: &str| {
            app.agent_config(
                Arc::new(rhema_core::MockProvider::new(std::iter::empty())),
                ThinkingEffort::Default,
                Vec::new(),
                "test-model",
                &workspace,
                session,
            )
        };
        let first = config("acp-session-first");
        let second = config("acp-session-second");
        let first_again = config("acp-session-first");
        let staging =
            |config: &HostAgentConfig| config.shell_env[rhema_bash::vision::VAR_STAGING].clone();
        assert_ne!(staging(&first), staging(&second));
        assert_eq!(staging(&first), staging(&first_again));
        assert!(Arc::ptr_eq(
            &app.runtime_for("acp-session-first"),
            &app.runtime_for("acp-session-first")
        ));
        assert!(!Arc::ptr_eq(
            &app.runtime_for("acp-session-first"),
            &app.runtime_for("acp-session-second")
        ));
        if let (Some(first_jobs), Some(second_jobs)) = (
            first.shell_env.get(rhema_bash::jobs::VAR_SESSION_FILE),
            second.shell_env.get(rhema_bash::jobs::VAR_SESSION_FILE),
        ) {
            assert_ne!(first_jobs, second_jobs);
            assert_eq!(
                std::fs::read_to_string(first_jobs).unwrap(),
                "acp-session-first"
            );
            assert_eq!(
                std::fs::read_to_string(second_jobs).unwrap(),
                "acp-session-second"
            );
        }
    }
}

//! The application state machine: screens, transitions, and the routing of
//! keypresses and UI events. Pure logic, effects that touch the network
//! or spawn turns are returned to the runner (`crate::run`), which owns
//! the runtime and the terminal.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::store::Config;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use rhema_core::{
    AgentError, Content, Image, Message, ModelOutput, ModelProvider, Session, StopReason, ToolCall,
    Usage,
};
use rhema_host_agent::{HostAgent, HostAgentConfig, HostAgentError};
use rhema_provider::{Allowance, ModelCard};

use crate::approval::ApprovalAnswerer;
use crate::args::SandboxChoice;
use crate::events::{CatalogFailure, FetchWhy, OwnedEvent, ResumedLoad, UiEvent};
use crate::onboarding::{OnboardingAction, OnboardingScreen};
use crate::screens::{
    AddInstanceDialog, ChatAction, ChatState, ModelPickerAction, ModelPickerStatus, PickerScreen,
    ProfileAction, ProfileScreen, ProviderUsage, ProviderUsageStatus, SettingsAction,
    SettingsScreen, SettingsSection, SkillRow, SkillSource,
};
use crate::store::ConfigStore;
use crate::transcript::Transcript;

mod input;
mod lifecycle;
mod model;
mod profiles;
pub(crate) mod selection;
mod session;
mod settings;
mod setup;

pub use setup::{
    AppSetup, Backend, Candidate, Effect, OnboardingHit, RunOptions, Screen, SettingsHit,
};
pub(crate) use setup::{
    NO_PROVIDER_HELP, context_tokens, decision_shell, jobs_shell, kit_for_shell, search_shell,
    startup_profile, startup_sandbox, subagent_providers, vision_shell,
};
use setup::{estimate_history_tokens, profile_sandbox, session_agent_config, skill_rows};

/// A `/switch` pick: the provider, instance, and model this session
/// runs without the profile storing them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionModel {
    /// The provider's config name, the spelling `Backend` answers to.
    pub provider: String,
    /// The instance the pick came from, when the catalog named one.
    pub instance: Option<String>,
    /// The model id.
    pub model: String,
}

/// One account-usage fetch the runner must start.
pub(crate) struct ProviderUsageFetch {
    pub(crate) profile: String,
    pub(crate) instance: String,
    pub(crate) request: u64,
    pub(crate) backend: Backend,
}

/// The whole application state.
pub struct App {
    /// Config persistence seam.
    pub store: Arc<dyn ConfigStore>,
    /// The secret store logins place keys in; `None` keeps them in the file.
    pub secrets: Option<Arc<dyn rhema_config::secrets::SecretStore>>,
    /// The config as currently held; mutations persist through `store`.
    pub config: Config,
    /// The backend resolved at login (or startup), if any.
    pub backend: Option<Backend>,
    /// Steered nudges that raced a turn's finish and wait their turn:
    /// one `StartTurn` leaves per turn finish (the dispatch takes the
    /// agent once), so the rest chain through each finish. The
    /// transcript showed every one as a sent user line at submit time;
    /// this queue is the promise they reach the model in that order.
    pending_prompts: std::collections::VecDeque<String>,
    /// The sandbox-owned MCP config: the settings page's entries and
    /// the `mcp prompt` section the model sees.
    pub(crate) mcp: crate::mcp_config::McpStore,
    /// The placed kit files this app owns. Dropping the app removes
    /// their init directories.
    pub(crate) kits: crate::kits::Registry,
    /// The provider behind the backend.
    pub provider: Option<Arc<dyn ModelProvider>>,
    /// The startup flags.
    pub options: RunOptions,
    /// The home directory, when the environment names one: the footer
    /// trims it (and its `Documents`) off the workspace path it shows.
    /// `HOME` answers first, `USERPROFILE` second, the way every other
    /// home-derived path in the tree resolves it.
    pub home: Option<PathBuf>,
    /// The machine-global config root the settings pages discover
    /// under: the setup's home when one is given, else the
    /// environment's own resolution.
    config_root: Option<PathBuf>,
    /// The active backend's subscription allowance, when one was
    /// fetched: the backend's config name rides along, so a report of a
    /// backend the session has since left never shows. A failed fetch
    /// clears the badge, a stale figure reads as truth.
    pub subscription: Option<(&'static str, Option<Allowance>)>,
    /// Account usage for every saved login, keyed by profile and instance.
    pub(crate) provider_usage: BTreeMap<(String, String), ProviderUsage>,
    /// The next request number a provider-usage fetch receives.
    pub(crate) provider_usage_seq: u64,
    /// The profile this session runs under: the `--profile` flag over the
    /// stored active profile. `/profile` switches it mid-session.
    pub session_profile: Option<String>,
    /// The model `/switch` chose for this session alone: it overrides
    /// the session profile's stored model while the process runs and
    /// never reaches the config. A `/model` pick, a profile switch, or
    /// an instance change clears it, the stored choice is the session's
    /// again.
    pub session_model: Option<SessionModel>,
    /// The starting session, used when the first agent is built.
    pub session: Session,
    /// The current screen.
    pub screen: Screen,
    /// Cached model catalog, shared with the picker when it opens: every
    /// logged-in provider's models, each tagged with its provider.
    pub models: Vec<crate::screens::CatalogModel>,
    /// Whether the live agent masks image blocks, the catalog's vision
    /// verdict for the running model. A catalog that lands after the
    /// agent was built clears it through `sync_vision_verdict`.
    pub(crate) applied_vision: bool,
    /// A provider was added since the last catalog fetch: the picker
    /// must refresh before it lists, even when the cache is not empty.
    pub catalog_stale: bool,
    /// Providers whose last catalog fetch timed out, by provider name.
    /// Kept across screens: a bootstrap failure usually lands on the
    /// chat, long before the picker opens.
    pub catalog_unavailable: Vec<&'static str>,
    /// Providers whose last catalog fetch failed with their own error,
    /// by provider name.
    pub catalog_failed: Vec<&'static str>,
    /// The last provider error a fetch reported, kept for the page that
    /// has nothing to list: its rows give way to this text.
    pub catalog_error: Option<String>,
    /// A catalog fetch is out right now: the page that comes up waits on
    /// it instead of asking again for the same answers.
    pub catalog_inflight: bool,
    /// The agent; `None` while a turn runs (the turn task owns it).
    pub agent: Option<HostAgent>,
    /// The session's background shells, as the strip draws them: a
    /// snapshot the subscription replaces, read fresh on every redraw.
    /// `None` on a machine without the backend, and in a sandbox session,
    /// whose jobs run where this process cannot see them.
    pub jobs: Option<crate::jobs::JobsHandle>,
    /// The tag this conversation's jobs carry: its checkpoint id, stable
    /// across a restart and reloaded by `/resume`.
    pub jobs_tag: String,
    /// The subagent job registry the current agent's tool resolver
    /// starts jobs into, the wire's handle, replaced at every agent
    /// rebuild, exactly when the old registry dies with its agent. The
    /// status strip renders one live line per job from it.
    pub subagents: Option<rhema_subagents::SubagentHandle>,
    /// The turn lifecycle: what the keyboard, the renderer, and the
    /// status tracker need while the agent is out with a task.
    pub turn: TurnState,
    /// The chat transcript.
    pub transcript: Transcript,
    /// Token accounting of the last finished turn, kept current during
    /// one by the provider's live tally: the gauge moves as the turn
    /// streams, not only when it ends.
    pub usage: Option<Usage>,
    /// The compaction benchmark from the last turn that ran with an
    /// agent present: request counts, flushes, and the prompt-cache
    /// hit rate the providers reported.
    pub transcript_stats: Option<rhema_transcript::TranscriptStats>,
    /// Accumulated cost of the session in USD, summed per model call
    /// from the pricing of the model that made it: the parent's steps
    /// and the background subagents' steps both count. Calls on
    /// unpriced models add nothing.
    pub session_cost: f64,
    /// The shared accounting the turn task's commit hook and final
    /// checkpoint read while the agent is away: the UI thread writes
    /// cost and usage into it as events land, the turn task prices its
    /// own steps and streams as they emit, and every checkpoint stamps
    /// the latest copy.
    pub(crate) accounting: crate::sessions::CheckpointAccounting,
    /// The last turn's error, shown in the status line until the next
    /// submit.
    pub error: Option<String>,
    /// Whether the failed turn can be re-run: the last finished turn
    /// errored and nothing has run since. A submit, a cancel, a success,
    /// and a conversation change (`/clear`, `/resume`) clear it, the
    /// request `/retry` re-issues must be the last thing this
    /// conversation did. An agent rebuild keeps it on purpose: a model,
    /// instance, or profile switch carries the same conversation, and
    /// "switch then retry" is half the point.
    pub retryable: bool,
    /// The quit confirmation overlay is up.
    pub confirm_quit: bool,
    /// The gateway add-on question that follows a provider login:
    /// decision models first, then web search where the gateway serves
    /// it. `y` adds the companion instance, `n` skips it.
    pub provider_followup: Option<crate::screens::ProviderFollowUp>,
    /// The cancel handle of the running login flow; `None` while idle.
    /// Dropping it ends the flow task, the watch receiver errors out,
    /// exactly what Esc and a completed flow both want.
    pub login_cancel: Option<tokio::sync::watch::Sender<bool>>,
    /// The file this conversation persists to: `--resume`'s own file, a
    /// resumed-through-/resume file, or the fresh name the runner
    /// allocated. The exit save updates it in place instead of growing a
    /// second entry, and every turn checkpoints into it as its streams
    /// land. `None` once /clear drops the conversation, the next turn
    /// allocates a new file for what follows.
    pub session_file: Option<PathBuf>,
    /// The sessions cache /clear backs the outgoing conversation up
    /// into and allocates the next conversation's file under, when the
    /// setup named one (the test isolation seam); `None` reads the
    /// environment through `sessions::base_dir`.
    sessions_base: Option<PathBuf>,
    /// Set by the runner to end the event loop.
    pub should_quit: bool,
    /// The resolved design tokens every render pass reads.
    pub theme: crate::palette::Theme,
    /// The resolved footer glyphs every render pass reads.
    pub icons: &'static crate::icons::Icons,
    /// The chat input state.
    pub chat: ChatState,
    /// The clickable rects of the settings screen, re-registered by
    /// every frame's render and matched against click positions.
    pub settings_hits: Vec<(ratatui::layout::Rect, SettingsHit)>,
    /// The same for the onboarding wizard's rail.
    pub onboarding_hits: Vec<(ratatui::layout::Rect, OnboardingHit)>,
    /// The transcript render's row cache: wrapped rows per block,
    /// invalidated by width, theme, the transcript's watermark, and
    /// the transcript's generation.
    pub(crate) transcript_cache: crate::ui::WrapCache,
    /// The transcript's generation: every assignment of a fresh
    /// transcript bumps it, and the wrap cache holds only for the
    /// generation it filled under. A rebuilt transcript shares no
    /// history with the cache's blocks, whatever their shapes say, so
    /// the generation, not a dirty watermark, is what retires them.
    pub(crate) transcript_epoch: u64,
    /// The transcript's last drawn frame: its rect and plain rows, the
    /// cells a mouse selection maps onto.
    pub(crate) transcript_view: selection::TranscriptView,
    /// The selection over the transcript, while one is in flight or was
    /// just copied. Keys other than the copy shortcut, the wheel, and a
    /// fresh click clear it.
    pub(crate) selection: Option<selection::Selection>,
    /// Whether the left button is dragging the transcript's scroll rail
    /// rather than selecting text.
    pub(crate) rail_drag: bool,
    /// The link opener a click on a markdown link calls. The default
    /// hands the URL to the desktop browser; a test swaps in a recorder
    /// so a click does not launch anything.
    pub(crate) url_opener: Box<dyn Fn(&str) -> bool + Send>,
    /// The system clipboard's write, the copy receipt's first half.
    /// A seam like the url opener's, so a test can state a write that
    /// found nothing without touching a desktop clipboard.
    pub(crate) clipboard_write: Box<dyn Fn(&str) -> bool + Send>,
    /// The terminal identity query, the copy receipt's second half.
    /// A seam for the same reason; the answer caches under
    /// [`App::terminal_identity`].
    pub(crate) osc52_probe: Box<dyn Fn() -> Option<String> + Send>,
    /// The terminal's XTVERSION name, asked once and kept: `None`
    /// before the first copy asks, `Some(None)` when nothing answered,
    /// `Some(Some(name))` with the name.
    pub(crate) terminal_identity: Option<Option<String>>,
    /// The session's assembled sandbox, when `bash` runs on one:
    /// `None` is the local fast path, every agent build applies this
    /// when set, so a mid-session rebuild never drops it.
    pub sandboxed: Option<crate::sandbox::Sandboxed>,
    /// The machine half of the availability probe: the facts the
    /// offered set re-derives from at every profile switch, without
    /// paying the CLI probes again.
    pub sandbox_machines: crate::sandbox::SandboxMachines,
    /// The MCP server names this session muted, seeded from the
    /// config's `disabled_mcp_servers`, the skills set's twin, a
    /// config field since the wire landed. The toggle writes both
    /// this live copy and the config.
    pub disabled_mcp_servers: std::collections::BTreeSet<String>,
    /// What this machine offers the session's current profile: the
    /// picker's rows and the select path's availability gate. Derived
    /// from the machine facts at startup and re-derived at every
    /// profile switch, ssh answers on the profile's own section, not
    /// the machine's alone.
    pub sandbox_offered: crate::sandbox::SandboxAvailability,
    /// The sandbox assembly in flight, if any: the picker's choice is
    /// being stood up off the UI thread. Turns and further switches
    /// wait for it; the answer arrives as `UiEvent::SandboxAssembled`.
    pub assembling: Option<SandboxChoice>,
    /// The `/resume` pick currently loading: the newest request owns
    /// the landing, and a result for any path but this one is stale —
    /// a second pick superseded it mid-load. Cleared when its load
    /// lands, whatever the landing then finds.
    pub resume_pending: Option<std::path::PathBuf>,
    /// The `/resume` listing in flight: its request id. A listing for
    /// any other id is stale; the screen was opened again since.
    pub resume_listing: Option<u64>,
    /// The last listing id handed out, so a reopening screen never
    /// mistakes an older listing for its own.
    resume_list_seq: u64,
    /// The cache root the open picker lists, so `ctrl-a` can list the
    /// same root across every workspace.
    resume_base: Option<std::path::PathBuf>,
    /// A rebuild a running turn's checkout ate, with the stamp it
    /// asked for: mid-turn settings toggles promised their rebuild
    /// for the turn's end, and only the turn's finish runs it — the
    /// flag is that promise, drained when the agent returns.
    pub deferred_rebuild: Option<bool>,
    /// The self-update state: what the version check and the install
    /// run last reported. Outlives the settings screen, the opener
    /// syncs it into the Update page, and every result syncs it back.
    pub update: crate::screens::UpdatePage,
    /// The probed tools this machine misses, the startup strip's feed.
    /// Set at construction and at every re-assembly, a rebuild
    /// re-probes, so installing a tool and switching the model clears
    /// the strip alike. Rendered while the conversation has not
    /// started: once it has, the model's own environment section
    /// carries the fact and the strip would be an echo.
    pub missing_tools: Vec<String>,
    /// Where the current screen draws the logo, when it does: the
    /// onboarding welcome step and the settings About page. The runner
    /// places the terminal-graphics image there after the frame, and
    /// clears it when the rect goes away. `None` on every other screen.
    pub logo_rect: Option<ratatui::layout::Rect>,
    /// The prompt card's pieces the frame recorded, in screen cells:
    /// the runner diffs them against the graphics layer's placements
    /// after the draw, exactly like [`Self::logo_rect`]. Empty unless
    /// [`Self::card_graphics`] holds.
    pub(crate) bubble_pieces: Vec<crate::ui::BubblePiece>,
    /// The cell the input's cursor showed at, when the frame showed
    /// one: the graphics placements move the terminal cursor to their
    /// anchors, and the runner puts it back.
    pub(crate) cursor_anchor: Option<ratatui::layout::Position>,
    /// Whether the terminal draws the kitty graphics protocol. Fixed
    /// at startup; rendering stays environment-blind and reads this.
    pub graphics: bool,
    /// Whether the terminal draws the prompt card through the graphics
    /// protocol: the protocol is there, the palette has a card color,
    /// and the terminal honors the text layer, kitty and Ghostty
    /// place images under text, WezTerm draws them over it, so there
    /// the card stays off and the frame keeps its see-through
    /// interior. Fixed at startup with [`Self::graphics`].
    pub(crate) card_graphics: bool,
}

/// How many steered nudges may sit queued between the turn's step
/// boundaries. The channel is bounded: nothing drains it mid-step, and
/// a held key under repeat fires submits faster than any step, a full
/// queue refuses the nudge instead of pinning an unbounded buffer.
pub(crate) const STEER_QUEUE_CAP: usize = 64;

/// The lifecycle state of the turn the UI thread handed to a task. The
/// agent comes back in a `TurnFinished` or `TurnCancelled` event; this is
/// what the keyboard, the renderer, and the status tracker need until
/// then. Between turns everything rests at its `TurnState::idle` default.
pub struct TurnState {
    /// Whether a turn is in flight.
    pub running: bool,
    /// When the turn started, for the elapsed-time indicator.
    pub started_at: Option<std::time::Instant>,
    /// The cancel flag of the running turn; the task watches the
    /// receiver. The runner creates the pair at submit.
    pub cancel: Option<tokio::sync::watch::Sender<bool>>,
    /// The steering channel of the running turn: a submit while the turn
    /// runs lands here, and the task interrupts the in-flight step with
    /// it. The task returns the receiver in its final event, so a message
    /// sent in the finishing race sits buffered there instead of
    /// vanishing. `None` while no turn runs.
    steer: Option<tokio::sync::mpsc::Sender<String>>,
    /// The tool call currently awaiting the user's answer.
    pub pending_approval: Option<ToolCall>,
    /// Every future approval request is declined without a modal (the
    /// turn is being cancelled; nothing more may ask).
    pub decline_all: bool,
    /// The approval answer channel; `None` while no turn runs, making
    /// any late answer a no-op.
    answers: Option<ApprovalAnswerer>,
    /// A command is executing while the turn runs; `false` while the
    /// model itself is streaming, thinking.
    pub processing: bool,
    /// The running turn's reasoning trace, tail only: the status strip
    /// previews its last rows, and it clears the moment real output
    /// starts. Never part of the transcript or the session history.
    pub thinking: String,
    /// The running command's output, tail only: the status strip
    /// previews its completed lines while the command runs, and the
    /// whole text lands with the tool result. Never part of the
    /// transcript or the session history.
    pub tool_output: String,
    /// When the running command's first output chunk landed: the
    /// preview stays hidden until the command has earned it, a second
    /// of runtime or a second line.
    pub tool_output_at: Option<std::time::Instant>,
    /// The provider retry wait in flight, if one was announced: a
    /// transient failure happened and the ladder is counting down to
    /// the next attempt. Any further event ends it, the next attempt
    /// is speaking, and `finished` clears it with the rest.
    pub retry_wait: Option<TurnRetryWait>,
}

/// A provider retry wait the status strip counts down: one announced
/// wait, carried from the engine's event to the next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnRetryWait {
    /// The failed attempt's error text.
    pub error: String,
    /// When the next attempt fires; the strip counts down to it.
    pub deadline: std::time::Instant,
    /// One-based number of the attempt that just failed.
    pub attempt: u32,
    /// Total attempts the policy will spend.
    pub total: u32,
}

impl TurnState {
    /// The state between turns.
    fn idle() -> Self {
        Self {
            running: false,
            started_at: None,
            cancel: None,
            steer: None,
            pending_approval: None,
            decline_all: false,
            answers: None,
            processing: false,
            thinking: String::new(),
            tool_output: String::new(),
            tool_output_at: None,
            retry_wait: None,
        }
    }

    /// A turn was accepted: the clock starts in the thinking phase, the
    /// approval answer channel is wired, and the previous turn's residue
    /// (a stale modal, a preview buffer) is gone.
    fn running(
        cancel: tokio::sync::watch::Sender<bool>,
        steer: tokio::sync::mpsc::Sender<String>,
        answers: Option<ApprovalAnswerer>,
    ) -> Self {
        Self {
            running: true,
            started_at: Some(std::time::Instant::now()),
            cancel: Some(cancel),
            steer: Some(steer),
            answers,
            ..Self::idle()
        }
    }

    /// The turn is over, finished or cancelled: one reset for both, so
    /// they cannot drift.
    fn finished(&mut self) {
        self.running = false;
        self.started_at = None;
        self.cancel = None;
        self.steer = None;
        self.processing = false;
        self.thinking.clear();
        self.retry_wait = None;
        self.decline_all = false;
        self.pending_approval = None;
        self.answers = None;
    }

    /// Answers the pending approval and clears the modal; without a
    /// listening turn task, a no-op.
    fn answer(&mut self, approved: bool) {
        if let Some(answers) = &self.answers {
            answers.answer(approved);
        }
        self.pending_approval = None;
    }

    /// Appends one reasoning piece to the preview buffer, keeping only
    /// the tail: the status strip shows at most a few wrapped rows, so
    /// older reasoning has no screen to live on.
    fn push_thinking(&mut self, delta: &str) {
        const TAIL_CAP: usize = 2048;
        self.thinking.push_str(delta);
        if self.thinking.len() > TAIL_CAP {
            let mut cut = self.thinking.len() - TAIL_CAP;
            while !self.thinking.is_char_boundary(cut) {
                cut += 1;
            }
            self.thinking.drain(..cut);
        }
    }

    /// Appends one output chunk of the running command to the tool
    /// preview buffer, tail-capped like the reasoning buffer; the first
    /// chunk starts the reveal clock.
    fn push_tool_output(&mut self, chunk: &str) {
        const TAIL_CAP: usize = 2048;
        if self.tool_output_at.is_none() {
            self.tool_output_at = Some(std::time::Instant::now());
        }
        self.tool_output.push_str(chunk);
        if self.tool_output.len() > TAIL_CAP {
            let mut cut = self.tool_output.len() - TAIL_CAP;
            while !self.tool_output.is_char_boundary(cut) {
                cut += 1;
            }
            self.tool_output.drain(..cut);
        }
    }

    /// The running command's preview goes: its result landed, or the
    /// next call started.
    fn clear_tool_output(&mut self) {
        self.tool_output.clear();
        self.tool_output_at = None;
    }
}

/// One keypress routed to the active screen.
enum Routed {
    Onboarding(OnboardingAction),
    /// `/switch`'s full-screen model picker.
    Picker(ModelPickerAction),
    Profile(ProfileAction),
    Resume(crate::screens::ResumeAction),
    Settings(SettingsAction),
    Chat(ChatAction),
}

impl App {
    /// Builds the app and its initial screen. Errors only when a stored
    /// model should open the chat but the agent cannot be built.
    ///
    /// The first screen is the onboarding wizard when the runner says
    /// this is a first run (`setup.onboard`), and the chat in every
    /// other case, including a config with no usable backend or no
    /// stored model: the footer names what is missing in red, the
    /// commands to fix it are one keystroke away, and nothing gates the
    /// session behind a login screen.
    pub fn new(setup: AppSetup) -> Result<Self, HostAgentError> {
        let mut session = setup.session;
        let sessions_base = setup
            .sessions_base
            .clone()
            .or_else(|| crate::sessions::base_dir().ok());
        let startup_workspace = crate::args::canonical(&setup.options.workspace);
        // The settings that apply to this session's profile are computed
        // on demand (they change when the model switches or a login lands).
        let mut agent = None;
        let mut subagents_handle = None;
        let mut missing: Vec<String> = Vec::new();
        // Startup reads straight off the config: App::effective exists on
        // the struct, which does not exist yet.
        let effective = setup.config.effective(setup.options.profile.as_deref());
        let rhema_home = match setup.home.clone() {
            Some(home) => Some(rhema_config::Home::under_home(&home)),
            None => rhema_config::Home::discover().ok(),
        };
        let config_root = rhema_home.as_ref().map(|home| home.config.clone());
        // A local session holds `gob events`; a sandboxed one polls
        // its own listing, because the daemon is behind the backend.
        // Spawned before the screen builds, so the first session's
        // config chains the feed's steering with the subagent
        // registry's.
        //
        // The tag is the conversation's: the file its turns checkpoint
        // to, which is `--save` when given and the allocated session
        // otherwise (the same preference `checkpoint_target` makes).
        let checkpoint = setup
            .options
            .save
            .clone()
            .or_else(|| setup.checkpoint.clone());
        let jobs_tag = checkpoint
            .as_deref()
            .and_then(crate::jobs::tag_from_path)
            .unwrap_or_else(crate::jobs::fallback_tag);
        let jobs = match &setup.sandboxed {
            None => crate::jobs::JobsHandle::spawn(jobs_tag.clone()),
            Some(assembled) => assembled.spawn_jobs_handle(
                &jobs_tag,
                setup
                    .options
                    .profile
                    .as_deref()
                    .unwrap_or(rhema_config::DEFAULT_PROFILE),
            ),
        };
        // A session that came from a file may hold work the last process
        // left running. Loading tells the truth and starts nothing:
        // adopt from the children and the daemon, settle what the crash
        // left, and write once when that changed anything.
        let mut startup_changes = Vec::new();
        if !session.history.is_empty() {
            let kinds = Self::kinds_for(
                sessions_base.as_deref(),
                &startup_workspace,
                &jobs_tag,
                jobs.as_ref().is_some_and(|jobs| !jobs.is_remote()),
            );
            match rhema_submissions::reconcile(&mut session, &kinds, rhema_submissions::now()) {
                Ok(changes) => {
                    if !changes.is_empty()
                        && let Some(path) = &checkpoint
                        && let Err(err) =
                            crate::sessions::write_session_keeping_accounting(path, &session)
                    {
                        eprintln!(
                            "rhema-code: warning: the reconciled session was not saved: {err}"
                        );
                    }
                    startup_changes = changes;
                }
                Err(err) => {
                    eprintln!(
                        "rhema-code: warning: the submission ledger could not be read: {err}"
                    );
                }
            }
        }
        let startup_saved = crate::sessions::UsageStats::from_session(&session);
        let startup_cost = session.cost_usd;
        let transcript = Transcript::from_history(&session.history);
        // The MCP config belongs to the sandbox, not the host profile:
        // a mounted sandbox's store reads the shared runtime root, the
        // local session's reads `~/.config/rhema/mcp/config.json`.
        let mut mcp = match &setup.sandboxed {
            Some(sandboxed) => sandboxed.mcp().clone(),
            None => crate::mcp_config::McpStore::local(
                rhema_home.as_ref(),
                &setup.config.disabled_mcp_servers,
            ),
        };
        let muted_before = mcp.env.get("MCP_DISABLED").cloned().unwrap_or_default();
        mcp.set_disabled(setup.config.disabled_mcp_servers.clone());
        if muted_before != mcp.env.get("MCP_DISABLED").cloned().unwrap_or_default() {
            mcp.reprobe();
        }
        let kits = crate::kits::Registry::new();
        let screen = if setup.onboard {
            let workspace = crate::args::canonical(&setup.options.workspace);
            let agents = rhema_home.as_ref().map(|home| home.agents_skills());
            let skills = skill_rows(
                agents.as_deref(),
                config_root
                    .as_deref()
                    .map(|root| root.join("skills"))
                    .as_deref(),
                &workspace,
                &setup.config.skills_disabled,
            );
            Screen::Onboarding(Box::new(OnboardingScreen::new(
                skills,
                setup
                    .options
                    .profile
                    .clone()
                    .unwrap_or_else(|| rhema_config::DEFAULT_PROFILE.to_owned()),
                setup.config.profiles.clone(),
                setup.backend.is_some(),
                effective.clone(),
            )))
        } else {
            match (&setup.backend, &effective.model) {
                (Some(_), Some(_)) => {
                    let provider = setup
                        .backend
                        .as_ref()
                        .map(Backend::provider)
                        .ok_or(AgentError::MissingProvider)?;
                    let (agent_config, subagents, missing_tools) = session_agent_config(
                        &mcp,
                        &kits,
                        &setup.options,
                        setup.sandboxed.as_ref(),
                        effective.model.clone(),
                        provider.clone(),
                        &setup.config.skills_disabled,
                        setup.config.subagent_jobs,
                        &effective,
                        setup
                            .options
                            .profile
                            .as_deref()
                            .unwrap_or(rhema_config::DEFAULT_PROFILE),
                        Some(&jobs_tag),
                        setup.secrets.as_ref(),
                        jobs.as_ref().map(crate::jobs::JobsHandle::steering),
                        &jobs_tag,
                    );
                    agent = Some(HostAgent::from_session(agent_config, session.clone())?);
                    Self::attach_subagents(
                        &subagents,
                        sessions_base.as_deref(),
                        &startup_workspace,
                        &jobs_tag,
                    );
                    subagents_handle = Some(subagents);
                    missing = missing_tools;
                    Screen::Chat
                }
                // No model yet, or no usable backend at all, still
                // opens the chat: the footer says "no model" in red and
                // the submit box names the fix, /model or /login.
                _ => Screen::Chat,
            }
        };
        if let Some(saved) = &startup_saved
            && let Some(agent) = agent.as_mut()
        {
            if let Some(transcript) = &saved.transcript {
                agent.carry_transcript_stats(transcript);
            }
            if let Some(sections) = &saved.transcript_sections {
                agent.adopt_transcript_sections(sections.clone());
            }
        }
        let startup_usage = startup_saved.as_ref().and_then(|saved| saved.last_turn);
        let accounting = crate::sessions::CheckpointAccounting::new(
            startup_cost,
            startup_saved.unwrap_or_default(),
        );
        let config_disabled_mcp = setup.config.disabled_mcp_servers.clone();
        let mut app = Self {
            mcp,
            kits,
            secrets: setup.secrets,
            // Read before `options` moves into the struct.
            theme: setup.options.resolved_theme(),
            icons: setup.options.icons.set(),
            store: setup.store,
            config: setup.config,
            provider: setup.backend.as_ref().map(Backend::provider),
            backend: setup.backend,
            pending_prompts: std::collections::VecDeque::new(),
            session_profile: Some(
                setup
                    .options
                    .profile
                    .clone()
                    .unwrap_or_else(|| rhema_config::DEFAULT_PROFILE.to_owned()),
            ),
            session_model: None,
            options: setup.options,
            home: setup
                .home
                .clone()
                .or_else(|| rhema_config::user_home().ok()),
            config_root,
            subscription: None,
            provider_usage: BTreeMap::new(),
            provider_usage_seq: 0,
            session,
            screen,
            models: Vec::new(),
            applied_vision: false,
            catalog_stale: false,
            catalog_unavailable: Vec::new(),
            catalog_failed: Vec::new(),
            catalog_error: None,
            catalog_inflight: false,
            agent,
            jobs,
            jobs_tag,
            subagents: subagents_handle,
            missing_tools: missing,
            turn: TurnState::idle(),
            transcript,
            transcript_epoch: 1,
            usage: startup_usage,
            transcript_stats: None,
            session_cost: startup_cost,
            accounting,
            error: None,
            retryable: false,
            confirm_quit: false,
            provider_followup: None,
            login_cancel: None,
            session_file: setup.checkpoint,
            sessions_base: setup.sessions_base,
            should_quit: false,
            chat: ChatState::new(),
            settings_hits: Vec::new(),
            onboarding_hits: Vec::new(),
            transcript_cache: crate::ui::WrapCache::new(),
            transcript_view: Default::default(),
            selection: None,
            rail_drag: false,
            url_opener: Box::new(crate::open_url::browser),
            clipboard_write: Box::new(crate::screens::clipboard::write),
            osc52_probe: Box::new(crate::screens::term_query::version),
            terminal_identity: None,
            sandboxed: setup.sandboxed,
            sandbox_machines: setup.sandbox_machines,
            disabled_mcp_servers: config_disabled_mcp,
            sandbox_offered: setup.sandbox_machines.offered_for(&effective),
            assembling: None,
            deferred_rebuild: None,
            resume_pending: None,
            resume_listing: None,
            resume_list_seq: 0,
            resume_base: None,
            update: crate::screens::UpdatePage::default(),
            logo_rect: None,
            bubble_pieces: Vec::new(),
            cursor_anchor: None,
            graphics: false,
            card_graphics: false,
        };
        app.announce_changes(&startup_changes);
        Ok(app)
    }

    /// Effects the runner must perform once, before the first draw: the
    /// version check on every start, and the catalog and the allowance
    /// when a backend resolved. The check marks itself running here, so
    /// the Update page and the banner tell the truth from the first
    /// frame; its answer lands as `UiEvent::UpdateChecked`.
    pub fn initial_effects(&mut self) -> Vec<Effect> {
        self.update.check = crate::screens::UpdateCheck::Checking;
        self.sync_update_page();
        let mut effects = vec![Effect::CheckForUpdates];
        if self.backend.is_some() {
            effects.push(Effect::FetchModels(FetchWhy::Bootstrap));
            effects.push(Effect::FetchUsage);
        }
        effects
    }
}

#[cfg(test)]
mod tests;

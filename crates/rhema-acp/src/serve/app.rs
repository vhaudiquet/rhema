//! The connection's state: [`App`], one slot per live session, the
//! slot bookkeeping the prompt lifecycle leans on (take, put, cancel,
//! evict), and the config/select and slash-command machinery.

use super::wire::*;
use super::*;
use agent_client_protocol::v1::schema::SessionInfo;
use agent_client_protocol::v1::{ConnectionTo, Responder};
use rhema_runtime_kit::jobs::JobsHandle;
use rhema_session_store::SessionStore;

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
    pub(crate) images: Vec<rhema_core::Image>,
    /// v1 answers when the turn ends; v2 answered on acceptance, so
    /// there is nothing left to settle.
    pub(crate) responder: Option<Responder<PromptResponse>>,
}

/// The prompts one session may hold waiting for its turn. Real
/// type-ahead is a sentence or two; the cap is the guard, not a quota.
const MAX_QUEUED: usize = 8;

/// The prompt that starts its turn now: the agent out of the slot,
/// its memory, and the prompt whole.
pub(crate) struct RunRoute {
    pub(crate) agent: HostAgent,
    pub(crate) memory: Arc<Mutex<AlwaysMemory>>,
    pub(crate) responder: Option<Responder<PromptResponse>>,
    pub(crate) prompt: String,
    pub(crate) images: Vec<rhema_core::Image>,
}

/// What [`App::route_prompt`] did with a prompt.
pub(crate) enum Route {
    /// The session's agent, out for this prompt to run now; the
    /// prompt rides back to the caller whole, ready for its turn.
    Run(Box<RunRoute>),
    /// Parked behind a running turn; the chain answers it later.
    Parked,
}

/// One live session: the agent between turns, the cancel sender of the
/// turn in flight, the prompts waiting for it, and the `always`
/// answers the session has collected.
pub(crate) struct SessionSlot {
    /// The provider kind the session rides on, a [`backend::PROVIDERS`]
    /// name, or `"mock"` under the mock feature. A model switch may
    /// change it; the provider moves with it.
    pub(crate) kind: &'static str,
    /// The provider the agent's turns run on; a model switch that names
    /// another kind replaces it.
    pub(crate) provider: Arc<dyn ModelProvider>,
    /// Gone while a turn runs; the prompt task puts it back after.
    pub(crate) agent: Option<HostAgent>,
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
    /// The session's title: the first prompt's first line, or the
    /// title a restored session already carries. Sent once as a
    /// `SessionInfoUpdate` and then kept, so every save volunteers it
    /// and every later connection lists it; `titled` marks the send.
    pub(crate) title: Option<String>,
    pub(crate) titled: bool,
    /// The watch sender the prompt task listens to; `None` when idle.
    pub(crate) cancel: Option<watch::Sender<bool>>,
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

/// The host-side runtime one ACP session owns. Keeping the wirings beside
/// the monitor gives both the same lifetime and keeps local sessions'
/// tag files and image staging directories separate.
struct SessionRuntime {
    jobs: Option<Arc<JobsHandle>>,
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
            jobs_wiring: wiring.jobs,
            vision_wiring: wiring.vision,
        }
    }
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
    /// Where sessions persist; `None` when no cache dir exists (turns
    /// still run; only `session/load` across restarts is lost). The
    /// load handler reads it directly.
    pub(crate) base: Option<std::path::PathBuf>,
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
    pub(crate) fn load_config(options: &AcpOptions) -> Result<Settings, rhema_config::ConfigError> {
        if let Some(config) = &options.config {
            return Ok(config.clone());
        }
        Ok(rhema_config::SettingsDocument::load()?.settings)
    }

    #[cfg(not(feature = "mock"))]
    pub(crate) fn load_config(
        _options: &AcpOptions,
    ) -> Result<Settings, rhema_config::ConfigError> {
        // The whole document loads: the file carries the terminal's
        // look and feel beside the section served here.
        Ok(rhema_config::SettingsDocument::load()?.settings)
    }

    pub(crate) fn new(options: AcpOptions) -> Self {
        let config = match Self::load_config(&options) {
            Ok(config) => config,
            Err(err) => {
                eprintln!("rhema-acp: warning: ignoring unreadable rhema config: {err}");
                Settings::default()
            }
        };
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
        let base = options.session_dir.clone().or_else(|| base_dir().ok());
        Self {
            options,
            effective,
            secrets,
            subagent_jobs: config.subagent_jobs,
            base_system,
            base,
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
            self.secrets.as_deref(),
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
    /// TUI's `/model` picker offers). Under the `mock` feature there is
    /// no real provider: the scripted model alone is the row, so the
    /// picker still names it.
    pub(crate) async fn catalog(&self) -> Vec<backend::CatalogRow> {
        #[cfg(feature = "mock")]
        {
            // The mock row only stands when a scripted provider is
            // actually configured; a real backend that resolved beside
            // it is not ours to fake a catalog for.
            match self.options.mock_replies.as_ref() {
                Some(_) => {
                    let model = self
                        .options
                        .model
                        .clone()
                        .unwrap_or_else(|| "mock".to_owned());
                    vec![backend::CatalogRow {
                        provider: "mock",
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
                    }]
                }
                None => Vec::new(),
            }
        }
        #[cfg(not(feature = "mock"))]
        backend::catalog(
            &self.effective,
            self.options.llama_url.as_deref(),
            self.secrets.as_deref(),
        )
        .await
    }

    /// The submission kinds this build links: the built-in turn kind.
    /// An extension that lands here registers its own.
    pub(crate) fn kinds(&self) -> rhema_submissions::Kinds {
        rhema_submissions::Kinds::new().with(Arc::new(rhema_submissions::turn::Turn))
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
        // The environment probe and the user's preferences, the same
        // prompt sections the TUI stamps: what machine the model is
        // on, and who it is on the machine for.
        let harness = concat!("rhema ", env!("CARGO_PKG_VERSION"));
        let host = rhema_host_agent::host_environment(workspace, model, harness);
        config.environment = Some(host.report);
        config.user_preferences = rhema_config::Home::discover()
            .ok()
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
        let (mut config, _subagents) = rhema_subagents::wire(config);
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
        kind: &str,
        model: &str,
    ) -> Option<&'a rhema_provider::ModelCard> {
        rows.iter()
            .find(|row| row.provider == kind && row.card.id == model)
            .map(|row| &row.card)
    }

    /// The reasoning levels the model advertises, from the session's
    /// rows: the same lookup [`Self::card_for`] makes. Empty is
    /// unknown, not "none reasoning".
    pub(crate) fn reasoning_levels(
        rows: &[backend::CatalogRow],
        kind: &str,
        model: &str,
    ) -> Vec<ThinkingEffort> {
        Self::card_for(rows, kind, model)
            .map(|card| card.reasoning_levels.clone())
            .unwrap_or_default()
    }

    /// The current model's window and prices, from the session's rows.
    pub(crate) fn card_facts(
        rows: &[backend::CatalogRow],
        kind: &str,
        model: &str,
    ) -> (Option<u64>, Option<rhema_provider::Pricing>) {
        match Self::card_for(rows, kind, model) {
            Some(card) => (card.input_token_limit, card.pricing),
            None => (None, None),
        }
    }

    /// Both selects a session carries, current values first rendered:
    /// the model it runs on and the effort it thinks with.
    pub(crate) fn config_selects(
        &self,
        kind: &str,
        model: &str,
        thinking: ThinkingEffort,
        rows: &[backend::CatalogRow],
    ) -> Vec<SessionConfigOption> {
        let mut selects = self.model_select(kind, model, rows);
        // The select shows the level the request will carry, not the raw
        // stored one: a `medium` on a model advertising only
        // low/high/max reads and rebuilds as `high`.
        selects.push(
            self.thinking_select(thinking.nearest(&Self::reasoning_levels(rows, kind, model))),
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
        let options: Vec<SessionConfigSelectOption> = choices
            .iter()
            .map(|(effort, description)| {
                SessionConfigSelectOption::new(effort_id(*effort), effort_name(*effort))
                    .description(*description)
            })
            .collect();
        SessionConfigOption::select("thinking", "Thinking", effort_id(exposed(current)), options)
            .category(Some(SessionConfigOptionCategory::ThoughtLevel))
    }

    /// The `Model` select one session carries: the model it runs on is
    /// the current value, `<kind>/<model>`, and every catalog row is
    /// a choice, led by the current model when the catalog does not
    /// list it (a `--model` override, or its provider's slice failed to
    /// fetch). Each choice's description carries its provider and the
    /// card's facts, the same line the TUI's picker renders, so the
    /// client can show pricing and context window beside the name.
    pub(crate) fn model_select(
        &self,
        kind: &str,
        model: &str,
        rows: &[backend::CatalogRow],
    ) -> Vec<SessionConfigOption> {
        let current = format!("{kind}/{model}");
        let mut options = Vec::with_capacity(rows.len() + 1);
        let current_card = rows
            .iter()
            .find(|row| row.provider == kind && row.card.id == model)
            .map(|row| &row.card);
        options.push(
            SessionConfigSelectOption::new(current.clone(), model.to_owned())
                .description(match current_card {
                    Some(card) => card_description(kind, card),
                    None => kind.to_owned(),
                })
                .meta(current_card.and_then(card_meta)),
        );
        for row in rows {
            let value = format!("{}/{}", row.provider, row.card.id);
            if value == current {
                continue;
            }
            options.push(
                SessionConfigSelectOption::new(value, option_name(&row.card))
                    .description(card_description(row.provider, &row.card))
                    .meta(card_meta(&row.card)),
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

    /// Returns the one runtime for `session_id`, creating it on first use.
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
        slot.last_used = std::time::Instant::now();
        Some((agent, slot.memory.clone()))
    }

    /// Drops idle slots past [`MAX_SLOTS`], least recently used
    /// first, never one whose turn is in flight (its agent is checked
    /// out, its cancel armed). A session dropped here is not lost: any
    /// session that ran a turn was persisted at the turn's end, and
    /// `session/load` rebuilds the slot from disk. The map is a
    /// server's whole working set; without this, one long-lived
    /// connection holds every session's agent forever.
    pub(crate) fn evict_idle(&self) {
        let mut sessions = self.lock();
        while sessions.len() > MAX_SLOTS {
            let oldest = sessions
                .iter()
                .filter(|(_, slot)| slot.agent.is_some() && slot.cancel.is_none())
                .min_by_key(|(_, slot)| slot.last_used)
                .map(|(id, _)| id.clone());
            let Some(oldest) = oldest else {
                // Every slot is mid-turn; try again at the next install.
                return;
            };
            sessions.remove(&oldest);
            self.runtimes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&oldest);
        }
    }

    /// Routes a prompt for a session: the agent, when it is home, out
    /// for the prompt to run now; `Parked` when a turn is in flight,
    /// the prompt behind it, answered when its own turn ends. The
    /// route and the take share the lock, so a turn that ends between
    /// a check and this call is a route, never a lost prompt. An
    /// unknown session is a plain error, the busy message today's
    /// clients know.
    #[allow(clippy::type_complexity)]
    pub(crate) fn route_prompt(
        &self,
        id: &str,
        prompt: String,
        images: Vec<rhema_core::Image>,
        responder: Option<Responder<PromptResponse>>,
    ) -> Result<Route, Error> {
        let mut sessions = self.lock();
        let Some(slot) = sessions.get_mut(id) else {
            return Err(Error::invalid_request()
                .data("unknown session, or a turn is already running for it"));
        };
        slot.last_used = std::time::Instant::now();
        if let Some(agent) = slot.agent.take() {
            return Ok(Route::Run(Box::new(RunRoute {
                agent,
                memory: slot.memory.clone(),
                responder,
                prompt,
                images,
            })));
        }
        if slot.queued.len() >= MAX_QUEUED {
            return Err(Error::invalid_request().data(format!(
                "session {id} already holds {MAX_QUEUED} prompts; wait for one to finish"
            )));
        }
        slot.queued.push_back(QueuedPrompt {
            prompt,
            images,
            responder,
        });
        Ok(Route::Parked)
    }

    /// The next parked prompt, oldest first; `None` between turns with
    /// nothing waiting.
    pub(crate) fn pop_queued(&self, id: &str) -> Option<QueuedPrompt> {
        self.lock()
            .get_mut(id)
            .and_then(|slot| slot.queued.pop_front())
    }

    /// Installs a cancel sender for the turn about to run.
    pub(crate) fn set_cancel(&self, id: &str, cancel: Option<watch::Sender<bool>>) {
        if let Some(slot) = self.lock().get_mut(id) {
            slot.cancel = cancel;
        }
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

    /// Fires the cancel flag of the session's running turn, and
    /// answers every prompt parked behind it: a client's stop is a
    /// stop, not a stop-then-run-the-rest. No turn, no flag to fire —
    /// an empty queue makes the whole call silent — and cancellation
    /// is idempotent by protocol.
    pub(crate) fn cancel(&self, id: &str) {
        if let Some(slot) = self.lock().get(id)
            && let Some(cancel) = &slot.cancel
        {
            let _ = cancel.send(true);
        }
        let parked: Vec<QueuedPrompt> = {
            let mut sessions = self.lock();
            let Some(slot) = sessions.get_mut(id) else {
                return;
            };
            slot.queued.drain(..).collect()
        };
        for queued in parked {
            if let Some(responder) = queued.responder {
                let _ = responder.respond(prompt_response(StopReason::Cancelled, self, id));
            }
        }
    }

    /// Puts the agent back after a turn and clears the cancel sender.
    pub(crate) fn put_agent(&self, id: &str, agent: HostAgent) {
        if let Some(slot) = self.lock().get_mut(id) {
            slot.agent = Some(agent);
            slot.cancel = None;
        }
    }

    /// Swaps the session's model, and, when the choice names another
    /// provider kind, the provider with it: the agent is rebuilt over
    /// the session's existing history, so the conversation continues
    /// under the new model. Returns both selects with their new
    /// current values (the client re-renders its pickers). An unknown
    /// session or a turn in flight is `invalid_request`; a bad choice
    /// value or a kind whose credentials do not resolve is
    /// `invalid_params` naming the fix.
    pub(crate) fn switch_model(
        &self,
        id: &str,
        value: &str,
    ) -> Result<Vec<SessionConfigOption>, Error> {
        // The swap runs under the lock; the selects are built once it
        // is released, since `model_select` borrows `self` again.
        let (kind, model, thinking, rows) = {
            let mut sessions = self.lock();
            let slot = sessions.get_mut(id).ok_or_else(|| {
                Error::invalid_request()
                    .data("unknown session, or a turn is already running for it")
            })?;
            let (kind, model) = backend::split_switch(value, slot.kind)
                .map_err(|message| Error::invalid_params().data(message))?;
            let provider = match kind {
                Some(kind) => backend::provider_for(
                    kind,
                    &self.effective,
                    self.options.llama_url.as_deref(),
                    self.secrets.as_deref(),
                )
                .map_err(|message| Error::invalid_params().data(message))?
                .ok_or_else(|| {
                    Error::invalid_params().data(format!(
                        "no usable credentials for {kind}; log in once with the \
                         rhema TUI or set its API key"
                    ))
                })?,
                None => slot.provider.clone(),
            };
            let kind = kind.unwrap_or(slot.kind);
            let session = slot
                .agent
                .as_ref()
                .ok_or_else(|| {
                    Error::invalid_request()
                        .data("unknown session, or a turn is already running for it")
                })?
                .session()
                .clone();
            let agent = HostAgent::from_session(
                self.agent_config(
                    provider.clone(),
                    slot.thinking,
                    Self::reasoning_levels(&slot.catalog_rows, kind, &model),
                    &model,
                    &slot.workspace,
                    id,
                ),
                session,
            )
            .map_err(|err| Error::internal_error().data(err.to_string()))?;
            slot.kind = kind;
            slot.provider = provider;
            slot.model = model.clone();
            // Stamp from the slot already in hand: `stamp_driver_state`
            // locks again, and this block holds the lock.
            let mut agent = agent;
            agent.session_mut().driver_state = serde_json::json!({
                "cwd": slot.workspace.to_string_lossy(),
                "title": slot.title,
                "kind": slot.kind,
                "model": slot.model,
            });
            slot.agent = Some(agent);
            let rows = slot.catalog_rows.clone();
            let (context_size, pricing) = Self::card_facts(&rows, kind, &model);
            slot.context_size = context_size;
            slot.pricing = pricing;
            let thinking = slot.thinking;
            (kind, model, thinking, rows)
        };
        Ok(self.config_selects(kind, &model, thinking, &rows))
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
        let (kind, model, rows, effort) = {
            let mut sessions = self.lock();
            let slot = sessions.get_mut(id).ok_or_else(|| {
                Error::invalid_request()
                    .data("unknown session, or a turn is already running for it")
            })?;
            let session = slot
                .agent
                .as_ref()
                .ok_or_else(|| {
                    Error::invalid_request()
                        .data("unknown session, or a turn is already running for it")
                })?
                .session()
                .clone();
            // The model's card is the authority on what it speaks: a
            // level outside its list moves to the nearest one it does
            // (`medium` -> `high` on a low/high/max model), so the slot,
            // the echoed answer, and the request all read one level.
            let levels = Self::reasoning_levels(&slot.catalog_rows, slot.kind, &slot.model);
            let effort = effort.nearest(&levels);
            let agent = HostAgent::from_session(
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
            slot.thinking = effort;
            slot.agent = Some(agent);
            (
                slot.kind,
                slot.model.clone(),
                slot.catalog_rows.clone(),
                effort,
            )
        };
        Ok((effort, self.config_selects(kind, &model, effort, &rows)))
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
                "provider/model, as the model picker lists them",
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
                let selects =
                    self.config_selects(slot.kind, &slot.model, slot.thinking, &slot.catalog_rows);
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
            let (kind, model, rows, selects) = {
                let sessions = self.lock();
                let slot = sessions.get(id).ok_or_else(|| {
                    Error::invalid_request()
                        .data("unknown session, or a turn is already running for it")
                })?;
                let selects =
                    self.config_selects(slot.kind, &slot.model, slot.thinking, &slot.catalog_rows);
                (
                    slot.kind,
                    slot.model.clone(),
                    slot.catalog_rows.clone(),
                    selects,
                )
            };
            let mut choices: Vec<String> = rows
                .iter()
                .map(|row| format!("{}/{}", row.provider, row.card.id))
                .collect();
            let current = format!("{kind}/{model}");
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
            Ok(selects) => Ok(CommandAnswer {
                message: format!("model switched to {args}"),
                selects,
            }),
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
            serde_json::json!({
                "cwd": slot.workspace.to_string_lossy(),
                "title": slot.title,
                "kind": slot.kind,
                "model": slot.model,
            })
        };
        session.driver_state = facts;
    }

    /// The session's cumulative meter, for the turn about to run.
    pub(crate) fn meter(&self, id: &str) -> Option<Arc<Mutex<crate::sink::SessionMeter>>> {
        self.lock().get(id).map(|slot| slot.meter.clone())
    }

    /// Persists a session after a completed turn. Best effort: a failed
    /// write warns on stderr and the turn still succeeds; stdout stays
    /// reserved for protocol traffic.
    pub(crate) fn persist(&self, id: &str, session: &Session) {
        // A turn that succeeded must still write once more: the sink's
        // meter records cost on StepEnd, and the engine's last commit
        // fires before that event, so the final totals reach disk only
        // through this call.
        if let Err(err) = self.save(id, session) {
            eprintln!("rhema-acp: warning: session {id} was not saved: {err}");
        }
    }

    /// The saved sessions a `session/list` reports, newest first, one
    /// page of [`LIST_PAGE`] rows. `cwd` filters to one workspace root
    /// (paths compare as written: the same writer filled both sides);
    /// `cursor` resumes after a previous page, the key being the last
    /// row's `saved_at:id`. Rows a driver never stamped with a
    /// workspace cannot answer a cwd filter and drop out of one.
    /// The saved sessions as store rows, paged: each protocol version
    /// maps these into its own `SessionInfo`.
    pub(crate) fn list_rows(
        &self,
        cwd: Option<&std::path::Path>,
        cursor: Option<&str>,
    ) -> Result<(Vec<rhema_session_store::Meta>, Option<String>), Error> {
        let Some(base) = &self.base else {
            return Ok((Vec::new(), None));
        };
        let rows = rhema_session_store_file::FileStore::new(base)
            .list()
            .map_err(|err| Error::internal_error().data(err.to_string()))?;
        Ok(paginate_rows(rows, cwd, cursor))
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
        let slot = self.lock().remove(id);
        if let Some(slot) = &slot
            && slot.agent.is_none()
        {
            return Err(Error::invalid_request().data("a turn is already running for this session"));
        }
        self.runtimes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id);
        let Some(base) = &self.base else {
            return Ok(false);
        };
        let Ok(store_id) = rhema_session_store::SessionId::new(id) else {
            return Err(Error::invalid_params().data(format!("session {id}: bad id")));
        };
        rhema_session_store_file::FileStore::new(base)
            .delete(&store_id)
            .map_err(|err| Error::internal_error().data(err.to_string()))
    }

    /// Saves `session` under `id`, naming the failure.
    ///
    /// The prompt path uses this before the turn runs: a submission
    /// transition that did not become durable must not start work.
    pub(crate) fn save(&self, id: &str, session: &Session) -> Result<(), String> {
        let Some(base) = &self.base else {
            return Ok(());
        };
        let id = rhema_session_store::SessionId::new(id).map_err(|err| err.to_string())?;
        rhema_session_store_file::FileStore::new(base)
            .save(&id, session)
            .map_err(|err| err.to_string())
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

/// The saved-session base for ACP sessions: the family's cache root plus
/// `acp-sessions`. A cache, like the TUI's saved sessions: losing it
/// loses history, never settings. `AcpOptions::session_dir` overrides it.
fn base_dir() -> std::io::Result<std::path::PathBuf> {
    match rhema_config::Home::discover() {
        Ok(home) => Ok(home.cache.join("acp-sessions")),
        Err(err) => Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            err.to_string(),
        )),
    }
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
    fn normalize(name: &str) -> String {
        name.trim()
            .to_lowercase()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join("-")
    }
    let llama_url = llama_url.map(str::to_owned);
    let mut namespaces = Vec::new();
    for (name, _) in profile.instance_entries() {
        if backend::provider_for_instance(name, profile, llama_url.as_deref(), secrets.as_deref())
            .is_some()
        {
            let namespace = normalize(name);
            if !namespaces.contains(&namespace) {
                namespaces.push(namespace);
            }
        }
    }
    for kind in backend::PROVIDERS {
        let has_instance = profile
            .instance_entries()
            .iter()
            .any(|(_, instance)| instance.provider == *kind);
        if !has_instance
            && !namespaces.iter().any(|name| name == kind)
            && backend::provider_for(kind, profile, llama_url.as_deref(), secrets.as_deref())
                .ok()
                .flatten()
                .is_some()
        {
            namespaces.push((*kind).to_owned());
        }
    }
    let learned = namespaces.clone();
    let owned = profile.clone();
    rhema_host_agent::SubagentProviders::new(
        move |namespace: &str| {
            if let Some((name, _)) = owned
                .instance_entries()
                .into_iter()
                .find(|(name, _)| normalize(name) == namespace)
            {
                return backend::provider_for_instance(
                    name,
                    &owned,
                    llama_url.as_deref(),
                    secrets.as_deref(),
                );
            }
            if backend::PROVIDERS.contains(&namespace) {
                return backend::provider_for(
                    namespace,
                    &owned,
                    llama_url.as_deref(),
                    secrets.as_deref(),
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

    /// A session's agent config carries the wiring rhema code's TUI
    /// assembles: the jobs kit, the vision kit, the environment probe,
    /// and the subagent tool with its namespace resolver. The store
    /// and the catalog are the protocol's concern; this pins the
    /// agent's, so a wiring dropped here fails a test instead of
    /// quietly narrowing the desktop.
    #[test]
    fn the_agent_config_wires_the_session_kits() {
        let mut settings = rhema_config::Settings::default();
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
        let app = App::new(options);
        let workspace = std::env::temp_dir();
        let config = app.agent_config(
            Arc::new(rhema_core::MockProvider::new(std::iter::empty())),
            ThinkingEffort::Default,
            Vec::new(),
            "test-model",
            &workspace,
            "session-wiring-test",
        );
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
                    jobs_wiring: None,
                    vision_wiring: None,
                }),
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

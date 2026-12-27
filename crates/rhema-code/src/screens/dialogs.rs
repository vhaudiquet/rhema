//! The dialogs: the sandbox add, the instance add and its stages, and the profile add, the state machines behind the forms.

use super::*;

/// One row of the settings Sandbox page: one instance, its stored
/// fact, a description of what it does, and the marks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxRow<'a> {
    /// The instance's name, `local` for the host's own row, empty on
    /// the add row.
    pub name: &'a str,
    /// The kind the instance runs: `local` on the host's own row.
    pub kind: crate::args::SandboxChoice,
    /// What the kind execs in: the container, the LXD instance, the
    /// host, the url, or the hint naming what the add flow asks for.
    pub detail: String,
    /// What the instance does, and what it prevents, in the page's
    /// second line.
    pub description: String,
    /// Whether this row is the kind's own default, not a stored
    /// instance: `local`, and the pinned `bubblewrap` row. The row
    /// runs the kind with the built-in posture; removing it is not a
    /// thing, there is nothing stored to remove.
    pub built_in: bool,
    /// Whether this machine offered the kind at the startup probe
    /// (`local` always).
    pub offered: bool,
    /// Whether this session's `bash` currently runs under this kind.
    pub active: bool,
    /// Whether this is the add-a-new-instance row.
    pub add: bool,
}

/// What one add-sandbox-dialog keypress means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxDialogAction {
    /// Nothing to do.
    None,
    /// Enter accepted the choice: the app stores the instance.
    Submit,
    /// Esc left the dialog from the kind list.
    Close,
}

/// One row of the add dialog's kind list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SandboxAddOption {
    /// The kind the new instance runs.
    pub kind: crate::args::SandboxChoice,
    /// The row's label.
    pub label: &'static str,
    /// The name stem a new instance takes, first free (`bwrap-2`
    /// once taken).
    pub stem: &'static str,
    /// What the row stores, one line.
    pub detail: &'static str,
}

/// The add dialog's rows: the page's ready set, in the spec's
/// canonical order. Bubblewrap continues to its posture form; ssh is
/// not a ready feature, it stays a config-file citizen.
pub const SANDBOX_ADD_OPTIONS: &[SandboxAddOption] = &[
    SandboxAddOption {
        kind: crate::args::SandboxChoice::Bwrap,
        label: "bubblewrap",
        stem: "bwrap",
        detail: "namespaces, then choose the host mount",
    },
    SandboxAddOption {
        kind: crate::args::SandboxChoice::Docker,
        label: "docker",
        stem: "docker",
        detail: "a container, named after this workspace",
    },
    SandboxAddOption {
        kind: crate::args::SandboxChoice::Lxd,
        label: "lxd",
        stem: "lxd",
        detail: "an LXD instance, named after this workspace",
    },
    SandboxAddOption {
        kind: crate::args::SandboxChoice::Ecrou,
        label: "ecrou",
        stem: "ecrou",
        detail: "a microVM per command, named per workspace",
    },
];

/// Which page of the dialog is up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SandboxDialogStage {
    /// The kind list.
    #[default]
    Kind,
    /// The bubblewrap posture form.
    Bwrap,
}

/// The posture form's Ok row among the selectable rows: host access,
/// network, then Ok.
pub const BWRAP_OK_ROW: usize = 2;

/// The Ok button's screen row inside the form body: the two parameter
/// rows and a gap above it.
pub const BWRAP_OK_SCREEN_ROW: u16 = BWRAP_OK_ROW as u16 + 1;

/// The posture form's body height: the Ok row, a gap below it, and the
/// footer row.
pub const BWRAP_FORM_ROWS: u16 = BWRAP_OK_SCREEN_ROW + 2;

/// The kind list's body height: its rows and a gap before the footer.
pub const KIND_FORM_ROWS: u16 = SANDBOX_ADD_OPTIONS.len() as u16 + 1;

/// The bubblewrap posture the form collects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SandboxPosture {
    /// How much of the host the sandbox maps.
    pub host: rhema_sandbox_bwrap::HostAccess,
    /// Whether the host network is shared.
    pub network: bool,
}

impl Default for SandboxPosture {
    fn default() -> Self {
        Self {
            host: rhema_sandbox_bwrap::HostAccess::ReadOnly,
            network: true,
        }
    }
}

/// The instance the dialog would store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SandboxAddChoice {
    /// The kind the new instance runs.
    pub kind: crate::args::SandboxChoice,
    /// The name stem, first free.
    pub stem: &'static str,
    /// The bubblewrap posture, when the kind is bubblewrap.
    pub bwrap: Option<(rhema_sandbox_bwrap::HostAccess, bool)>,
}

/// The pop-in dialog over the Sandbox page: pick a kind, then, for
/// bubblewrap, its posture. No target is asked, the concrete name is
/// the workspace's to set, derived at assembly time and stable across
/// sessions, so the stored instance is "docker for whatever workspace
/// I am in". Naming an existing instance, pinning a container, an LXD
/// VM, a host, is config.yaml's edit. Storing is the app's; the dialog
/// collects the kind and the bubblewrap posture.
#[derive(Debug)]
pub struct AddSandboxDialog {
    /// The kind list or the posture form.
    pub stage: SandboxDialogStage,
    /// The highlighted kind or form row.
    pub selected: usize,
    /// The bubblewrap posture the form is building.
    pub posture: SandboxPosture,
    /// The kind the form is building, bubblewrap by construction.
    kind: crate::args::SandboxChoice,
}

impl AddSandboxDialog {
    /// A dialog at the kind list.
    pub fn new() -> Self {
        Self {
            stage: SandboxDialogStage::Kind,
            selected: 0,
            posture: SandboxPosture::default(),
            kind: SANDBOX_ADD_OPTIONS[0].kind,
        }
    }

    /// The option the highlighted kind row stands for.
    pub fn selected_option(&self) -> &'static SandboxAddOption {
        &SANDBOX_ADD_OPTIONS[self.selected.min(SANDBOX_ADD_OPTIONS.len() - 1)]
    }

    /// The kind the highlighted row stands for.
    pub fn selected_kind(&self) -> crate::args::SandboxChoice {
        self.selected_option().kind
    }

    /// The accepted instance; the app calls this on the Submit action.
    pub fn picked(&self) -> SandboxAddChoice {
        let kind = if self.stage == SandboxDialogStage::Bwrap {
            self.kind
        } else {
            self.selected_kind()
        };
        let option = SANDBOX_ADD_OPTIONS
            .iter()
            .find(|option| option.kind == kind)
            .unwrap_or(&SANDBOX_ADD_OPTIONS[0]);
        let bwrap = (kind == crate::args::SandboxChoice::Bwrap)
            .then_some((self.posture.host, self.posture.network));
        SandboxAddChoice {
            kind,
            stem: option.stem,
            bwrap,
        }
    }

    /// Handles one keypress.
    pub fn handle_key(&mut self, key: KeyEvent) -> SandboxDialogAction {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return SandboxDialogAction::None;
        }
        match self.stage {
            SandboxDialogStage::Kind => match key.code {
                KeyCode::Down => {
                    self.selected = (self.selected + 1).min(SANDBOX_ADD_OPTIONS.len() - 1);
                    SandboxDialogAction::None
                }
                KeyCode::Up => {
                    self.selected = self.selected.saturating_sub(1);
                    SandboxDialogAction::None
                }
                KeyCode::Enter => {
                    if self.selected_kind() == crate::args::SandboxChoice::Bwrap {
                        self.kind = crate::args::SandboxChoice::Bwrap;
                        self.stage = SandboxDialogStage::Bwrap;
                        self.selected = 0;
                        SandboxDialogAction::None
                    } else {
                        SandboxDialogAction::Submit
                    }
                }
                KeyCode::Esc => SandboxDialogAction::Close,
                _ => SandboxDialogAction::None,
            },
            SandboxDialogStage::Bwrap => match key.code {
                KeyCode::Down => {
                    self.selected = (self.selected + 1).min(BWRAP_OK_ROW);
                    SandboxDialogAction::None
                }
                KeyCode::Up => {
                    self.selected = self.selected.saturating_sub(1);
                    SandboxDialogAction::None
                }
                KeyCode::Left | KeyCode::Right => {
                    let forward = key.code == KeyCode::Right;
                    match self.selected {
                        0 => self.posture.host = cycle_host(self.posture.host, forward),
                        1 => self.posture.network = !self.posture.network,
                        _ => {}
                    }
                    SandboxDialogAction::None
                }
                KeyCode::Enter => match self.selected {
                    0 => {
                        self.posture.host = cycle_host(self.posture.host, true);
                        SandboxDialogAction::None
                    }
                    1 => {
                        self.posture.network = !self.posture.network;
                        SandboxDialogAction::None
                    }
                    _ => SandboxDialogAction::Submit,
                },
                KeyCode::Esc => {
                    self.stage = SandboxDialogStage::Kind;
                    self.selected = SANDBOX_ADD_OPTIONS
                        .iter()
                        .position(|option| option.kind == crate::args::SandboxChoice::Bwrap)
                        .unwrap_or(0);
                    SandboxDialogAction::None
                }
                _ => SandboxDialogAction::None,
            },
        }
    }
}

/// Steps the host access around the three postures. Left and right walk
/// the same ring in opposite directions.
fn cycle_host(
    host: rhema_sandbox_bwrap::HostAccess,
    forward: bool,
) -> rhema_sandbox_bwrap::HostAccess {
    use rhema_sandbox_bwrap::HostAccess;
    match (host, forward) {
        (HostAccess::None, true) => HostAccess::ReadOnly,
        (HostAccess::ReadOnly, true) => HostAccess::ReadWrite,
        (HostAccess::ReadWrite, true) => HostAccess::None,
        (HostAccess::None, false) => HostAccess::ReadWrite,
        (HostAccess::ReadOnly, false) => HostAccess::None,
        (HostAccess::ReadWrite, false) => HostAccess::ReadOnly,
    }
}

impl Default for AddSandboxDialog {
    fn default() -> Self {
        Self::new()
    }
}

// --- Resume ---

/// What one add-dialog keypress means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogAction {
    /// Nothing to do.
    None,
    /// Validate the entered key against the provider.
    Validate,
    /// The named provider logs in through an interactive flow: spawn it
    /// (the stage already flipped on the dialog).
    StartFlow,
    /// Esc left the dialog from a quiet stage: close it.
    Close,
    /// Esc left the dialog while its flow ran: close it and drop the
    /// flow task.
    CloseCancelFlow,
    /// Enter or `o` on the running flow's link: open it in the default
    /// browser.
    OpenFlowUrl,
    /// `c` on the running flow's link: copy it to the clipboard.
    CopyFlowUrl,
}

/// Which half of the add-instance dialog is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogStage {
    /// The category list: arrows to choose, enter to see its providers.
    SelectCategory,
    /// The provider list of the chosen category: arrows to choose,
    /// enter to continue.
    SelectProvider,
    /// The name input for the instance being added.
    NameInstance,
    /// The request shape for a custom OpenAI-compatible endpoint:
    /// chat completions or the Responses API.
    ChooseApi,
    /// The credential input, llama.cpp/Strata/QEngine and a custom OpenAI-compatible
    /// endpoint ask a URL first, then a key.
    EnterCredential,
    /// An interactive flow (device code and friends) is running: its
    /// instruction and progress render from the dialog's `flow_*`
    /// fields, Esc cancels, and the credential arrives through the
    /// app, the dialog never sees the protocol.
    Flow,
}

/// Where the add-instance dialog stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialogStatus {
    /// Waiting for input.
    Idle,
    /// A key was submitted; validation is in flight. Enter is inert
    /// until the outcome arrives.
    Validating,
    /// The last validation failed; the text is the provider's error.
    Error(String),
}

/// The request shapes a custom OpenAI-compatible endpoint can speak,
/// as the choice stage shows them: label first, stored value second.
/// Chat completions leads, it is what the system assumes for a custom
/// endpoint, so enter-without-looking keeps the behavior the route
/// rule would have chosen.
pub const API_CHOICES: [(&str, rhema_config::ProviderApi); 2] = [
    ("Chat Completions API", rhema_config::ProviderApi::Chat),
    ("Responses API", rhema_config::ProviderApi::Responses),
];

/// The instance the add flow is collecting: the provider kind, the name
/// it will land under, and the URL captured on the credential stage's
/// first prompt (llama.cpp/Strata/QEngine's server address, OpenAI-compatible base).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingInstance {
    /// The provider kind being logged into.
    pub provider: LoginProvider,
    /// The name the instance will carry in the profile.
    pub name: String,
    /// The URL from the first credential prompt, when the provider asks
    /// for one: llama.cpp/Strata/QEngine's server address, a custom endpoint's base.
    pub base_url: Option<String>,
    /// The request shape the custom endpoint speaks, once chosen on the
    /// choice stage. Only the custom-endpoint row reaches that stage.
    pub api: Option<rhema_config::ProviderApi>,
}

/// The pop-in dialog over the Providers page: the provider list for a
/// new instance, then its name, then its key or server URL, the login
/// flow, mounted on the settings menu.
#[derive(Debug)]
pub struct AddInstanceDialog {
    /// Which half of the dialog is showing.
    pub stage: DialogStage,
    /// The highlighted row on the category list.
    pub selected_category: usize,
    /// The highlighted row on the chosen category's provider list.
    pub selected: usize,
    /// The highlighted row on the request-shape choice stage.
    pub selected_api: usize,
    /// The line being typed: the instance name on `NameInstance`, the
    /// credential on `EnterCredential`.
    pub input: String,
    /// Current status.
    pub status: DialogStatus,
    /// The instance being added, from the provider pick through
    /// validation.
    pub pending: Option<PendingInstance>,
    /// The credential stage's second prompt: llama.cpp/Strata/QEngine and a custom
    /// OpenAI-compatible endpoint ask a URL first, then a key, when
    /// set, the input line is that key.
    pub second_input: bool,
    /// The flow's instruction, once the running flow has reported one
    /// (the Flow stage renders from this).
    pub flow_instruction: Option<rhema_provider::LoginInstruction>,
    /// The flow's latest progress note, when it has sent one.
    pub flow_waiting: Option<String>,
    /// The flow's one-line answer to the open and copy buttons: the
    /// last action the user took on the link. Cleared when the flow
    /// sends a fresh instruction or progress note.
    pub flow_notice: Option<String>,
    /// When the flow stage began, the clock the progress spinner
    /// animates off, and the marker for "contacting the provider"
    /// before the flow's first update lands.
    pub flow_started: Option<std::time::Instant>,
    /// The instance names taken when the dialog opened: the name
    /// suggestion dedupes against them. A snapshot, not a window, the
    /// dialog is modal, nothing else can rename under it.
    instances: BTreeMap<String, rhema_config::ProviderInstance>,
}

impl AddInstanceDialog {
    /// A dialog at the provider list, deduping name suggestions against
    /// the profile's stored instances.
    pub fn new(stored: &rhema_config::Profile) -> Self {
        Self {
            stage: DialogStage::SelectCategory,
            selected_category: 0,
            selected: 0,
            selected_api: 0,
            input: String::new(),
            status: DialogStatus::Idle,
            pending: None,
            second_input: false,
            flow_instruction: None,
            flow_waiting: None,
            flow_notice: None,
            flow_started: None,
            instances: stored.instances.clone(),
        }
    }

    /// The highlighted category.
    pub fn selected_category(&self) -> ProviderCategory {
        ProviderCategory::ALL[self.selected_category.min(ProviderCategory::ALL.len() - 1)]
    }

    /// The provider rows the highlighted category holds.
    pub fn visible_providers(&self) -> Vec<&'static ProviderEntry> {
        providers_in(self.selected_category())
    }

    /// Moves the category-list selection to `index` (a click); out-of-
    /// range clicks clamp to the list.
    pub fn select_category_row(&mut self, index: usize) {
        if self.stage == DialogStage::SelectCategory {
            self.selected_category = index.min(ProviderCategory::ALL.len() - 1);
        }
    }

    /// Enter (or a click) on the category list: show its providers.
    pub fn choose_category(&mut self) -> DialogAction {
        if self.stage != DialogStage::SelectCategory {
            return DialogAction::None;
        }
        self.selected = 0;
        self.stage = DialogStage::SelectProvider;
        DialogAction::None
    }

    /// The backend the highlighted provider row configures.
    pub fn selected_provider(&self) -> LoginProvider {
        let providers = self.visible_providers();
        let index = self.selected.min(providers.len().saturating_sub(1));
        providers
            .get(index)
            .map(|entry| entry.kind)
            .unwrap_or(LoginProvider::Google)
    }

    /// Moves the provider-list selection to `index` (a click); out-of-
    /// range clicks clamp to the list.
    pub fn select_provider_row(&mut self, index: usize) {
        if self.stage == DialogStage::SelectProvider {
            let count = self.visible_providers().len();
            self.selected = index.min(count.saturating_sub(1));
        }
    }

    /// Enter (or a click) on the provider list: descend into the name
    /// input, or the interactive flow, for the providers that log in
    /// that way.
    pub fn choose_provider(&mut self) -> DialogAction {
        if self.stage != DialogStage::SelectProvider {
            return DialogAction::None;
        }
        let provider = self.selected_provider();
        self.pending = Some(PendingInstance {
            provider,
            name: self.name_suggestion(provider),
            base_url: None,
            api: None,
        });
        self.input = self.pending_name();
        self.status = DialogStatus::Idle;
        self.stage = DialogStage::NameInstance;
        DialogAction::None
    }

    /// The hint under the input, per the stage.
    pub fn input_hint(&self) -> String {
        match self.stage {
            DialogStage::SelectCategory => {
                "arrows choose · enter for providers · esc cancels".to_owned()
            }
            DialogStage::SelectProvider => "arrows choose · enter to log in · esc back".to_owned(),
            DialogStage::ChooseApi => {
                "arrows choose the API · enter to continue · esc back".to_owned()
            }
            DialogStage::NameInstance => {
                "name this login · enter to continue · esc back".to_owned()
            }
            DialogStage::EnterCredential => {
                let what = match (self.pending.as_ref().map(|p| p.provider), self.second_input) {
                    (
                        Some(
                            LoginProvider::LlamaCpp
                            | LoginProvider::Strata
                            | LoginProvider::QEngine,
                        ),
                        false,
                    ) => "enter the server URL",
                    (
                        Some(
                            LoginProvider::LlamaCpp
                            | LoginProvider::Strata
                            | LoginProvider::QEngine,
                        ),
                        true,
                    ) => "enter the bearer key (empty for none)",
                    (Some(LoginProvider::OpenAiCompatible), false) => {
                        "enter the base URL (required)"
                    }
                    _ => "enter the API key",
                };
                format!("{what} · ctrl-v paste · enter when done · esc back")
            }
            DialogStage::Flow => {
                if self.flow_url().is_some() {
                    "enter opens · c copies the link · esc cancels".to_owned()
                } else {
                    "esc cancels the login".to_owned()
                }
            }
        }
    }

    /// The input's label, per the stage's prompt.
    pub fn input_label(&self) -> &'static str {
        match self.stage {
            DialogStage::ChooseApi => "",
            DialogStage::NameInstance => "name: ",
            DialogStage::EnterCredential => {
                match (self.pending.as_ref().map(|p| p.provider), self.second_input) {
                    (
                        Some(
                            LoginProvider::LlamaCpp
                            | LoginProvider::Strata
                            | LoginProvider::QEngine,
                        ),
                        false,
                    ) => "server URL: ",
                    (Some(LoginProvider::OpenAiCompatible), false) => "base URL: ",
                    _ => "API key: ",
                }
            }
            _ => "",
        }
    }

    /// The rendered echo of the input: secrets mask to bullets (no key
    /// material ever rendered); a URL or an instance name is not secret,
    /// so it shows.
    pub fn masked_input(&self) -> String {
        let secret = match self.stage {
            DialogStage::ChooseApi | DialogStage::NameInstance => false,
            DialogStage::EnterCredential => match self.pending.as_ref().map(|p| p.provider) {
                Some(LoginProvider::LlamaCpp | LoginProvider::Strata | LoginProvider::QEngine)
                | Some(LoginProvider::OpenAiCompatible) => self.second_input,
                _ => true,
            },
            _ => true,
        };
        if secret {
            "\u{2022}".repeat(self.input.chars().count())
        } else {
            self.input.clone()
        }
    }

    /// A bracketed paste landed on a text input. A name, a key, or a
    /// server URL is a single line: control characters, newlines above
    /// all, the trailing one a stray copy loves to carry, are dropped.
    pub fn paste(&mut self, text: &str) {
        if matches!(
            self.stage,
            DialogStage::NameInstance | DialogStage::EnterCredential
        ) {
            self.input.extend(text.chars().filter(|c| !c.is_control()));
        }
    }

    /// Handles one keypress.
    pub fn handle_key(&mut self, key: KeyEvent) -> DialogAction {
        // ctrl-v never reaches this dialog: the app reads the clipboard
        // off the key handler and lands the text through `paste`, the
        // same road a bracketed paste takes. A synchronous read here ran
        // the connection round trip on the thread that draws the frame.
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return DialogAction::None;
        }
        match self.stage {
            DialogStage::SelectCategory => self.handle_category_key(key),
            DialogStage::SelectProvider => self.handle_provider_key(key),
            DialogStage::ChooseApi => self.handle_api_choice_key(key),
            DialogStage::NameInstance => self.handle_name_key(key),
            DialogStage::EnterCredential => self.handle_credential_key(key),
            DialogStage::Flow => self.handle_flow_key(key),
        }
    }

    /// Keys on the category list: arrows choose, enter shows the
    /// category's providers, esc closes the dialog.
    fn handle_category_key(&mut self, key: KeyEvent) -> DialogAction {
        match key.code {
            KeyCode::Up | KeyCode::Down => {
                let count = ProviderCategory::ALL.len() as isize;
                let step = if key.code == KeyCode::Down { 1 } else { -1 };
                self.selected_category =
                    ((self.selected_category as isize + step).rem_euclid(count)) as usize;
                DialogAction::None
            }
            KeyCode::Enter => self.choose_category(),
            KeyCode::Esc => DialogAction::Close,
            _ => DialogAction::None,
        }
    }

    /// Keys on the request-shape choice: arrows choose, enter records
    /// the choice and descends into the key input, esc returns to the
    /// base-URL prompt.
    fn handle_api_choice_key(&mut self, key: KeyEvent) -> DialogAction {
        match key.code {
            KeyCode::Up | KeyCode::Down => {
                let step = if key.code == KeyCode::Down { 1 } else { -1 };
                self.selected_api = ((self.selected_api as isize + step)
                    .rem_euclid(API_CHOICES.len() as isize))
                    as usize;
                DialogAction::None
            }
            KeyCode::Enter => self.choose_api(),
            KeyCode::Esc => {
                // Back to the URL prompt: the choice is unmade, the URL
                // re-asked, exactly as arriving here found it.
                self.selected_api = 0;
                self.stage = DialogStage::EnterCredential;
                self.second_input = false;
                self.input.clear();
                self.status = DialogStatus::Idle;
                DialogAction::None
            }
            _ => DialogAction::None,
        }
    }

    /// Records the highlighted request shape and descends into the key
    /// input, the stage the URL prompt would have led to.
    fn choose_api(&mut self) -> DialogAction {
        let Some(pending) = self.pending.as_mut() else {
            return DialogAction::None;
        };
        let Some((_, api)) = API_CHOICES.get(self.selected_api) else {
            return DialogAction::None;
        };
        pending.api = Some(*api);
        self.second_input = true;
        self.input.clear();
        self.status = DialogStatus::Idle;
        self.stage = DialogStage::EnterCredential;
        DialogAction::None
    }

    /// Sets the highlighted row on the choice stage (a mouse click).
    pub fn select_api_row(&mut self, index: usize) {
        if index < API_CHOICES.len() {
            self.selected_api = index;
        }
    }

    /// Keys on the provider list: arrows choose, enter descends into the
    /// name input, esc returns to the category list.
    fn handle_provider_key(&mut self, key: KeyEvent) -> DialogAction {
        match key.code {
            KeyCode::Up | KeyCode::Down => {
                let count = self.visible_providers().len() as isize;
                let step = if key.code == KeyCode::Down { 1 } else { -1 };
                self.selected = ((self.selected as isize + step).rem_euclid(count)) as usize;
                DialogAction::None
            }
            KeyCode::Enter => self.choose_provider(),
            KeyCode::Esc => {
                self.selected = 0;
                self.stage = DialogStage::SelectCategory;
                DialogAction::None
            }
            _ => DialogAction::None,
        }
    }

    /// Keys while naming the instance: enter accepts a non-blank name
    /// and descends into the credential input, or starts the provider's
    /// interactive flow, for the providers that log in that way, esc
    /// returns to the provider list.
    fn handle_name_key(&mut self, key: KeyEvent) -> DialogAction {
        match key.code {
            KeyCode::Char(c) => {
                self.input.push(c);
                DialogAction::None
            }
            KeyCode::Backspace => {
                self.input.pop();
                DialogAction::None
            }
            KeyCode::Enter => {
                if self.input.trim().is_empty() {
                    return DialogAction::None;
                }
                if let Some(pending) = self.pending.as_mut() {
                    pending.name = self.input.trim().to_owned();
                }
                self.input.clear();
                if self
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.provider.uses_flow())
                {
                    // A flow provider has no key to type: the stage
                    // flips and the app spawns the flow.
                    self.status = DialogStatus::Validating;
                    self.flow_instruction = None;
                    self.flow_waiting = None;
                    self.flow_started = Some(std::time::Instant::now());
                    self.stage = DialogStage::Flow;
                    return DialogAction::StartFlow;
                }
                self.second_input = false;
                self.stage = DialogStage::EnterCredential;
                DialogAction::None
            }
            KeyCode::Esc => {
                self.input.clear();
                self.status = DialogStatus::Idle;
                self.pending = None;
                self.stage = DialogStage::SelectProvider;
                DialogAction::None
            }
            _ => DialogAction::None,
        }
    }

    /// Keys while typing the credential: enter validates, after
    /// capturing the first prompt's URL for the providers that ask one,
    /// esc returns to the name input.
    fn handle_credential_key(&mut self, key: KeyEvent) -> DialogAction {
        match key.code {
            KeyCode::Char(c) => {
                self.input.push(c);
                DialogAction::None
            }
            KeyCode::Backspace => {
                self.input.pop();
                DialogAction::None
            }
            KeyCode::Enter => {
                let provider = self.pending.as_ref().map(|p| p.provider);
                if !self.second_input && provider.is_some_and(LoginProvider::asks_base_url) {
                    // The URL prompt: captured, then the key is asked. A
                    // custom endpoint must name its host, so an empty
                    // line stays put.
                    let url = self.input.trim().to_owned();
                    if provider.is_some_and(LoginProvider::base_url_required) && url.is_empty() {
                        return DialogAction::None;
                    }
                    if let Some(pending) = self.pending.as_mut() {
                        pending.base_url = Some(url);
                        pending.api = None;
                    }
                    self.input.clear();
                    self.status = DialogStatus::Idle;
                    if provider == Some(LoginProvider::OpenAiCompatible) {
                        // A custom endpoint's dialect is its route's to
                        // disown: the choice stage asks before the key.
                        self.selected_api = 0;
                        self.stage = DialogStage::ChooseApi;
                        return DialogAction::None;
                    }
                    self.second_input = true;
                    return DialogAction::None;
                }
                self.submit()
            }
            KeyCode::Esc => {
                self.input = self.pending_name();
                self.second_input = false;
                self.status = DialogStatus::Idle;
                self.stage = DialogStage::NameInstance;
                DialogAction::None
            }
            _ => DialogAction::None,
        }
    }

    /// The link the running flow is waiting on, once it has reported
    /// one. The flow stage renders it as a host label and the buttons
    /// open or copy the full string.
    pub fn flow_url(&self) -> Option<&str> {
        self.flow_instruction
            .as_ref()
            .and_then(|instruction| instruction.url.as_deref())
    }

    /// Notes the outcome of the open or copy button under the flow.
    pub(crate) fn note_flow(&mut self, notice: impl Into<String>) {
        self.flow_notice = Some(notice.into());
    }

    /// Keys while a flow runs: esc cancels the dialog; enter or `o`
    /// opens the link, `c` copies it. Before the flow reports a URL
    /// the buttons have nothing to act on, so everything but esc is
    /// inert.
    fn handle_flow_key(&mut self, key: KeyEvent) -> DialogAction {
        match key.code {
            KeyCode::Esc => DialogAction::CloseCancelFlow,
            KeyCode::Enter | KeyCode::Char('o') | KeyCode::Char('O')
                if self.flow_url().is_some() =>
            {
                DialogAction::OpenFlowUrl
            }
            KeyCode::Char('c') | KeyCode::Char('C') if self.flow_url().is_some() => {
                DialogAction::CopyFlowUrl
            }
            _ => DialogAction::None,
        }
    }

    /// The name the pending instance will land under; empty outside the
    /// add flow.
    fn pending_name(&self) -> String {
        self.pending
            .as_ref()
            .map(|p| p.name.clone())
            .unwrap_or_default()
    }

    /// A deduped default name for a new instance of `provider`: the
    /// provider's own name, numbered when taken.
    fn name_suggestion(&self, provider: LoginProvider) -> String {
        let base = provider.default_name();
        if !self.instances.contains_key(base) {
            return base.to_owned();
        }
        (2..)
            .map(|n| format!("{base} {n}"))
            .find(|name| !self.instances.contains_key(name))
            .unwrap_or_else(|| format!("{base} {}", self.instances.len() + 1))
    }

    /// Enter on the final credential prompt: validate, unless a
    /// validation is already in flight. A llama.cpp, Strata, or QEngine bearer key may be
    /// blank (an open server); every other key must be filled.
    fn submit(&mut self) -> DialogAction {
        if matches!(self.status, DialogStatus::Validating) {
            return DialogAction::None;
        }
        let blank = self.input.trim().is_empty();
        let key_optional = self.second_input
            && matches!(
                self.pending.as_ref().map(|p| p.provider),
                Some(LoginProvider::LlamaCpp | LoginProvider::Strata | LoginProvider::QEngine)
            );
        if blank && !key_optional {
            return DialogAction::None;
        }
        self.status = DialogStatus::Validating;
        DialogAction::Validate
    }

    /// Records the validation outcome: an error renders inline and
    /// allows retrying; success leaves the transition to the app (it
    /// needs the models and the store).
    pub fn on_validated(&mut self, result: &Result<Vec<ModelCard>, String>) {
        if let Err(message) = result {
            self.status = DialogStatus::Error(message.clone());
        }
    }
}

/// What one add-profile dialog keypress means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileDialogAction {
    /// Nothing to do.
    None,
    /// Enter on a fresh non-blank name: the app creates the profile.
    Submit,
    /// Esc left the dialog.
    Close,
}

/// The pop-in dialog over the Profiles page: one line naming the profile
/// to create. Creation is the app's; the dialog collects the name and
/// refuses the names the registry already holds.
#[derive(Debug, Default)]
pub struct AddProfileDialog {
    /// The line being typed.
    pub input: String,
    /// The profile names taken when the dialog opened. The dialog is
    /// modal, so a snapshot cannot go stale.
    taken: BTreeSet<String>,
    /// Why the last enter did not submit, when it did not: the text the
    /// status line renders.
    pub error: Option<String>,
}

impl AddProfileDialog {
    /// An empty dialog, deduping names against the config's registry.
    pub fn new(profiles: &BTreeMap<String, rhema_config::Profile>) -> Self {
        Self {
            input: String::new(),
            taken: profiles.keys().cloned().collect(),
            error: None,
        }
    }

    /// The typed name, trimmed; blank names never submit.
    pub fn name(&self) -> &str {
        self.input.trim()
    }

    /// A bracketed paste landed on the input. A name is a single line:
    /// control characters, newlines above all, the trailing one a
    /// stray copy loves to carry, are dropped.
    pub fn paste(&mut self, text: &str) {
        self.input.extend(text.chars().filter(|c| !c.is_control()));
    }

    /// Handles one keypress. Printable keys and backspace edit, enter
    /// submits a fresh non-blank name, esc closes. ctrl-v is the app's:
    /// it reads the clipboard off the key handler and lands the text
    /// through `paste`, like the add-instance dialog's line.
    pub fn handle_key(&mut self, key: KeyEvent) -> ProfileDialogAction {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return ProfileDialogAction::None;
        }
        match key.code {
            KeyCode::Char(c) => {
                self.input.push(c);
                self.error = None;
                ProfileDialogAction::None
            }
            KeyCode::Backspace => {
                self.input.pop();
                self.error = None;
                ProfileDialogAction::None
            }
            KeyCode::Enter => {
                let name = self.name().to_owned();
                if name.is_empty() {
                    return ProfileDialogAction::None;
                }
                if self.taken.contains(&name) {
                    self.error = Some(format!("a profile named {name} already exists"));
                    return ProfileDialogAction::None;
                }
                ProfileDialogAction::Submit
            }
            KeyCode::Esc => ProfileDialogAction::Close,
            _ => ProfileDialogAction::None,
        }
    }
}

// --- Slash commands ---

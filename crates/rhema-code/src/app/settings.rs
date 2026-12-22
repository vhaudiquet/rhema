//! The settings and onboarding screens: what each action does to the
//! app's state, plus the theme, palette, icon, skill, and subagent
//! toggles the pages drive.

use super::*;

impl App {
    /// Opens the settings screen on `section`. `/settings` and `/login`
    /// both land on Providers, the login flow lives there now. The
    /// Providers page edits the session's profile live; the other pages
    /// read snapshots of this moment. Openable mid-turn without
    /// steering the running turn.
    pub fn open_settings_at(&mut self, section: SettingsSection) {
        let mut settings = Self::build_settings_screen(
            &self.config,
            &self.options,
            self.session_profile.as_deref(),
            self.home.as_deref(),
            self.config_root.as_deref(),
            self.secret_store(),
        );
        settings.allowance = self.subscription.clone();
        settings.last_turn = self.usage;
        settings.transcript = self
            .agent
            .as_ref()
            .and_then(HostAgent::transcript_stats)
            .or(self.transcript_stats);
        settings.session_cost = self.session_cost;
        settings.model_picker.set_models(self.models.clone());
        settings.model_picker.unavailable = self.catalog_unavailable.clone();
        settings.model_picker.failed = self.catalog_failed.clone();
        settings.sandbox_offered = self.sandbox_offered;
        settings.sandbox_active = self.active_sandbox();
        settings.update = self.update.clone();
        settings.mcp =
            crate::screens::mcp_server_rows(self.mcp.entries(), &self.disabled_mcp_servers);
        settings.websearch_enabled = settings.stored.is_websearch_enabled();
        settings.websearch = crate::screens::websearch_rows(
            &settings.stored.websearch,
            &settings.stored.websearch_order,
        );
        settings.decision_enabled = settings.stored.is_decision_enabled();
        settings.decision = crate::screens::decision_rows(
            settings.stored.decision.as_ref(),
            self.secrets.as_deref(),
        );
        settings.sync_current_model();
        settings.focus_section(section);
        self.screen = Screen::Settings(Box::new(settings));
        self.sync_provider_usage_page();
    }

    /// Copies the current profile's account-usage states into the open
    /// settings screen. A no-op when settings is closed.
    pub(crate) fn sync_provider_usage_page(&mut self) {
        let profile = match &self.screen {
            Screen::Settings(settings) => settings.profile.clone(),
            _ => return,
        };
        let usage = self
            .provider_usage
            .iter()
            .filter(|((name, _), _)| name == &profile)
            .map(|((_, instance), usage)| (instance.clone(), usage.clone()))
            .collect();
        if let Screen::Settings(settings) = &mut self.screen
            && settings.profile == profile
        {
            settings.provider_usage = usage;
        }
    }

    /// Marks every login on the Providers page with a fresh usage request
    /// and returns the endpoint calls the runner must start. Providers
    /// without an endpoint, or without readable credentials, settle inline
    /// instead of producing a network request.
    pub(crate) fn prepare_provider_usage_fetch(&mut self) -> Vec<ProviderUsageFetch> {
        let profile_name = match &self.screen {
            Screen::Settings(settings) => settings.profile.clone(),
            _ => self
                .session_profile
                .clone()
                .unwrap_or_else(|| rhema_config::DEFAULT_PROFILE.to_owned()),
        };
        let profile = self.config.effective(Some(&profile_name));
        let names: BTreeSet<String> = profile.instances.keys().cloned().collect();
        self.provider_usage
            .retain(|(name, instance), _| name != &profile_name || names.contains(instance));

        let mut fetches = Vec::new();
        for (name, instance) in profile.instance_entries() {
            let name = name.to_owned();
            let (status, backend) = if !Backend::kind_reports_usage(&instance.provider) {
                (ProviderUsageStatus::Loaded(Ok(None)), None)
            } else {
                match Backend::from_instance_named_with_store(
                    &name,
                    &profile,
                    self.secrets.as_ref(),
                ) {
                    Some(backend) => (ProviderUsageStatus::Loading, Some(backend)),
                    None => (
                        ProviderUsageStatus::Loaded(Err("credentials unavailable".to_owned())),
                        None,
                    ),
                }
            };
            self.provider_usage_seq = self.provider_usage_seq.wrapping_add(1);
            let request = self.provider_usage_seq;
            self.provider_usage.insert(
                (profile_name.clone(), name.clone()),
                ProviderUsage { request, status },
            );
            if let Some(backend) = backend {
                fetches.push(ProviderUsageFetch {
                    profile: profile_name.clone(),
                    instance: name,
                    request,
                    backend,
                });
            }
        }
        self.sync_provider_usage_page();
        fetches
    }

    /// Assembles the settings screen: the live Providers page over the
    /// session's profile, plus the other pages' snapshots.
    pub(crate) fn build_settings_screen(
        config: &Config,
        options: &RunOptions,
        session_profile: Option<&str>,
        home: Option<&Path>,
        config_root: Option<&Path>,
        secrets: Option<&dyn rhema_config::secrets::SecretStore>,
    ) -> SettingsScreen {
        let effective = config.effective(session_profile);
        let workspace =
            std::fs::canonicalize(&options.workspace).unwrap_or_else(|_| options.workspace.clone());
        let agents_dir = home.map(|home| rhema_config::Home::under_home(home).agents_skills());
        let global_skills = config_root.map(|root| root.join("skills"));
        let skills = skill_rows(
            agents_dir.as_deref(),
            global_skills.as_deref(),
            &workspace,
            &config.skills_disabled,
        );
        let mut settings = SettingsScreen::new();
        settings.colors = options.colors;
        settings.theme_dark = options.theme == crate::palette::ThemeKind::Dark;
        settings.icons_nerd = options.icons == crate::icons::Flavor::Nerd;
        settings.background_native = options.background == crate::palette::Background::Native;
        settings.cursor = options.cursor;
        settings.scrollbar = options.scrollbar;
        settings.title_mode = config.title_mode;
        settings.profile = session_profile
            .unwrap_or(rhema_config::DEFAULT_PROFILE)
            .to_owned();
        settings.stored = effective;
        settings.profiles =
            crate::screens::profile_rows(&config.profiles, session_profile, secrets);
        settings.skills = skills;
        settings.skills_global_dir = global_skills.map(|dir| dir.to_string_lossy().into_owned());
        settings.skills_workspace_dir = workspace
            .join(".rhema")
            .join("skills")
            .to_string_lossy()
            .into_owned();
        settings.subagent_jobs = config.subagent_jobs;
        settings.config_path = rhema_config::Home::discover()
            .map(|home| home.config_file())
            .ok()
            .map(|path| path.to_string_lossy().into_owned());
        settings.workspace = workspace.to_string_lossy().into_owned();
        settings.profile_count = config.profiles.len();
        settings
    }

    /// Copies the update state into the open settings page, so the
    /// Update page keeps telling the truth while a check or an install
    /// runs behind it. A no-op when the screen is not open.
    pub(crate) fn sync_update_page(&mut self) {
        if let Screen::Settings(settings) = &mut self.screen {
            settings.update = self.update.clone();
        }
    }

    /// Starts the update flow `/update` shares with `rhema update`: the
    /// install when a newer release is already known, otherwise the
    /// check, and the install follows its answer. A run already out is
    /// left alone.
    pub(crate) fn start_update(&mut self) -> Vec<Effect> {
        use crate::screens::{UpdateCheck, UpdateInstall};
        if self.update.install == UpdateInstall::Running {
            self.push_notice("an update is already running");
            return Vec::new();
        }
        if self.update.update_available() {
            self.update.install = UpdateInstall::Running;
            self.sync_update_page();
            return vec![Effect::InstallUpdate];
        }
        self.update.install_after_check = true;
        self.update.check = UpdateCheck::Checking;
        self.sync_update_page();
        self.push_notice("checking for updates");
        vec![Effect::CheckForUpdates]
    }

    /// Rebuilds the MCP page's snapshot from the config and the
    /// session's muted set, keeping the selection inside the shrunken
    /// list. A no-op when the settings screen is not open.
    pub(crate) fn refresh_mcp_page(&mut self) {
        let Screen::Settings(settings) = &mut self.screen else {
            return;
        };
        settings.mcp_dialog = None;
        settings.stored = self.config.effective(self.session_profile.as_deref());
        settings.mcp =
            crate::screens::mcp_server_rows(self.mcp.entries(), &self.disabled_mcp_servers);
        let rows = settings.mcp.len() + 1;
        if settings.row >= rows {
            settings.row = rows.saturating_sub(1);
        }
    }

    /// Enter on the MCP page's add row: the dialog opens, refusing the
    /// profile's current server names.
    pub(crate) fn open_mcp_dialog(&mut self) {
        let Screen::Settings(settings) = &mut self.screen else {
            return;
        };
        let taken = self.mcp.entries().keys().cloned().collect();
        settings.mcp_dialog = Some(crate::screens::AddMcpServerDialog::new(taken));
    }

    /// Flips a server's muted state: the config's
    /// `disabled_mcp_servers` set flips with the session's live copy
    /// (the `skills_disabled` twin, now a config field), the change
    /// persists through save_config, and the running agent rebuilds
    /// carrying the conversation over, the prompt carries the MCP
    /// section, so the very next turn sees it. The open row follows.
    pub(crate) fn toggle_mcp_server(&mut self, name: &str) {
        let muted = !self.disabled_mcp_servers.contains(name);
        if muted {
            self.disabled_mcp_servers.insert(name.to_owned());
        } else {
            self.disabled_mcp_servers.remove(name);
        }
        if muted {
            self.config.disabled_mcp_servers.insert(name.to_owned());
        } else {
            self.config.disabled_mcp_servers.remove(name);
        }
        self.mcp.set_disabled(self.disabled_mcp_servers.clone());
        self.mcp.reprobe();
        if let Screen::Settings(settings) = &mut self.screen {
            for row in &mut settings.mcp {
                if row.name == name {
                    row.disabled = muted;
                }
            }
        }
        let notice = if muted {
            format!("the {name} server is muted, saved and applied to new turns")
        } else {
            format!("the {name} server is unmuted, saved and applied to new turns")
        };
        self.transcript.push_notice(&notice);
        if self.save_config() {
            // The prompt and the shell env both carry the wiring, so
            // the running agent rebuilds exactly like a skill toggle;
            // a running turn defers the rebuild to its end.
            let _ = self.rebuild_live_agent(false);
        }
    }

    /// The add-server dialog's accepted entry: it lands in the
    /// sandbox's MCP config, not the host profile. The running agent
    /// rebuilds so the next turn's prompt carries the new server.
    pub(crate) fn submit_mcp_server(&mut self) -> Vec<Effect> {
        let built = match &self.screen {
            Screen::Settings(settings) => settings
                .mcp_dialog
                .as_ref()
                .and_then(|dialog| dialog.build().ok()),
            _ => None,
        };
        let Some((name, entry)) = built else {
            return Vec::new();
        };
        if self.mcp.entries().contains_key(&name) {
            self.transcript
                .push_notice(&format!("a server named {name} already exists"));
            return Vec::new();
        }
        self.mcp.insert(name.clone(), entry);
        if let Err(err) = self.mcp.save_and_probe() {
            self.mcp.remove(&name);
            self.transcript
                .push_notice(&format!("the {name} server was not saved: {err}"));
            return Vec::new();
        }
        self.refresh_mcp_page();
        let _ = self.rebuild_live_agent(false);
        self.transcript.push_notice(&format!(
            "added the {name} server to this sandbox, the agent rebuilt with it"
        ));
        Vec::new()
    }

    /// `y` on the removal confirm: the entry leaves the sandbox's MCP
    /// config and the running agent rebuilds without it.
    pub(crate) fn remove_mcp_server(&mut self) -> Vec<Effect> {
        let Some(name) = (match &self.screen {
            Screen::Settings(settings) => settings.selected_mcp_server().map(str::to_owned),
            _ => None,
        }) else {
            return Vec::new();
        };
        let Some(entry) = self.mcp.entries().get(&name).cloned() else {
            return Vec::new();
        };
        if !self.mcp.remove(&name) {
            return Vec::new();
        }
        if let Err(err) = self.mcp.save_and_probe() {
            self.mcp.insert(name.clone(), entry);
            self.transcript
                .push_notice(&format!("the {name} server was not removed: {err}"));
            return Vec::new();
        }
        self.disabled_mcp_servers.remove(&name);
        self.config.disabled_mcp_servers.remove(&name);
        let _ = self.save_config();
        self.mcp.set_disabled(self.disabled_mcp_servers.clone());
        self.refresh_mcp_page();
        let _ = self.rebuild_live_agent(false);
        self.transcript
            .push_notice(&format!("removed the {name} server"));
        Vec::new()
    }

    /// Ask whether the same gateway key should serve decision models.
    /// `None` when the profile already holds a decision instance of
    /// that kind, so a second login does not repeat the question.
    fn companion_decision_followup(
        &self,
        provider: crate::screens::CompanionProvider,
        profile: &str,
        instance: &str,
    ) -> Option<crate::screens::ProviderFollowUp> {
        let effective = self.config.effective(Some(profile));
        let covered = effective.decision.as_ref().is_some_and(|section| {
            section
                .instances
                .values()
                .any(|entry| entry.provider == provider.config_name())
        });
        (!covered).then(|| crate::screens::ProviderFollowUp::Decision {
            provider,
            profile: profile.to_owned(),
            instance: instance.to_owned(),
        })
    }

    /// Ask whether the same gateway key should serve hosted web search.
    /// `None` when the kind has no search route or the profile already
    /// holds one.
    fn companion_websearch_followup(
        &self,
        provider: crate::screens::CompanionProvider,
        profile: &str,
        instance: &str,
    ) -> Option<crate::screens::ProviderFollowUp> {
        if !provider.supports_websearch() {
            return None;
        }
        let effective = self.config.effective(Some(profile));
        let covered = effective
            .websearch
            .values()
            .any(|entry| entry.provider == provider.config_name());
        (!covered).then(|| crate::screens::ProviderFollowUp::WebSearch {
            provider,
            profile: profile.to_owned(),
            instance: instance.to_owned(),
        })
    }

    /// The questions that follow a gateway login: decision models
    /// first, then web search when the gateway serves it. Both skip
    /// when the profile already has that companion.
    pub(crate) fn companion_followup(
        &self,
        provider: crate::screens::CompanionProvider,
        profile: &str,
        instance: &str,
    ) -> Option<crate::screens::ProviderFollowUp> {
        self.companion_decision_followup(provider, profile, instance)
            .or_else(|| self.companion_websearch_followup(provider, profile, instance))
    }

    /// Answers the current follow-up question: `yes` writes the
    /// companion instance, then the next question (if any) replaces
    /// this one.
    pub(crate) fn answer_provider_followup(&mut self, yes: bool) {
        let Some(followup) = self.provider_followup.take() else {
            return;
        };
        if yes {
            match &followup {
                crate::screens::ProviderFollowUp::Decision {
                    provider,
                    profile,
                    instance,
                } => self.add_companion_decision(*provider, profile, instance),
                crate::screens::ProviderFollowUp::WebSearch {
                    provider,
                    profile,
                    instance,
                } => self.add_companion_websearch(*provider, profile, instance),
            }
        }
        if let crate::screens::ProviderFollowUp::Decision {
            provider,
            profile,
            instance,
        } = &followup
        {
            self.provider_followup =
                self.companion_websearch_followup(*provider, profile, instance);
        }
    }

    /// Adds the gateway's decision route under the same key: the
    /// instance named after the provider login, the key placed through
    /// the secret store, and the default set when the section had
    /// none. Persisted with the provider's save.
    fn add_companion_decision(
        &mut self,
        provider: crate::screens::CompanionProvider,
        profile: &str,
        instance: &str,
    ) {
        let (key, base_url) = {
            let effective = self.config.effective(Some(profile));
            let Some(stored) = effective.instances.get(instance) else {
                self.transcript.push_notice(&format!(
                    "cannot add decision models: {instance} is no longer in {profile}"
                ));
                return;
            };
            let Some(key) = effective.instance_api_key(stored, self.secret_store()) else {
                self.transcript.push_notice(&format!(
                    "cannot add decision models: {instance} has no key"
                ));
                return;
            };
            let base_url = (provider == crate::screens::CompanionProvider::OpenCode)
                .then(|| opencode_decision_root(stored.base_url.as_deref()))
                .flatten();
            (key, base_url)
        };
        let secrets = self.secrets.clone();
        let mut added = None;
        let kind = provider.config_name();
        self.config.set_for_profile(Some(profile), |settings| {
            let named = {
                let section = settings
                    .decision
                    .get_or_insert_with(rhema_config::DecisionSettings::default);
                let name = companion_name(
                    instance,
                    &section.instances.keys().cloned().collect::<Vec<_>>(),
                );
                section.instances.insert(
                    name.clone(),
                    rhema_config::DecisionInstance {
                        provider: kind.to_owned(),
                        api_key: None,
                        secret_ref: None,
                        model: None,
                        account_id: None,
                        base_url: base_url.clone(),
                    },
                );
                if section.instance.is_none() {
                    section.instance = Some(name.clone());
                }
                name
            };
            settings.place_decision_key(&named, &key, secrets.as_deref());
            added = Some(named);
        });
        if !self.save_config() {
            return;
        }
        let _ = self.rebuild_live_agent(false);
        if let Some(name) = added {
            self.transcript.push_notice(&format!(
                "added {} decision models as {name}, saved",
                provider.display_name()
            ));
        }
    }

    /// Adds the gateway's hosted search instance under the same key,
    /// at the end of the profile's chain.
    fn add_companion_websearch(
        &mut self,
        provider: crate::screens::CompanionProvider,
        profile: &str,
        instance: &str,
    ) {
        if !provider.supports_websearch() {
            return;
        }
        let key = {
            let effective = self.config.effective(Some(profile));
            let Some(stored) = effective.instances.get(instance) else {
                self.transcript.push_notice(&format!(
                    "cannot add web search: {instance} is no longer in {profile}"
                ));
                return;
            };
            let Some(key) = effective.instance_api_key(stored, self.secret_store()) else {
                self.transcript
                    .push_notice(&format!("cannot add web search: {instance} has no key"));
                return;
            };
            key
        };
        let secrets = self.secrets.clone();
        let mut added = None;
        let kind = provider.config_name();
        self.config.set_for_profile(Some(profile), |settings| {
            let name = companion_name(
                instance,
                &settings.websearch.keys().cloned().collect::<Vec<_>>(),
            );
            settings.websearch.insert(
                name.clone(),
                rhema_config::WebSearchInstance {
                    provider: kind.to_owned(),
                    api_key: None,
                    secret_ref: None,
                    base_url: None,
                },
            );
            settings.place_websearch_key(&name, &key, secrets.as_deref());
            if !settings.websearch_order.contains(&name) {
                settings.websearch_order.push(name.clone());
            }
            added = Some(name);
        });
        if !self.save_config() {
            return;
        }
        let _ = self.rebuild_live_agent(false);
        if let Some(name) = added {
            self.transcript.push_notice(&format!(
                "added {} web search as {name}, saved",
                provider.display_name()
            ));
        }
    }

    /// Flips the profile's `search` switch: persisted, the open page's
    /// row follows, and the running agent rebuilds so the function and
    /// prompt section appear or go. A running turn defers the rebuild
    /// to its end, the other mid-turn toggles' rule.
    pub(crate) fn set_websearch_enabled(&mut self, enabled: bool) {
        if self.effective().is_websearch_enabled() == enabled {
            let state = if enabled { "on" } else { "off" };
            self.transcript
                .push_notice(&format!("web search is already {state}"));
            return;
        }
        self.config
            .set_for_profile(self.session_profile.as_deref(), |profile| {
                profile.websearch_enabled = Some(enabled);
            });
        if !self.save_config() {
            return;
        }
        if let Screen::Settings(settings) = &mut self.screen {
            settings.websearch_enabled = enabled;
        }
        let rebuilt = self.rebuild_live_agent(false);
        let providers = self.effective().websearch.len();
        let state = if enabled { "on" } else { "off" };
        if enabled && providers == 0 {
            self.transcript.push_notice(&format!(
                "web search {state}, but this profile has no provider; add one in settings"
            ));
        } else {
            self.transcript.push_notice(&format!("web search {state}"));
        }
        if let Err(err) = rebuilt {
            self.error = Some(err);
        }
    }

    /// Flips the profile's `decide` switch, the web search switch's
    /// twin: persisted, the open page follows, the agent rebuilds.
    pub(crate) fn set_decision_enabled(&mut self, enabled: bool) {
        if self.effective().is_decision_enabled() == enabled {
            let state = if enabled { "on" } else { "off" };
            self.transcript
                .push_notice(&format!("decision models are already {state}"));
            return;
        }
        self.config
            .set_for_profile(self.session_profile.as_deref(), |profile| {
                profile.decision_enabled = Some(enabled);
            });
        if !self.save_config() {
            return;
        }
        if let Screen::Settings(settings) = &mut self.screen {
            settings.decision_enabled = enabled;
        }
        let rebuilt = self.rebuild_live_agent(false);
        let configured = self
            .effective()
            .decision
            .as_ref()
            .is_some_and(|section| !section.instances.is_empty())
            || rhema_decision_registry::is_configured(Some(&self.effective()), self.secret_store());
        let state = if enabled { "on" } else { "off" };
        if enabled && !configured {
            self.transcript.push_notice(&format!(
                "decision models {state}, but this profile has no provider; add one in settings"
            ));
        } else {
            self.transcript
                .push_notice(&format!("decision models {state}"));
        }
        if let Err(err) = rebuilt {
            self.error = Some(err);
        }
    }

    /// Rebuilds the web search page's snapshot from the config,
    /// keeping the selection inside the shrunken list. A no-op when
    /// the settings screen is not open.
    pub(crate) fn refresh_websearch_page(&mut self) {
        let Screen::Settings(settings) = &mut self.screen else {
            return;
        };
        settings.websearch_dialog = None;
        settings.stored = self.config.effective(self.session_profile.as_deref());
        settings.websearch_enabled = settings.stored.is_websearch_enabled();
        settings.websearch = crate::screens::websearch_rows(
            &settings.stored.websearch,
            &settings.stored.websearch_order,
        );
        // The rows carry their add row; the switch row leads.
        let rows = settings.websearch.len() + 1;
        if settings.row >= rows {
            settings.row = rows.saturating_sub(1);
        }
    }

    /// Enter on the web search page's add row: the dialog opens,
    /// refusing the profile's current instance names.
    pub(crate) fn open_websearch_dialog(&mut self) {
        let Screen::Settings(settings) = &mut self.screen else {
            return;
        };
        let taken = settings.stored.websearch.keys().cloned().collect();
        settings.websearch_dialog = Some(crate::screens::AddWebSearchDialog::new(taken));
    }

    /// The add-provider dialog's accepted provider: the instance
    /// lands in the profile's `websearch` map, the key goes through
    /// [`rhema_config::Profile::place_websearch_key`] (secret store first,
    /// the literal when no store accepts it), the name joins the
    /// chain order at the end, and the config persists. The running
    /// agent rebuilds, because a first provider flips the wiring
    /// gate: the function and the section exist from the next turn.
    pub(crate) fn submit_websearch_provider(&mut self) -> Vec<Effect> {
        let built = match &self.screen {
            Screen::Settings(settings) => settings
                .websearch_dialog
                .as_ref()
                .and_then(|dialog| dialog.build().ok()),
            _ => None,
        };
        let Some((name, kind, key)) = built else {
            return Vec::new();
        };
        // A keyless kind's dialog key line carries the instance URL,
        // not a key.
        let keyless = rhema_websearch_registry::is_keyless(kind);
        // The dialog dedupes against its opening snapshot; this is
        // the belt for a path that should not exist.
        if self.effective().websearch.contains_key(&name) {
            self.transcript
                .push_notice(&format!("a provider named {name} already exists"));
            return Vec::new();
        }
        let secrets = self.secrets.clone();
        let mut location = None;
        self.config
            .set_for_profile(self.session_profile.as_deref(), |profile| {
                profile.websearch.insert(
                    name.clone(),
                    rhema_config::WebSearchInstance {
                        provider: kind.to_owned(),
                        api_key: None,
                        secret_ref: None,
                        base_url: keyless.then(|| key.clone()),
                    },
                );
                if !keyless {
                    location = profile.place_websearch_key(&name, &key, secrets.as_deref());
                }
                profile.websearch_order.push(name.clone());
            });
        if !self.save_config() {
            return Vec::new();
        }
        self.refresh_websearch_page();
        let where_note = match location {
            _ if keyless => "keyless, the instance url is in the config",
            Some(rhema_config::KeyLocation::Store) => "the key went to the encrypted store",
            _ => "the key stayed in the config file",
        };
        let _ = self.rebuild_live_agent(false);
        self.transcript.push_notice(&format!(
            "added {name} ({kind}) to this profile, {where_note}, the agent rebuilt with it"
        ));
        Vec::new()
    }

    /// `y` on the removal confirm: the instance leaves the profile's
    /// map, its order entry goes with it, and the config persists.
    /// The running agent rebuilds when the last provider went: the
    /// wiring gate closes, the function and the section go away.
    pub(crate) fn remove_websearch_provider(&mut self) -> Vec<Effect> {
        let Some(name) = (match &self.screen {
            Screen::Settings(settings) => settings.selected_websearch().map(str::to_owned),
            _ => None,
        }) else {
            return Vec::new();
        };
        let mut removed = None;
        self.config
            .set_for_profile(self.session_profile.as_deref(), |profile| {
                removed = profile.websearch.remove(&name);
                profile.websearch_order.retain(|entry| entry != &name);
            });
        let Some(removed) = removed else {
            return Vec::new();
        };
        // The secret-store entry goes with the instance, the same rule the
        // provider logins follow: a removed key must not stay in the
        // chain. Best effort; a store that refuses leaves the entry,
        // and that must not pass silently.
        if let Some(id) = removed.secret_ref
            && let Some(store) = self.secret_store()
            && let Err(err) = store.delete(&id)
        {
            self.error = Some(format!(
                "the provider is removed, but its secret-store entry could not be deleted: {err}"
            ));
        }
        if !self.save_config() {
            return Vec::new();
        }
        self.refresh_websearch_page();
        let empty_now = self.effective().websearch.is_empty();
        if !empty_now || !self.turn.running {
            let _ = self.rebuild_live_agent(false);
        }
        self.transcript
            .push_notice(&format!("removed the {name} provider"));
        Vec::new()
    }

    /// `[` or `]` on a provider row: one step up or down the chain.
    /// `[` on an unordered row brings it into the chain at the end.
    /// Persisted with no rebuild: the chain order is read fresh per
    /// `search` invocation, the wiring carries nothing of it.
    pub(crate) fn move_websearch_provider(&mut self, up: bool) {
        let Some(name) = (match &self.screen {
            Screen::Settings(settings) => settings.selected_websearch().map(str::to_owned),
            _ => None,
        }) else {
            return;
        };
        let mut moved = false;
        self.config
            .set_for_profile(self.session_profile.as_deref(), |profile| {
                let Some(pos) = profile.websearch_order.iter().position(|n| n == &name) else {
                    // An unordered row: `[` enrolls it, last in the
                    // chain. `]` does nothing, out of the chain is
                    // not a keypress away.
                    if up {
                        profile.websearch_order.push(name.clone());
                        moved = true;
                    }
                    return;
                };
                let new = if up {
                    pos.saturating_sub(1)
                } else {
                    (pos + 1).min(profile.websearch_order.len() - 1)
                };
                if new != pos {
                    profile.websearch_order.remove(pos);
                    profile.websearch_order.insert(new, name.clone());
                    moved = true;
                }
            });
        if !moved || !self.save_config() {
            return;
        }
        self.refresh_websearch_page();
        self.transcript
            .push_notice(&format!("moved {name} in the search chain, saved"));
    }

    /// Rebuilds the Decision models page's snapshot from the config,
    /// keeping the selection inside the shrunken list. A no-op when
    /// the settings screen is not open.
    pub(crate) fn refresh_decision_page(&mut self) {
        let secrets = self.secrets.clone();
        let Screen::Settings(settings) = &mut self.screen else {
            return;
        };
        settings.decision_dialog = None;
        settings.stored = self.config.effective(self.session_profile.as_deref());
        settings.decision_enabled = settings.stored.is_decision_enabled();
        settings.decision =
            crate::screens::decision_rows(settings.stored.decision.as_ref(), secrets.as_deref());
        let rows = settings.decision.len() + 1;
        if settings.row >= rows {
            settings.row = rows.saturating_sub(1);
        }
    }

    /// Enter on the Decision models page's add row: the dialog opens,
    /// refusing the profile's current instance names.
    pub(crate) fn open_decision_dialog(&mut self) {
        let Screen::Settings(settings) = &mut self.screen else {
            return;
        };
        let taken = settings
            .stored
            .decision
            .as_ref()
            .map(|section| section.instances.keys().cloned().collect())
            .unwrap_or_default();
        settings.decision_dialog = Some(crate::screens::AddDecisionDialog::new(taken));
    }

    /// The add-instance dialog's accepted instance: it lands in the
    /// profile's `decision` section, the key goes through
    /// [`rhema_config::Profile::place_decision_key`] (secret store first,
    /// the literal when no store accepts it), and the config
    /// persists. The running agent rebuilds, because a first instance
    /// flips the wiring gate: the function and the section exist from
    /// the next turn.
    pub(crate) fn submit_decision_provider(&mut self) -> Vec<Effect> {
        let built = match &self.screen {
            Screen::Settings(settings) => settings
                .decision_dialog
                .as_ref()
                .and_then(|dialog| dialog.build().ok()),
            _ => None,
        };
        let Some(built) = built else {
            return Vec::new();
        };
        // The dialog dedupes against its opening snapshot; this is
        // the belt for a path that should not exist.
        if self
            .effective()
            .decision
            .as_ref()
            .is_some_and(|section| section.instances.contains_key(&built.name))
        {
            self.transcript
                .push_notice(&format!("an instance named {} already exists", built.name));
            return Vec::new();
        }
        let secrets = self.secrets.clone();
        let mut location = None;
        self.config
            .set_for_profile(self.session_profile.as_deref(), |profile| {
                let section = profile.decision.get_or_insert_with(Default::default);
                section.instances.insert(
                    built.name.clone(),
                    rhema_config::DecisionInstance {
                        provider: built.kind.to_owned(),
                        api_key: None,
                        secret_ref: None,
                        model: None,
                        account_id: built.account_id.clone(),
                        base_url: built.base_url.clone(),
                    },
                );
                location = profile.place_decision_key(&built.name, &built.key, secrets.as_deref());
            });
        if !self.save_config() {
            return Vec::new();
        }
        self.refresh_decision_page();
        let where_note = match location {
            Some(rhema_config::KeyLocation::Store) => "the key went to the encrypted store",
            _ => "the key stayed in the config file",
        };
        let _ = self.rebuild_live_agent(false);
        self.transcript.push_notice(&format!(
            "added {} ({}) to this profile, {where_note}, the agent rebuilt with it",
            built.name, built.kind
        ));
        Vec::new()
    }

    /// `y` on the removal confirm: the instance leaves the profile's
    /// section, the default goes with it when it was the one (the
    /// first by name serves, [`rhema_config::DecisionSettings::active_instance`]'s
    /// rule), an emptied section leaves the file, and the config
    /// persists. The running agent rebuilds when the last instance
    /// went: the wiring gate may close, the function and the section
    /// go away.
    pub(crate) fn remove_decision_provider(&mut self) -> Vec<Effect> {
        let Some(name) = (match &self.screen {
            Screen::Settings(settings) => settings.selected_decision().map(str::to_owned),
            _ => None,
        }) else {
            return Vec::new();
        };
        let mut removed = None;
        self.config
            .set_for_profile(self.session_profile.as_deref(), |profile| {
                let Some(section) = profile.decision.as_mut() else {
                    return;
                };
                removed = section.instances.remove(&name);
                if section.instance.as_deref() == Some(name.as_str()) {
                    section.instance = None;
                }
                if section.instances.is_empty() {
                    profile.decision = None;
                }
            });
        let Some(removed) = removed else {
            return Vec::new();
        };
        // The secret-store entry goes with the instance, the same rule the
        // provider logins follow: a removed key must not stay in the
        // chain. Best effort; a store that refuses leaves the entry,
        // and that must not pass silently.
        if let Some(id) = removed.secret_ref
            && let Some(store) = self.secret_store()
            && let Err(err) = store.delete(&id)
        {
            self.error = Some(format!(
                "the instance is removed, but its secret-store entry could not be deleted: {err}"
            ));
        }
        if !self.save_config() {
            return Vec::new();
        }
        self.refresh_decision_page();
        let empty_now = self
            .effective()
            .decision
            .as_ref()
            .is_none_or(|section| section.instances.is_empty());
        if !empty_now || !self.turn.running {
            let _ = self.rebuild_live_agent(false);
        }
        self.transcript
            .push_notice(&format!("removed the {name} decision model"));
        Vec::new()
    }

    /// Enter on an instance row: `decide` asks it by default. The
    /// mode reads the profile fresh per call, so the next call
    /// already sees it and no rebuild follows; the config persists.
    pub(crate) fn set_default_decision(&mut self) {
        let Some(name) = (match &self.screen {
            Screen::Settings(settings) => settings.selected_decision().map(str::to_owned),
            _ => None,
        }) else {
            return;
        };
        self.config
            .set_for_profile(self.session_profile.as_deref(), |profile| {
                if let Some(section) = profile.decision.as_mut()
                    && section.instances.contains_key(&name)
                {
                    section.instance = Some(name.clone());
                }
            });
        if !self.save_config() {
            return;
        }
        self.refresh_decision_page();
        self.transcript
            .push_notice(&format!("decide asks {name} by default, saved"));
    }

    /// Enter on the Subagents page's default-model row: opens the shared
    /// model picker over the page with a leading "Same as the session
    /// model" row.
    pub(crate) fn open_subagent_model_picker(&mut self) -> Vec<Effect> {
        let models = self.models.clone();
        let unavailable = self.catalog_unavailable.clone();
        let failed = self.catalog_failed.clone();
        let loading = models.is_empty() || self.catalog_stale;
        if let Screen::Settings(settings) = &mut self.screen {
            settings.subagent_model_picking = true;
            settings.model_picker.set_models(models);
            settings.model_picker.none_label = Some("Same as the session model".to_owned());
            settings.model_picker.unavailable = unavailable;
            settings.model_picker.failed = failed;
            settings.model_picker.status = ModelPickerStatus::Ready;
            settings.model_picker.filter.clear();
            settings.model_picker.selected = 0;
            if loading {
                settings.model_picker.start_loading();
            }
        }
        if loading {
            return self.ask_models_catalog();
        }
        Vec::new()
    }

    /// Esc out of the default-model picker: back to the Subagents page
    /// with the default-model row selected.
    pub(crate) fn close_subagent_model_picker(&mut self) {
        if let Screen::Settings(settings) = &mut self.screen {
            settings.subagent_model_picking = false;
            settings.model_picker.none_label = None;
            settings.model_picker.filter.clear();
            settings.row = 1;
        }
    }

    /// Enter in the default-model picker: the highlighted model becomes
    /// the profile's default subagent model, spelled `<namespace>/<id>`
    /// with the instance's normalized namespace.
    pub(crate) fn choose_subagent_model(&mut self) -> Vec<Effect> {
        let picked = match &self.screen {
            Screen::Settings(settings) => settings.model_picker.selected_row().map(|row| {
                (
                    row.provider().to_owned(),
                    row.instance().map(str::to_owned),
                    row.id().to_owned(),
                )
            }),
            _ => None,
        };
        let Some((provider, instance, id)) = picked else {
            return Vec::new();
        };
        let namespace = crate::screens::model_namespace(instance.as_deref(), &provider);
        self.set_subagent_model(Some(format!("{namespace}/{id}")))
    }

    /// The "Same as the session model" row: clears the profile's
    /// default subagent model.
    pub(crate) fn choose_subagent_model_same(&mut self) -> Vec<Effect> {
        self.set_subagent_model(None)
    }

    /// Persists the profile's default subagent model and rebuilds the
    /// live agent so the next subagent run picks it up. `None` means
    /// the session's model applies.
    fn set_subagent_model(&mut self, spelling: Option<String>) -> Vec<Effect> {
        if self.turn.running {
            self.transcript
                .push_notice("a turn is running; the subagent model pick waits for it to finish");
            return Vec::new();
        }
        self.config
            .set_for_profile(self.session_profile.as_deref(), |profile| {
                profile.subagent_model = spelling.clone();
            });
        if !self.save_config() {
            return Vec::new();
        }
        let stored = self.effective();
        if let Screen::Settings(settings) = &mut self.screen {
            settings.stored = stored;
            settings.subagent_model_picking = false;
            settings.model_picker.none_label = None;
            settings.model_picker.filter.clear();
            settings.row = 1;
        }
        if let Err(err) = self.rebuild_live_agent(false) {
            self.error = Some(err);
            return Vec::new();
        }
        let note = match spelling {
            Some(spelling) => format!("subagent default model set to {spelling}, saved"),
            None => "subagents use the session model".to_owned(),
        };
        self.transcript.push_notice(&note);
        Vec::new()
    }

    /// Flips the appearance and persists the choice: the swap is live
    /// (the tokens change this frame), and the config records it for the
    /// next startup. The open settings page follows, so it keeps telling
    /// the truth.
    pub(crate) fn toggle_theme(&mut self) {
        let dark = self.options.theme == crate::palette::ThemeKind::Dark;
        let kind = if dark {
            crate::palette::ThemeKind::Light
        } else {
            crate::palette::ThemeKind::Dark
        };
        self.options.theme = kind;
        self.theme = self.options.resolved_theme();
        self.config.theme = Some(if dark { "light" } else { "dark" }.to_owned());
        if let Screen::Settings(settings) = &mut self.screen {
            settings.theme_dark = !dark;
        }
        self.save_config();
    }

    /// Flips the background source and persists the choice, live like
    /// the theme toggle: `native` hands the screen's background back to
    /// the terminal, `rhema` paints the palette's fills again. The open
    /// settings page follows.
    pub(crate) fn toggle_background(&mut self) {
        let native = self.options.background == crate::palette::Background::Native;
        let background = if native {
            crate::palette::Background::Rhema
        } else {
            crate::palette::Background::Native
        };
        self.options.background = background;
        self.theme = self.options.resolved_theme();
        self.config.background = Some(background.stored_name().to_owned());
        if let Screen::Settings(settings) = &mut self.screen {
            settings.background_native = background == crate::palette::Background::Native;
        }
        self.save_config();
    }

    /// Cycles to the next palette and persists the choice, live like the
    /// theme toggle. The open settings page follows.
    pub(crate) fn cycle_palette(&mut self) {
        let all = crate::palette::Palette::ALL;
        let current = all
            .iter()
            .position(|palette| *palette == self.options.colors)
            .unwrap_or(0);
        self.set_palette(all[(current + 1) % all.len()]);
    }

    /// Applies one palette live, the frame this call renders already
    /// wears it, and persists the choice. The wizard's Colors step and
    /// the settings' Appearance page both land here; the open screen
    /// follows, so the rows keep telling the truth.
    pub(crate) fn set_palette(&mut self, palette: crate::palette::Palette) {
        self.options.colors = palette;
        self.theme = self.options.resolved_theme();
        self.config.colors = Some(palette.stored_name().to_owned());
        if let Screen::Settings(settings) = &mut self.screen {
            settings.colors = palette;
        }
        self.save_config();
    }

    /// Flips the footer's icon flavor and persists the choice, live like
    /// the theme toggle.
    pub(crate) fn toggle_icons(&mut self) {
        let nerd = self.options.icons != crate::icons::Flavor::Nerd;
        self.set_icons(if nerd {
            crate::icons::Flavor::Nerd
        } else {
            crate::icons::Flavor::Unicode
        });
    }

    /// Applies the footer's icon flavor and persists the choice, live
    /// like the palette rows: the onboarding's Icons step lands here
    /// while its rows move, `/settings`' toggle flips through it.
    pub(crate) fn set_icons(&mut self, flavor: crate::icons::Flavor) {
        let nerd = flavor == crate::icons::Flavor::Nerd;
        self.options.icons = flavor;
        self.icons = flavor.set();
        self.config.icons = Some(if nerd { "nerd" } else { "unicode" }.to_owned());
        if let Screen::Settings(settings) = &mut self.screen {
            settings.icons_nerd = nerd;
        }
        self.save_config();
    }

    /// Cycles the input caret's shape and persists the choice, live
    /// like the theme toggle: the returned effect writes the new shape
    /// to the terminal this frame. The open settings page follows.
    pub(crate) fn cycle_cursor_style(&mut self) -> Effect {
        let style = self.options.cursor.next();
        self.options.cursor = style;
        self.config.cursor = Some(style.stored_name().to_owned());
        if let Screen::Settings(settings) = &mut self.screen {
            settings.cursor = style;
        }
        self.save_config();
        Effect::SetCursorStyle(style)
    }

    /// Puts every Appearance choice back to its startup default (the
    /// Rhema palette, dark tokens, the terminal's background, Nerd
    /// icons, the terminal's own caret, the scrollbar on) and persists
    /// them in one save. The screen repaints this frame and the open
    /// page's rows follow, like each toggle does on its own.
    pub(crate) fn reset_appearance(&mut self) -> Vec<Effect> {
        let colors = crate::palette::Palette::default();
        let background = crate::palette::Background::default();
        let icons = crate::icons::Flavor::default();
        let cursor = crate::cursor::CursorStyle::default();
        let scrollbar = true;
        self.options.colors = colors;
        self.options.theme = crate::palette::ThemeKind::Dark;
        self.options.background = background;
        self.options.icons = icons;
        self.options.cursor = cursor;
        self.options.scrollbar = scrollbar;
        self.theme = self.options.resolved_theme();
        self.icons = icons.set();
        self.config.colors = Some(colors.stored_name().to_owned());
        self.config.theme = Some("dark".to_owned());
        self.config.background = Some(background.stored_name().to_owned());
        let icons_name = if icons == crate::icons::Flavor::Nerd {
            "nerd"
        } else {
            "unicode"
        };
        self.config.icons = Some(icons_name.to_owned());
        self.config.cursor = Some(cursor.stored_name().to_owned());
        self.config.scrollbar = Some(scrollbar);
        self.config.title_mode = rhema_config::TitleMode::default();
        if let Screen::Settings(settings) = &mut self.screen {
            settings.colors = colors;
            settings.theme_dark = true;
            settings.background_native = background == crate::palette::Background::Native;
            settings.icons_nerd = icons == crate::icons::Flavor::Nerd;
            settings.cursor = cursor;
            settings.scrollbar = scrollbar;
            settings.title_mode = rhema_config::TitleMode::default();
        }
        self.save_config();
        vec![Effect::SetCursorStyle(cursor)]
    }

    /// Flips the transcript's scrollbar and persists the choice, live
    /// like the theme toggle: the rail stops drawing (or comes back)
    /// this frame, and the config records it for the next startup. The
    /// open settings page follows.
    pub(crate) fn toggle_scrollbar(&mut self) {
        let scrollbar = !self.options.scrollbar;
        self.options.scrollbar = scrollbar;
        self.config.scrollbar = Some(scrollbar);
        if let Screen::Settings(settings) = &mut self.screen {
            settings.scrollbar = scrollbar;
        }
        self.save_config();
    }

    /// Cycles the session title generation mode: none, local.
    /// Persists the choice; the open settings page follows.
    pub(crate) fn cycle_title_mode(&mut self) {
        use rhema_config::TitleMode;
        let next = match self.config.title_mode {
            TitleMode::None => TitleMode::Local,
            TitleMode::Local => TitleMode::None,
        };
        self.config.title_mode = next;
        if let Screen::Settings(settings) = &mut self.screen {
            settings.title_mode = next;
        }
        self.save_config();
        let label = match next {
            TitleMode::None => "off (first prompt as title)",
            TitleMode::Local => "local model",
        };
        self.transcript
            .push_notice(&format!("session titles: {label}"));
    }

    /// Flips a skill's on/off state: the disabled set in the config
    /// flips, a bundled skill being switched back on is re-seeded when
    /// its folder is gone, and the running agent rebuilds carrying the
    /// conversation over, the system prompt carries the skills list,
    /// so the very next turn sees the change. The open screen's row
    /// follows (settings page or wizard step); a running turn defers
    /// the rebuild to its end, the toggle itself lands immediately.
    pub(crate) fn toggle_skill(&mut self, name: &str) {
        let turning_on = self.config.skills_disabled.contains(name);
        if turning_on {
            self.config.skills_disabled.remove(name);
        } else {
            self.config.skills_disabled.insert(name.to_owned());
        }
        // A bundled skill switched back on must exist on disk again,
        // seeding skips disabled names, so its folder may be gone.
        if turning_on && let Some(root) = self.config_root.clone() {
            let _ = crate::bundled::seed_one(&root.join("skills"), name);
        }
        if !self.save_config() {
            return;
        }
        // The open screen's row follows: the settings page or the
        // wizard step, whichever is showing.
        match &mut self.screen {
            Screen::Settings(settings) => {
                for row in &mut settings.skills {
                    if row.name == name {
                        row.enabled = !row.enabled;
                    }
                }
            }
            Screen::Onboarding(wizard) => {
                for row in &mut wizard.skills {
                    if row.name == name {
                        row.enabled = !row.enabled;
                    }
                }
            }
            _ => {}
        }
        // The prompt change rides the next agent build; mid-turn the
        // rebuild would race the running one, so it waits.
        if !self.turn.running
            && let Err(err) = self.rebuild_live_agent(false)
        {
            self.error = Some(err);
        }
    }

    /// The Subagents page's cap as the page shows it: the configured
    /// value, or the framework's default when nothing set one.
    pub(crate) fn subagent_cap(&self) -> usize {
        self.config
            .subagent_jobs
            .unwrap_or(rhema_subagents::DEFAULT_MAX_RUNNING)
    }

    /// Lands the Subagents page's cap row: the settings value changes
    /// within [`rhema_subagents::MIN_JOBS`] and [`rhema_subagents::MAX_JOBS`],
    /// the change persists, and the live registry widens or narrows
    /// with it, no rebuild. A queued job starts on its next poll, and a
    /// narrowed window starts nothing new until the running jobs finish.
    /// A running turn is no obstacle: the wire's handle holds the
    /// registry, so the change lands while the agent is out.
    pub(crate) fn set_subagent_jobs(&mut self, next: usize) {
        let next = next.clamp(rhema_subagents::MIN_JOBS, rhema_subagents::MAX_JOBS);
        if self.config.subagent_jobs == Some(next) {
            return;
        }
        self.config.subagent_jobs = Some(next);
        // The row follows first: a failed save leaves the session on
        // the width it shows, not one the page would keep re-deriving.
        if let Screen::Settings(settings) = &mut self.screen {
            settings.subagent_jobs = Some(next);
        }
        if !self.save_config() {
            return;
        }
        if let Some(handle) = self.subagents.as_ref() {
            handle.set_max_running(next);
        }
    }

    /// Lands the open settings screen on the Models page, its picker
    /// seeded from the cached catalog: a login and an instance
    /// activation both end here, the pick persisting to the profile
    /// they just changed.
    pub(crate) fn focus_settings_models(&mut self) {
        let models = self.models.clone();
        let unavailable = self.catalog_unavailable.clone();
        let failed = self.catalog_failed.clone();
        let Screen::Settings(settings) = &mut self.screen else {
            return;
        };
        settings.model_picker.set_models(models);
        settings.model_picker.unavailable = unavailable;
        settings.model_picker.failed = failed;
        settings.model_picker.status = ModelPickerStatus::Ready;
        settings.mark_current_model();
        settings.focus_section(SettingsSection::Models);
    }

    /// `/model` and Ctrl-P: the Models page of the settings screen, its
    /// picker seeded from the cached catalog and refetched when the
    /// cache is empty or stale. One place picks a model, and the page
    /// under it is the one the pick writes to.
    pub(crate) fn open_model_settings(&mut self) -> Vec<Effect> {
        if self.turn.running {
            self.transcript
                .push_notice("a turn is running; the model pick waits for it to finish");
            return Vec::new();
        }
        // No candidate, no list: the page would open with nothing in it
        // and nothing saying why, and the run would drop the fetch.
        if Backend::candidates_from_profile_with_store(&self.effective(), self.secrets.as_ref())
            .is_empty()
        {
            self.transcript
                .push_notice("no provider on this profile; /login first");
            return Vec::new();
        }
        self.open_settings_at(SettingsSection::Models);
        self.models_page_opened()
    }

    /// The Models page lists the cached catalog and asks for a fresh one
    /// when the cache holds none: however the page is reached, a list
    /// with nothing in it never sits there saying nothing.
    pub(crate) fn models_page_opened(&mut self) -> Vec<Effect> {
        if !self.models.is_empty() && !self.catalog_stale {
            return Vec::new();
        }
        // A fetch already out answers for this page: asking again would
        // double the network round trip.
        if let Screen::Settings(settings) = &self.screen
            && settings.model_picker.status == ModelPickerStatus::Loading
        {
            return Vec::new();
        }
        self.ask_models_catalog()
    }

    /// Asks every provider the profile holds for its catalog, the picker
    /// spinning until the answers land. With no provider to ask, the
    /// page says so where the rows would be: the runner would drop the
    /// fetch and the picker would spin on nothing.
    pub(crate) fn ask_models_catalog(&mut self) -> Vec<Effect> {
        // A batch already out answers for this page: asking again would
        // only spend a second round trip on the same providers.
        if self.catalog_inflight {
            if let Screen::Settings(settings) = &mut self.screen
                && settings.picking_model()
                && settings.model_picker.status == ModelPickerStatus::Ready
            {
                settings.model_picker.start_loading();
            }
            return Vec::new();
        }
        let no_candidate =
            Backend::candidates_from_profile_with_store(&self.effective(), self.secrets.as_ref())
                .is_empty();
        if let Screen::Settings(settings) = &mut self.screen
            && settings.picking_model()
        {
            if no_candidate {
                settings.model_picker.status = ModelPickerStatus::Error(
                    "no provider on this profile · /login first".to_owned(),
                );
            } else {
                settings.model_picker.start_loading();
            }
        }
        if no_candidate {
            return Vec::new();
        }
        self.catalog_stale = false;
        vec![Effect::FetchModels(FetchWhy::Refresh)]
    }

    /// The Models page's Enter: the highlighted row becomes the
    /// profile's model.
    pub(crate) fn choose_picked_model(&mut self) -> Vec<Effect> {
        let picked = match &self.screen {
            Screen::Settings(settings) => settings.model_picker.selected_row().map(|row| {
                (
                    row.provider().to_owned(),
                    row.instance().map(str::to_owned),
                    row.id().to_owned(),
                )
            }),
            _ => None,
        };
        let Some((provider, instance, id)) = picked else {
            return Vec::new();
        };
        self.choose_settings_model(&provider, instance.as_deref(), &id)
    }

    /// A pick on the Models page: the choice persists as the profile's
    /// model, the agent rebuilds over the conversation, and the page
    /// stays open with its cursor on the new model.
    pub(crate) fn choose_settings_model(
        &mut self,
        provider: &str,
        instance: Option<&str>,
        id: &str,
    ) -> Vec<Effect> {
        if self.turn.running {
            self.transcript
                .push_notice("a turn is running; the model pick waits for it to finish");
            return Vec::new();
        }
        match self.apply_model_choice(provider, instance, id) {
            Ok(effects) => {
                // The page reads `stored`; the pick must land there or
                // the Model field would keep the model it replaced.
                let stored = self.effective();
                if let Screen::Settings(settings) = &mut self.screen {
                    settings.stored = stored;
                    // The search resets and the mark and cursor follow
                    // the model just picked.
                    settings.model_picker.filter.clear();
                    settings.sync_current_model();
                }
                let namespace = crate::screens::model_namespace(instance, provider);
                self.transcript
                    .push_notice(&format!("model switched to {namespace}/{id}"));
                effects
            }
            Err(err) => {
                self.error = Some(err);
                Vec::new()
            }
        }
    }

    /// Refreshes the per-instance rows when a turn ends on the page that
    /// displays them. Other screens keep their existing active-only fetch.
    pub(crate) fn refresh_visible_provider_usage(&self, effects: &mut Vec<Effect>) {
        if matches!(
            &self.screen,
            Screen::Settings(settings) if settings.section == SettingsSection::Providers
        ) {
            effects.push(Effect::FetchProviderUsage);
        }
    }

    /// The system prompt in the transcript, fenced so it reads verbatim.
    pub fn show_system_prompt(&mut self, prompt: &str) {
        self.transcript
            .push_markdown(format!("```markdown\n{prompt}```"));
    }
}

/// The first free instance name: `base`, then `base 2`, `base 3`.
/// Companion instances live in their own maps, so the provider login's
/// name is the first choice.
fn companion_name(base: &str, taken: &[String]) -> String {
    if !taken.iter().any(|name| name == base) {
        return base.to_owned();
    }
    let mut number = 2;
    loop {
        let candidate = format!("{base} {number}");
        if !taken.iter().any(|name| name == &candidate) {
            return candidate;
        }
        number += 1;
    }
}

/// The decision root for an OpenCode login: the turn base ends in
/// `/openai/v1`, and System One hangs off the root above it. Only a
/// Go route returns one; Console's default is the adapter's own.
fn opencode_decision_root(base_url: Option<&str>) -> Option<String> {
    let root = base_url?.trim_end_matches('/').strip_suffix("/openai/v1")?;
    root.contains("/inference/go").then(|| root.to_owned())
}

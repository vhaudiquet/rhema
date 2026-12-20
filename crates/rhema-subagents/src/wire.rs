//! The explicit wiring: frontends call [`wire`], the driver never
//! discovers subagents on its own.
//!
//! [`wire`] attaches a [`SubagentTools`] to a `HostAgentConfig`, the
//! shared shell, the extra resolver the driver merges through its
//! `Overlay`, and the steering: the tool's registry is the driver's
//! notification source, so a finished job is announced to the model by
//! the very instance that started it. The same call hands back a
//! [`SubagentHandle`], the registry-backed status subscription a
//! frontend's redraw tick renders one live line per job from.
//! [`extra_specs`] feeds the same tool spec to a prompt preview, so
//! what is previewed is what turns send.

use std::path::Path;
use std::sync::Arc;

use rhema_bash::ShellTools;
use rhema_core::ToolSpec;
use rhema_host_agent::HostAgentConfig;

use crate::registry::Registry;
use crate::tools::SubagentTools;

/// The registry-backed handle `wire` returns beside the config: the
/// UI's status subscription, the finish notice feed, the idle
/// notification take, and the driver's steering, all reading the one
/// registry the `subagent` tool starts jobs into. Cloneable; a clone
/// reads the same jobs.
#[derive(Clone)]
pub struct SubagentHandle {
    registry: Arc<Registry>,
    /// The tool that starts into the registry, held weakly like the
    /// jobs hold their registry: the handle survives the tool, and a
    /// restart past the drop is an empty answer, never a spawn into a
    /// gone agent. [`Self::from_registry`] builds the registry-only
    /// shape with no tool behind it.
    tools: std::sync::Weak<SubagentTools>,
}

impl SubagentHandle {
    /// The handle over `tools`: its registry, and the weak back-link a
    /// restart spawns through.
    pub(crate) fn from_tools(tools: &std::sync::Arc<SubagentTools>) -> Self {
        Self {
            registry: tools.registry(),
            tools: std::sync::Arc::downgrade(tools),
        }
    }

    /// Attaches the store a child session is saved under and the parent
    /// it belongs to: the frontend calls this once it knows which
    /// conversation it opened. Before it, a subagent runs in memory and
    /// leaves no child behind.
    pub fn attach_store(
        &self,
        store: Arc<dyn rhema_session_store::SessionStore>,
        parent: rhema_session_store::SessionId,
    ) {
        if let Some(tools) = self.tools.upgrade() {
            tools.attach_store(store, parent);
        }
    }

    /// Notes a finish the registry did not observe: a child that ended
    /// while the parent was down. It reaches the transcript notices and
    /// the notification feed, once each.
    pub fn note_finished(&self, finished: crate::registry::JobFinished) {
        self.registry.note_finished(finished);
    }

    /// The width in force: the cap a start reads now, which a narrowed
    /// window may sit below the jobs already running.
    pub fn max_running(&self) -> usize {
        self.registry.max_running()
    }

    /// How many jobs run at once, changed while the session runs: the
    /// settings row's live edit. Queued jobs start on their next poll,
    /// the ones already running finish first, and the width a rebuild
    /// starts from is the config's, so a stored value and this call
    /// agree after the next build.
    pub fn set_max_running(&self, max: usize) {
        self.registry.set_max_running(max);
    }

    /// The starts the parent's ledger has not recorded yet: the child
    /// session and the recipe a record needs. The frontend submits them
    /// into the session and saves once. Empty after a drain.
    pub fn take_starts(&self) -> Vec<crate::registry::Started> {
        self.registry.take_starts()
    }

    /// The jobs' screen-facing state: one entry per working job,
    /// queued or running, oldest first. A finished job left at once;
    /// its outcome arrived on [`Self::take_finished`]. Empty when the
    /// session wired no subagents.
    pub fn status(&self) -> Vec<crate::registry::JobStatus> {
        self.registry.status()
    }

    /// Takes the spend the frontend has not priced yet: per model id,
    /// the tokens the jobs' steps added since the previous take. The
    /// frontend prices each entry by that model's card and adds the
    /// result to the session's cost. Empty after a drain.
    pub fn take_spend(&self) -> Vec<(String, rhema_core::Usage)> {
        self.registry.take_spend()
    }

    /// Whether a finish card or model notification is still pending.
    pub fn has_undelivered(&self) -> bool {
        self.registry.has_undelivered()
    }

    /// Whether starts, settlements, or spend still need a parent save.
    pub fn has_bookkeeping(&self) -> bool {
        self.registry.has_bookkeeping()
    }

    /// The finish events, oldest first, one per job, exactly once per
    /// job. The transcript notice feed: a frontend pushes each event's
    /// `line` the moment the job ends, whatever turn is running.
    pub fn take_finished(&self) -> Vec<crate::registry::JobFinished> {
        self.registry.take_finished()
    }

    /// Takes the pending notification lines out, oldest first, marking
    /// them announced. The idle-session path: a frontend with no
    /// running turn runs the lines as the next turn's prompt, the
    /// regular-prompt delivery, and this take keeps the driver's
    /// turn-start drain from repeating what the prompt already said.
    /// While a turn runs, leave these for the driver's steering.
    pub fn take_notifications(&self) -> Vec<String> {
        self.registry.take_notifications()
    }

    /// Takes the children whose finishes the frontend delivered — a
    /// prompt line taken, a report fetched — with the outcome the
    /// ledger record settles to. Drained beside the session writes,
    /// so a finish the model answered never reads at a load as one
    /// the process died before it could announce. Empty after a drain.
    pub fn take_settled(&self) -> Vec<crate::registry::Settled> {
        self.registry.take_settled()
    }

    /// The registry as the driver's steering source: one notification
    /// line per finished-but-untaken job, per drain. Set this on
    /// `HostAgentConfig::steering`, it is already set by [`wire`];
    /// a frontend rebuilding configs by hand carries it over.
    pub fn steering(&self) -> Arc<dyn rhema_host_agent::Steering> {
        Arc::clone(&self.registry) as Arc<dyn rhema_host_agent::Steering>
    }

    /// Restarts every transient-failed job in place, the retry
    /// command's subagent half. A transient failure names the
    /// infrastructure (a dead link, a struggling server): the job
    /// carried everything it needs to run again, so it re-runs under
    /// its own id, from its start, with a fresh cancel flag. The
    /// restarts come back so a frontend can notice them; each re-run
    /// announces itself when it finishes, into the id the model
    /// already knows. Permanent failures, no report, a spent step
    /// budget, stay failed here; the model's own follow-up shape can
    /// still continue them with a new instruction.
    pub fn restart_failed_jobs(&self) -> Vec<crate::registry::Restarted> {
        match self.tools.upgrade() {
            Some(tools) => tools.restart_failed_jobs(),
            None => Vec::new(),
        }
    }
}

/// Wires the generic subagent into `config`. See [`wire_at`].
pub fn wire(mut config: HostAgentConfig) -> (HostAgentConfig, SubagentHandle) {
    let handle = wire_at(&mut config);
    (config, handle)
}

/// [`wire`] over a mutable config: attaches the tool, the steering, and
/// returns the status handle, all backed by the one registry. The tool
/// rides the config's own provider, one instance for the session and
/// its subagents, unless the configured default or a call's `model`
/// names another instance through the frontend's factory.
pub fn wire_at(config: &mut HostAgentConfig) -> SubagentHandle {
    wire_at_inner(config, None)
}

/// Rebuilds the subagent wiring over `previous`'s registry. Running and
/// queued jobs keep their state and their captured provider. New calls use
/// `config`'s provider, model, shell, and prompt. The registry's concurrency
/// cap moves to `config.subagent_jobs`.
///
/// Pass a fresh config rebuild, as the frontend does for a model or thinking
/// switch. Other extensions already on that config remain chained, as with
/// [`wire`].
pub fn rewire(
    mut config: HostAgentConfig,
    previous: &SubagentHandle,
) -> (HostAgentConfig, SubagentHandle) {
    let handle = wire_at_inner(&mut config, Some(previous));
    (config, handle)
}

fn wire_at_inner(
    config: &mut HostAgentConfig,
    previous: Option<&SubagentHandle>,
) -> SubagentHandle {
    // The concurrency cap the settings carry, the framework's own when
    // they carry none, so the status handle and the tool agree.
    let jobs = config
        .subagent_jobs
        .unwrap_or(crate::registry::DEFAULT_MAX_RUNNING);
    // The shared shell carries the config's env, the wiring's
    // provisioned BASH_ENV and socket ride it. Building `ShellTools::new`
    // here instead would strand the env in a config field nothing reads:
    // agent.rs's own `with_env` fallback never runs once `tools` is
    // `Some`, and every bash command would lose the functions the prompt
    // advertises. (Regression shape: the prompt listed the MCP servers
    // while `mcp` was `command not found` in the same session.)
    let shell = config.tools.clone().unwrap_or_else(|| {
        Arc::new(ShellTools::with_env(
            config.workspace.clone(),
            &config.shell_env,
        ))
    });
    let tools = SubagentTools::new(config.provider.clone(), shell.clone(), config.model.clone())
        // The parent's effort, already clamped onto the running
        // model's advertised levels: a child on that same model asks
        // for what it speaks. A child on another model has no card
        // here to clamp against, so it inherits the parent's level as
        // the best-known posture.
        .with_thinking(config.reasoned_thinking())
        .with_base_system(subagent_base_system(config, shell.workspace()))
        .with_subagent_model(config.subagent_model.clone())
        // The frontend's credential answers, when it carries any:
        // the `model` argument's and the configured default's
        // `<namespace>/<model>` spellings resolve through these, and
        // the spec's namespace list is their wire-time snapshot.
        .with_providers_if(config.subagent_providers.clone());
    let tools = match previous {
        Some(previous) => tools.with_shared_registry(Arc::clone(&previous.registry), jobs),
        None => tools.with_max_jobs(jobs),
    };
    let tools = Arc::new(tools);
    let handle = tools.handle();
    config.tools = Some(shell);
    // An extension already in either slot stays reachable: the
    // resolver chains through `Overlay` and the steering through
    // `SteeringChain`. Overwriting them used to silence whichever
    // frontend wired its extension first.
    let resolver: Arc<dyn rhema_core::ToolResolver> = tools;
    config.extra_resolver = Some(match config.extra_resolver.take() {
        Some(existing) => Arc::new(rhema_core::Overlay::new(existing, resolver)),
        None => resolver,
    });
    let steering = handle.steering();
    config.steering = Some(match config.steering.take() {
        Some(existing) => Arc::new(rhema_host_agent::SteeringChain::new(vec![
            existing, steering,
        ])),
        None => steering,
    });
    handle
}

/// The system prompt a subagent runs under: the parent's full stamp,
/// the base template rendered over `workspace`, its skills (the
/// disabled dropped), the environment facts, the user preferences,
/// with the tool list the subagent actually carries (the shell; a
/// nested `subagent` tool arrives only by depth and rides the
/// request's tools array). `config.system`, the total-replacement
/// escape hatch, replaces the stamp whole, exactly as it replaces the
/// parent's. A stamp that cannot render (a broken base template)
/// warns and leaves the bodies bare: the parent's own construction
/// fails on the same template, so the session is already leaving.
fn subagent_base_system(config: &HostAgentConfig, workspace: &Path) -> String {
    if let Some(system) = &config.system {
        return system.clone();
    }
    let mut skills = match &config.skills {
        Some(skills) => skills.clone(),
        None => {
            let home = config
                .home
                .clone()
                .or_else(|| rhema_config::Home::discover().ok());
            let agents = home.as_ref().map(|h| h.agents_skills());
            let global = home.as_ref().map(|h| h.skills());
            rhema_skills::discover(agents.as_deref(), global.as_deref(), workspace)
        }
    };
    skills.retain(|skill| !config.disabled_skills.contains(&skill.name));
    let specs = ShellTools::builtin_specs();
    // The subagent's own prompt carries no vision section: the function
    // rides its env either way, and the section documents the parent
    // shell's tool surface. Unlike vision, jobs does belong here: a
    // subagent's whole point is long shell work, and the parent wired
    // the function into the env this prompt's shell also runs with. No
    // MCP section either: a subagent inherits the functions, not the
    // disclosure.
    let sections = [
        ("environment", config.environment.as_deref()),
        ("user", config.user_preferences.as_deref()),
        ("jobs", config.jobs.as_deref()),
    ]
    .into_iter()
    .filter_map(|(name, text)| text.map(|text| (name, serde_json::json!(text))))
    .collect::<Vec<_>>();
    rhema_host_agent::stamped_system_with_sections(
        config.base_system.as_deref(),
        workspace,
        &specs,
        &skills,
        &sections,
    )
    .unwrap_or_else(|err| {
        eprintln!("· subagents: stamping the system prompt failed ({err}); the subagent runs bare");
        String::new()
    })
}

/// The subagent tool's spec for a prompt preview: one spec, exactly
/// what turns send. `provider_namespaces` is the list a `model`
/// argument can reach; a preview that touches no credentials passes an
/// empty slice and its spec names no providers.
pub fn extra_specs(provider_namespaces: &[String]) -> Vec<ToolSpec> {
    vec![SubagentTools::spec(provider_namespaces)]
}

#[cfg(test)]
mod tests {
    use super::*;

    use rhema_core::{
        EventSink, Message, ModelOutput, ModelProvider, ProviderError, Role, StopReason,
    };
    use rhema_host_agent::stamped_system;

    struct Never;

    #[async_trait::async_trait]
    impl ModelProvider for Never {
        async fn complete(
            &self,
            _req: rhema_core::ModelRequest,
            _sink: &mut dyn EventSink,
        ) -> Result<ModelOutput, ProviderError> {
            Ok(ModelOutput {
                message: Message::text(Role::Assistant, "never"),
                stop_reason: StopReason::EndTurn,
                usage: rhema_core::Usage::default(),
            })
        }
    }

    /// Holds every call until [`Self::open`] flips, then answers: what
    /// makes the first job sit on its slot while the second queues.
    #[derive(Default)]
    struct Held {
        open: std::sync::atomic::AtomicBool,
        ready: tokio::sync::Notify,
    }

    #[async_trait::async_trait]
    impl ModelProvider for Held {
        async fn complete(
            &self,
            _req: rhema_core::ModelRequest,
            _sink: &mut dyn EventSink,
        ) -> Result<ModelOutput, ProviderError> {
            use std::sync::atomic::Ordering;
            while !self.open.load(Ordering::SeqCst) {
                self.ready.notified().await;
            }
            Ok(ModelOutput {
                message: Message::text(Role::Assistant, "the report"),
                stop_reason: StopReason::EndTurn,
                usage: rhema_core::Usage::default(),
            })
        }
    }

    #[derive(Default)]
    struct Recording {
        requests: std::sync::Mutex<Vec<rhema_core::ModelRequest>>,
    }

    #[async_trait::async_trait]
    impl ModelProvider for Recording {
        async fn complete(
            &self,
            req: rhema_core::ModelRequest,
            _sink: &mut dyn EventSink,
        ) -> Result<ModelOutput, ProviderError> {
            self.requests
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(req);
            Ok(ModelOutput {
                message: Message::text(Role::Assistant, "the new report"),
                stop_reason: StopReason::EndTurn,
                usage: rhema_core::Usage::default(),
            })
        }
    }

    fn start_call(id: &'static str) -> rhema_core::ToolCall {
        rhema_core::ToolCall {
            id: id.into(),
            name: "subagent".into(),
            args: serde_json::json!({ "prompt": "go" }),
            provider_data: serde_json::Value::Null,
        }
    }

    #[tokio::test]
    async fn the_configs_job_cap_reaches_the_registry() {
        use rhema_core::ToolResolver;
        let workspace = tempfile::tempdir().unwrap();
        let held = Arc::new(Held::default());
        let mut config = HostAgentConfig::new(
            held.clone(),
            "m",
            workspace.path(),
            rhema_host_agent::AllowAll,
        );
        // The settings' cap, not the framework's default: one job runs
        // and the next start queues behind it.
        config.subagent_jobs = Some(1);
        let handle = wire_at(&mut config);
        let resolver = config.extra_resolver.as_ref().expect("the tool is wired");
        let ctx = rhema_core::ToolContext {
            cwd: workspace.path().to_path_buf(),
            run_id: "turn-1".into(),
            cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        let first = resolver.resolve(start_call("c1"), &ctx).await;
        let second = resolver.resolve(start_call("c2"), &ctx).await;
        assert!(!first.is_error, "{}", first.content);
        assert!(!second.is_error, "{}", second.content);

        // One slot, so exactly one line works and the other waits.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let phases: Vec<String> = handle.status().iter().map(|s| s.phase.clone()).collect();
            if phases == ["thinking", "queued"] {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the cap never showed: {phases:?}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        // Open the held provider and let both jobs finish.
        held.open.store(true, std::sync::atomic::Ordering::SeqCst);
        held.ready.notify_waiters();
        loop {
            if handle.status().is_empty() {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "a job never finished: {:?}",
                handle.status()
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn a_widened_cap_starts_the_job_that_was_queued() {
        use rhema_core::ToolResolver;
        let workspace = tempfile::tempdir().unwrap();
        let held = Arc::new(Held::default());
        let mut config = HostAgentConfig::new(
            held.clone(),
            "m",
            workspace.path(),
            rhema_host_agent::AllowAll,
        );
        config.subagent_jobs = Some(1);
        let handle = wire_at(&mut config);
        let resolver = config.extra_resolver.as_ref().expect("the tool is wired");
        let ctx = rhema_core::ToolContext {
            cwd: workspace.path().to_path_buf(),
            run_id: "turn-1".into(),
            cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        for id in ["c1", "c2"] {
            let result = resolver.resolve(start_call(id), &ctx).await;
            assert!(!result.is_error, "{}", result.content);
        }
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        let phases = |handle: &SubagentHandle| -> Vec<String> {
            handle.status().iter().map(|s| s.phase.clone()).collect()
        };
        loop {
            if phases(&handle) == ["thinking", "queued"] {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the cap never showed: {:?}",
                phases(&handle)
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        // The settings row's live edit, no rebuild: the second job
        // takes the freed width on its next poll.
        handle.set_max_running(2);
        assert_eq!(handle.max_running(), 2);
        loop {
            if phases(&handle) == ["thinking", "thinking"] {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the queued job never started: {:?}",
                phases(&handle)
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        held.open.store(true, std::sync::atomic::Ordering::SeqCst);
        held.ready.notify_waiters();
        loop {
            if handle.status().is_empty() {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "a job never finished: {:?}",
                handle.status()
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn rewire_preserves_running_work_and_moves_new_calls_to_the_new_config() {
        use rhema_core::ToolResolver;

        let workspace = tempfile::tempdir().unwrap();
        let held = Arc::new(Held::default());
        let mut old_config = HostAgentConfig::new(
            held.clone(),
            "old-model",
            workspace.path(),
            rhema_host_agent::AllowAll,
        );
        old_config.subagent_jobs = Some(1);
        old_config.system = Some("OLD-PROMPT".into());
        let (old_config, old_handle) = wire(old_config);
        let ctx = rhema_core::ToolContext {
            cwd: workspace.path().to_path_buf(),
            run_id: "turn-1".into(),
            cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        let result = old_config
            .extra_resolver
            .as_ref()
            .expect("the old tool is wired")
            .resolve(start_call("old-call"), &ctx)
            .await;
        assert!(!result.is_error, "{}", result.content);

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let status = old_handle.status();
            if status.len() == 1 && status[0].phase == "thinking" {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the old job never started: {status:?}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let old_id = old_handle.status()[0].id.clone();

        let recording = Arc::new(Recording::default());
        let mut new_config = HostAgentConfig::new(
            recording.clone(),
            "new-model",
            workspace.path(),
            rhema_host_agent::AllowAll,
        );
        new_config.subagent_jobs = Some(2);
        new_config.system = Some("NEW-PROMPT".into());
        let (new_config, new_handle) = rewire(new_config, &old_handle);
        assert_eq!(new_handle.max_running(), 2);
        assert_eq!(new_handle.status()[0].id, old_id);

        // The old resolver, steering, and handle all let go of their registry.
        // The running job must still finish through the replacement wiring.
        drop(old_config);
        drop(old_handle);
        assert_eq!(new_handle.status()[0].id, old_id);

        let result = new_config
            .extra_resolver
            .as_ref()
            .expect("the new tool is wired")
            .resolve(start_call("new-call"), &ctx)
            .await;
        assert!(!result.is_error, "{}", result.content);
        loop {
            if !recording
                .requests
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty()
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the new resolver did not use the new provider"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let requests = recording
            .requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert_eq!(requests[0].params.model, "new-model");
        let system = requests[0].system.as_deref().expect("the new prompt");
        assert!(system.contains("NEW-PROMPT"), "{system}");
        assert!(!system.contains("OLD-PROMPT"), "{system}");

        held.open.store(true, std::sync::atomic::Ordering::SeqCst);
        held.ready.notify_one();
        loop {
            if new_handle.status().is_empty() {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "a job never finished after rewire: {:?}",
                new_handle.status()
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let finished = new_handle.take_finished();
        assert!(finished.iter().any(|event| event.id == old_id));
        assert!(finished.iter().any(|event| event.id == "job-2"));
        let steering = new_config
            .steering
            .as_ref()
            .expect("the new steering is wired")
            .drain();
        assert!(steering.iter().any(|line| line.contains(&old_id)));
        assert!(steering.iter().any(|line| line.contains("job-2")));
    }

    #[tokio::test]
    async fn the_wire_carries_the_provider_namespaces_into_the_tool() {
        use rhema_core::ToolResolver;
        let workspace = tempfile::tempdir().unwrap();
        let mut config = HostAgentConfig::new(
            Arc::new(Never),
            "m",
            workspace.path(),
            rhema_host_agent::AllowAll,
        );
        let other = Arc::new(Never);
        config.subagent_providers = Some(rhema_host_agent::SubagentProviders::new(
            move |kind: &str| {
                (kind == "anthropic").then(|| other.clone() as Arc<dyn ModelProvider>)
            },
            vec!["anthropic".to_owned()],
        ));
        let _handle = wire_at(&mut config);
        let resolver = config.extra_resolver.as_ref().expect("the tool is wired");
        let spec = &ToolResolver::specs(resolver.as_ref())[0];
        // The spec's taught list is the factory's wire-time answers.
        assert!(
            spec.description.contains("available here: anthropic"),
            "{}",
            spec.description
        );
        // And a start whose namespace the factory cannot resolve fails
        // in-band naming it, never a silent ride on the session's
        // provider.
        let ctx = rhema_core::ToolContext {
            cwd: workspace.path().to_path_buf(),
            run_id: "turn-1".into(),
            cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        let call = rhema_core::ToolCall {
            id: "c1".into(),
            name: "subagent".into(),
            args: serde_json::json!({
                "prompt": "go",
                "model": "openrouter/no-such-login"
            }),
            provider_data: serde_json::Value::Null,
        };
        let result = resolver.resolve(call, &ctx).await;
        assert!(
            result.is_error,
            "an unresolvable namespace must fail the call"
        );
        assert!(result.content.contains("openrouter"), "{}", result.content);
    }

    #[tokio::test]
    async fn the_shared_shell_carries_the_config_env() {
        use rhema_core::{ToolCall, ToolResolver};
        // The regression shape: the config's shell_env (the MCP wiring's
        // provisioned BASH_ENV and socket among it) must reach the bash
        // tool's children. wire_at used to rebuild the shell without it,
        // and agent.rs's own with_env fallback never ran because tools
        // was already Some, the prompt advertised functions the shell
        // had never heard of.
        let workspace = tempfile::tempdir().unwrap();
        let mut config = HostAgentConfig::new(
            Arc::new(Never),
            "m",
            workspace.path(),
            rhema_host_agent::AllowAll,
        );
        config
            .shell_env
            .insert("RHEMA_WIRE_TEST".to_owned(), "seen".to_owned());
        let handle = wire_at(&mut config);
        let shell = config.tools.clone().expect("the shared shell");
        shell.install_approval(std::sync::Arc::new(rhema_bash::AllowAll));
        let result = ToolResolver::resolve(
            shell.as_ref(),
            ToolCall {
                id: "c1".into(),
                name: "bash".into(),
                args: serde_json::json!({ "command": "printf %s $RHEMA_WIRE_TEST" }),
                provider_data: serde_json::Value::Null,
            },
            &rhema_core::tool::ToolContext::default(),
        )
        .await;
        assert!(
            result.content.contains("seen"),
            "the env reached the child: {result:?}"
        );
        let _ = handle;
    }

    #[test]
    fn wiring_attaches_the_tool_and_reaches_the_prompt() {
        let workspace = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(workspace.path()).unwrap();
        let mut config = HostAgentConfig::new(
            Arc::new(Never),
            "parent-model",
            &root,
            rhema_host_agent::AllowAll,
        );
        let handle = wire_at(&mut config);

        let shell = config.tools.clone().expect("the shared shell");
        let extra = config.extra_resolver.clone().expect("the tool");
        let specs = extra.specs();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].name, "subagent");
        assert!(!specs[0].description.contains("available here:"));
        assert_eq!(shell.workspace(), root);
        // The steering is the registry's: the driver announces what the
        // tool starts, from the one instance.
        let steering = config.steering.clone().expect("the steering");
        assert!(steering.drain().is_empty(), "no jobs, no notifications");

        // The same spec feeds the prompt preview.
        let preview = extra_specs(&[]);
        assert_eq!(preview.len(), 1);
        let prompt = stamped_system(None, &root, &preview).unwrap();
        assert!(prompt.contains("subagent"), "{prompt}");
        assert!(prompt.contains("workspace tools"), "{prompt}");
        assert!(handle.status().is_empty());
        let _ = handle.steering().drain();
    }

    #[test]
    fn the_subagent_stamp_carries_the_parents_sections() {
        let workspace = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(workspace.path()).unwrap();
        let mut config =
            HostAgentConfig::new(Arc::new(Never), "m", &root, rhema_host_agent::AllowAll);
        config.environment = Some("ENVSAYSHI".into());
        config.user_preferences = Some("USERSAYSHI".into());
        config.skills = Some(vec![rhema_prompt::Skill {
            name: "skill".into(),
            description: "does a thing".into(),
            license: None,
            path: root.join("SKILL.md"),
            tier: rhema_prompt::SkillTier::Workspace,
            body: "the rules".into(),
        }]);

        let stamp = subagent_base_system(&config, &root);
        assert!(stamp.contains("ENVSAYSHI"), "{stamp}");
        assert!(stamp.contains("USERSAYSHI"), "{stamp}");
        assert!(stamp.contains("does a thing"), "{stamp}");
        assert!(stamp.contains(&root.display().to_string()), "{stamp}");
        assert!(stamp.contains("- bash |"), "{stamp}");
        assert!(!stamp.contains("- zoom |"), "{stamp}");
        assert!(!stamp.contains("- subagent |"), "{stamp}");
    }

    #[test]
    fn a_total_replacement_replaces_the_subagent_stamp_too() {
        let workspace = tempfile::tempdir().unwrap();
        let mut config = HostAgentConfig::new(
            Arc::new(Never),
            "m",
            workspace.path(),
            rhema_host_agent::AllowAll,
        );
        config.system = Some("the replacement".into());
        assert_eq!(
            subagent_base_system(&config, workspace.path()),
            "the replacement"
        );
    }
}

#[cfg(test)]
mod extension_chain_tests {
    use super::*;

    struct Never;

    #[async_trait::async_trait]
    impl rhema_core::ModelProvider for Never {
        async fn complete(
            &self,
            _req: rhema_core::ModelRequest,
            _sink: &mut dyn rhema_core::EventSink,
        ) -> Result<rhema_core::ModelOutput, rhema_core::ProviderError> {
            Ok(rhema_core::ModelOutput {
                message: rhema_core::Message::text(rhema_core::Role::Assistant, "never"),
                stop_reason: rhema_core::StopReason::EndTurn,
                usage: rhema_core::Usage::default(),
            })
        }
    }

    /// A resolver another extension already installed.
    struct Existing;

    #[async_trait::async_trait]
    impl rhema_core::ToolResolver for Existing {
        fn specs(&self) -> Vec<rhema_core::ToolSpec> {
            vec![rhema_core::ToolSpec::new(
                "search",
                "the other extension's tool",
                serde_json::json!({ "type": "object" }),
            )]
        }

        async fn resolve(
            &self,
            call: rhema_core::ToolCall,
            _ctx: &rhema_core::ToolContext,
        ) -> rhema_core::ToolResult {
            rhema_core::ToolResult::success(call.id, "from the other extension")
        }
    }

    /// The other extension's steering feed.
    struct ExistingSteering;

    impl rhema_host_agent::Steering for ExistingSteering {
        fn drain(&self) -> Vec<String> {
            vec!["the other extension finished".to_owned()]
        }
    }

    /// A config that already carries an extension must keep it: the
    /// subagent wire composes, it does not overwrite.
    #[test]
    fn wiring_the_subagent_keeps_an_earlier_extensions_resolver_and_steering() {
        let workspace = tempfile::tempdir().unwrap();
        let mut config = HostAgentConfig::new(
            Arc::new(Never),
            "m",
            workspace.path(),
            rhema_host_agent::AllowAll,
        );
        config.extra_resolver = Some(Arc::new(Existing));
        config.steering = Some(Arc::new(ExistingSteering));

        let handle = wire_at(&mut config);

        let after = config.extra_resolver.clone().expect("still installed");
        let names: Vec<String> = after.specs().into_iter().map(|spec| spec.name).collect();
        assert!(names.contains(&"search".to_owned()), "{names:?}");
        assert!(names.contains(&"subagent".to_owned()), "{names:?}");
        // Both steering feeds drain, the earlier one first.
        let drained = config.steering.as_ref().expect("chained").drain();
        assert_eq!(drained, vec!["the other extension finished".to_owned()]);
        let _ = handle;
    }
}

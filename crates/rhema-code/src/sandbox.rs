//! Where `bash` runs: the sandbox choice's resolution and the assembly
//! that turns a non-local choice into the agent's tool set.
//!
//! The choice is [`SandboxChoice`], stored
//! per profile and overridden by `RHEMA_SANDBOX`
//! (`specs/rhema-sandbox.md` §5). `local` is the zero-flag fast path:
//! it constructs nothing here, and the agent builds
//! `ShellTools::new(workspace)` exactly as it always has. Every other
//! kind builds an `Arc<dyn Sandbox>`, seeds it once per workspace, and
//! hands the agent a [`ShellSandbox`] executor instead, the tool's
//! spec, caps, and error shaping are unchanged wherever commands run.
//! Everything else stays host-side: profiles, sessions, config reads,
//! the skills' discovery itself.
//!
//! A non-local choice is also a shared instance: the assembly runs
//! under the instance's cross-process lock ([`InstanceLock`]),
//! exclusive for the launch, the devices, the provision, and the seed,
//! shared for the session, and the last session out stops a
//! rhema-derived instance, never one a stored target named.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use rhema_bash::ShellTools;
use rhema_bash::runtime::{Feature, KIT_VERSION, Kit, Needs, Shell};
use rhema_config::Profile;
use rhema_host_agent::HostAgentConfig;
use rhema_prompt::Skill;
use rhema_sandbox::kit::SharedRoot;
use rhema_sandbox::{FsRoot, InstanceLock, OutputOnly, Sandbox, ShellSandbox, seed_workspace};
use rhema_sandbox_bwrap::{BwrapSandbox, HostAccess as BwrapHost};
use rhema_sandbox_docker::DockerSandbox;
use rhema_sandbox_ecrou::{DEFAULT_IMAGE, EcrouSandbox};
use rhema_sandbox_lxd::LxdSandbox;
use rhema_sandbox_ssh::SshSandbox;

use crate::args::SandboxChoice;

mod machines;
mod provision;
mod seed;
#[cfg(test)]
mod tests;

pub use machines::{SandboxAvailability, SandboxMachines};
use provision::{ensure_container, ensure_lxd_instance, ensure_lxd_mount, workspace_owner};
use seed::{agents_skills_dir, discovered_skills, ensure_seeded, global_skills_dir};

/// The choice this profile runs `bash` under: `RHEMA_SANDBOX` first,
/// [`Profile::sandbox_kind`] already layers the env over the stored
/// kind, then the stored kind. Anything unset or unparseable reads as
/// [`SandboxChoice::Local`]: the zero-flag path must never break
/// because of a typo'd config.
pub fn resolve_choice(profile: &Profile) -> SandboxChoice {
    choice_from_kind(profile.sandbox_kind().as_deref())
}

/// The host-call route this assembly gives a session.
pub(crate) fn host_call_route(sandboxed: Option<&Sandboxed>) -> rhema_host_calls::Route {
    match sandboxed {
        None => rhema_host_calls::Route::Local,
        Some(sandboxed) => {
            if let Some(shared) = &sandboxed.shared {
                rhema_host_calls::Route::Shared(shared.clone())
            } else if let Some(sandbox) = &sandboxed.sandbox {
                rhema_host_calls::Route::Forward(sandbox.clone())
            } else {
                rhema_host_calls::Route::Unavailable
            }
        }
    }
}

/// [`resolve_choice`] over the already-env-layered kind, the testable
/// form. The env tier is injected the way `rhema-config`'s env-wins
/// tests inject it: as the value [`Profile::sandbox_kind`] would have
/// returned.
fn choice_from_kind(kind: Option<&str>) -> SandboxChoice {
    SandboxChoice::from_stored(kind).unwrap_or(SandboxChoice::Local)
}

/// What a non-local choice adds to the agent's config: the tool set,
/// the sandbox-side workspace path the prompt and the tools name, and
/// the skill list rendered into the prompt with paths inside that
/// workspace.
pub struct Sandboxed {
    /// The choice this assembly stands for: the session's active kind
    /// once the result lands on the app.
    pub choice: SandboxChoice,
    /// What the choice resolved to and bound to: the container, the LXD
    /// instance, the ssh host, the ecrou image, or the bwrap identity
    /// (the instance's name and posture). A profile switch compares
    /// this against its own resolution to keep a session that would
    /// land in the very same place from paying for a re-assembly.
    pub target: String,
    /// The footer's name for this assembly: the stored instance's name
    /// when one is selected, the kind's own label otherwise (the
    /// container name for a derived docker instance, `bubblewrap` for
    /// the built-in posture).
    pub label: String,
    /// The shell whose commands run in the sandbox; the subagents'
    /// inner shell inherits its executor.
    pub tools: Arc<ShellTools>,
    /// The workspace path as the sandbox side sees it: the workspace's
    /// own path for the mount and ssh postures.
    pub workspace: String,
    /// The discovered skills; every `Skill::path` resolves inside the
    /// sandbox's filesystem, [`Self::workspace`] itself for the seeded
    /// postures, the workspace plus the two read-only skills mounts
    /// (rhema's own and the cross-agent `.agents` tree) for the mounted
    /// ones, because the model reads the bodies through the sandbox's
    /// shell.
    pub skills: Vec<Skill>,
    /// The shared instance's lock, held shared for the session: the
    /// mounted choices (docker, lxd) only. Dropping it is the release.
    pub(crate) instance_lock: Option<InstanceLock>,
    /// The instance stop-on-exit may stop: a rhema-derived name only,
    /// a stored target names an instance the user owns, never stopped.
    pub(crate) managed: Option<ManagedInstance>,
    /// The runtime root the backend mounts at the same path, when it
    /// has one: the install and the session tree live under it, and
    /// the sandbox sees the host path itself.
    pub(crate) shared: Option<SharedRoot>,
    /// The sandbox-owned MCP config and its `mcp prompt` section.
    pub(crate) mcp: crate::mcp_config::McpStore,
    /// The shared session tree's guard, when this session placed kits.
    /// Dropping it removes the tree; the field keeps it alive as long
    /// as the frontend keeps this assembly.
    pub(crate) session: std::sync::Mutex<Option<rhema_sandbox::kit::SessionDir>>,
    /// The sandbox the shell executes in, kept for the remote vision
    /// pull and the remote session cleanup. `None` in tests and for
    /// assemblies whose tools are not used.
    pub(crate) sandbox: Option<Arc<dyn Sandbox>>,
    /// The kit placement for a backend with no shared root: the
    /// installed helper, the static init, and the state root.
    pub(crate) remote: Option<rhema_sandbox::kit::SandboxKit>,
    /// The remote session directory this assembly created, removed on
    /// drop when a runtime is still up to carry the command.
    pub(crate) remote_session: std::sync::Mutex<Option<String>>,
}

/// The two sandbox-side paths a jobs poller sources and reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct JobsFiles {
    /// The session init file, which defines `job` and puts `gob` on
    /// `PATH`.
    pub init: String,
    /// The tag file the shell reads after a frontend retag.
    pub session_file: String,
}

impl Drop for Sandboxed {
    fn drop(&mut self) {
        let Some(sandbox) = self.sandbox.clone() else {
            return;
        };
        let path = self
            .remote_session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(path) = path {
            spawn_remote_remove(sandbox, path);
        }
    }
}

/// Removes one remote session tree on the runtime that is still up.
/// A drop outside a runtime leaves it to the start sweep.
fn spawn_remote_remove(sandbox: Arc<dyn Sandbox>, path: String) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    handle.spawn(async move {
        let _ = rhema_sandbox::kit::remove_sandbox_dir(&*sandbox, &path).await;
    });
}

/// The remote vision pull: asks the sandbox for its staged files, reads
/// them through `read_file`, and removes them. The host never guesses a
/// host path for a sandbox path.
pub(crate) struct SandboxVisionPull {
    /// The sandbox the command ran in.
    pub sandbox: Arc<dyn Sandbox>,
    /// The workspace the command runs from, the one directory every
    /// backend mount exposes.
    pub workspace: String,
    /// The staging directory, sandbox path.
    pub staging: String,
}

#[async_trait::async_trait]
impl rhema_bash::vision::VisionPull for SandboxVisionPull {
    async fn take(&self) -> Vec<Vec<u8>> {
        let command = format!(
            "find {} -maxdepth 1 -type f -print 2>/dev/null || true",
            shell_quote(&self.staging)
        );
        let mut progress = OutputOnly(|_| {});
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let Ok(outcome) = self
            .sandbox
            .run(
                rhema_sandbox::RunRequest {
                    command,
                    cwd: PathBuf::from(&self.workspace),
                    timeout: Duration::from_secs(10),
                    env: std::collections::BTreeMap::new(),
                },
                &cancel,
                &mut progress,
            )
            .await
        else {
            return Vec::new();
        };
        let listing = String::from_utf8_lossy(&outcome.stdout);
        let paths: Vec<&str> = listing
            .lines()
            .map(str::trim)
            .filter(|line| line.starts_with('/'))
            .collect();
        if paths.is_empty() {
            return Vec::new();
        }
        let mut files = Vec::new();
        for path in &paths {
            if let Ok(bytes) = self.sandbox.read_file(path).await {
                files.push(bytes);
            }
        }
        // Consume unconditionally: a file the read failed on is not
        // left to fail the next result too.
        let rm = format!(
            "rm -f {}",
            paths
                .iter()
                .map(|path| shell_quote(path))
                .collect::<Vec<_>>()
                .join(" ")
        );
        let _ = self
            .sandbox
            .run(
                rhema_sandbox::RunRequest {
                    command: rm,
                    cwd: PathBuf::from(&self.workspace),
                    timeout: Duration::from_secs(10),
                    env: std::collections::BTreeMap::new(),
                },
                &cancel,
                &mut progress,
            )
            .await;
        files
    }
}

/// The backend of a managed instance, the stop argv's program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ManagedKind {
    Docker,
    Lxd,
}

/// A rhema-derived instance this process may stop on the way out.
#[derive(Debug)]
pub(crate) struct ManagedInstance {
    kind: ManagedKind,
    name: String,
}

/// The per-user runtime root a sharing backend mounts at the same
/// path: `RHEMA_RUNTIME_DIR`, then `$XDG_RUNTIME_DIR/rhema`, then
/// `$TMPDIR/rhema-<user>`, then `$HOME/.cache/rhema/runtime`. The
/// directory is created `0700` when missing.
fn runtime_root() -> std::io::Result<PathBuf> {
    let candidate = if let Some(dir) = std::env::var_os("RHEMA_RUNTIME_DIR") {
        PathBuf::from(dir)
    } else if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
        PathBuf::from(dir).join("rhema")
    } else if let Some(tmp) = std::env::var_os("TMPDIR")
        && !cfg!(target_os = "macos")
    {
        // Docker Desktop shares `$HOME`, not the per-user temp tree;
        // macOS falls through to the cache dir below.
        let user = std::env::var("USER").unwrap_or_else(|_| "user".to_owned());
        let user: String = user
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        PathBuf::from(tmp).join(format!("rhema-{user}"))
    } else if let Some(home) = std::env::var_os("HOME") {
        PathBuf::from(home).join(".cache/rhema/runtime")
    } else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no RHEMA_RUNTIME_DIR, XDG_RUNTIME_DIR, TMPDIR, or HOME",
        ));
    };
    ensure_private_dir(&candidate)?;
    Ok(candidate)
}

/// Creates `path` `0700`, the runtime tree's mode.
fn ensure_private_dir(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// The root, or a notice when the host offers none: the kits that need
/// it close instead of failing the session.
fn mounted_runtime() -> Option<PathBuf> {
    match runtime_root() {
        Ok(path) => Some(path),
        Err(err) => {
            crate::notices::warn(format!(
                "no shared runtime root, the sandbox kits stay off: {err}"
            ));
            None
        }
    }
}

/// Runs the sandbox's installer into the shared root, once per kit
/// version. The host fetches the published script and checks its
/// sidecar; the sandbox runs it, so the helper matches the sandbox's
/// OS and architecture. A helper that already answers this host's
/// kit version is left alone.
async fn install_helper(sandbox: &dyn Sandbox, shared: &SharedRoot) -> anyhow::Result<()> {
    if rhema_sandbox::kit::verify(sandbox, shared).await.is_ok() {
        return Ok(());
    }
    let url = format!("{}/code", crate::update::dist_base());
    let script = tokio::task::spawn_blocking(move || crate::update::fetch_verified_script(&url))
        .await
        .map_err(|err| anyhow::anyhow!("the installer fetch task failed: {err}"))?
        .map_err(|err| anyhow::anyhow!("the installer fetch failed: {err}"))?;
    let bin = shared.host.join("bin");
    std::fs::create_dir_all(&bin)?;
    let path = bin.join("install.sh");
    std::fs::write(&path, script)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))?;
    }
    let script_path = path.to_string_lossy().replace('\'', "'\\''");
    let base = std::env::var("RHEMA_DIST_BASE")
        .ok()
        .map(|base| format!("RHEMA_DIST_BASE='{}' ", base.replace('\'', "'\\''")))
        .unwrap_or_default();
    let installer = rhema_sandbox::kit::Installer::new(format!(
        "{base}RHEMA_INSTALL_DIR={{dir}} sh '{script_path}'"
    ));
    rhema_sandbox::kit::install(sandbox, shared, &installer)
        .await
        .map_err(|err| anyhow::anyhow!("{err}"))
}

/// Installs the `mcp` client into a sandbox-side cache on backends
/// with no shared root. The script is the same checksum-verified
/// release installer the mounted path runs; uploading it is the only
/// file the host sends.
async fn install_mcp_client(sandbox: &dyn Sandbox, workspace: &str) -> anyhow::Result<()> {
    let workspace = workspace.trim_end_matches('/');
    let probe = format!(
        "dir=\"$HOME/.cache/rhema/kit/{KIT_VERSION}\"; \
         test -x \"$dir/rhema\" && test -x \"$dir/mcp\" && \
         [ \"$(\"$dir/rhema\" __kit-version 2>/dev/null)\" = \"{KIT_VERSION}\" ]"
    );
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let mut progress = OutputOnly(|_| {});
    if let Ok(outcome) = sandbox
        .run(
            rhema_sandbox::RunRequest {
                command: probe,
                cwd: PathBuf::from(workspace),
                timeout: Duration::from_secs(10),
                env: std::collections::BTreeMap::new(),
            },
            &cancel,
            &mut progress,
        )
        .await
        && outcome.code == Some(0)
    {
        return Ok(());
    }
    let url = format!("{}/code", crate::update::dist_base());
    let script = tokio::task::spawn_blocking(move || crate::update::fetch_verified_script(&url))
        .await
        .map_err(|err| anyhow::anyhow!("the installer fetch task failed: {err}"))?
        .map_err(|err| anyhow::anyhow!("the installer fetch failed: {err}"))?;
    let script_path = format!("{workspace}/.rhema-mcp-install.sh");
    sandbox
        .write_file(&script_path, script.as_bytes())
        .await
        .map_err(|err| anyhow::anyhow!("uploading the installer failed: {err}"))?;
    let quoted = shell_quote(&script_path);
    let command = format!(
        "set -eu\n\
         script={quoted}\n\
         trap 'rm -f \"$script\"' EXIT\n\
         dir=\"$HOME/.cache/rhema/kit/{KIT_VERSION}\"\n\
         if [ -x \"$dir/rhema\" ] && [ -x \"$dir/mcp\" ] && \
            [ \"$(\"$dir/rhema\" __kit-version 2>/dev/null)\" = \"{KIT_VERSION}\" ]; then exit 0; fi\n\
         mkdir -p \"$dir\"\n\
         RHEMA_INSTALL_DIR=\"$dir\" sh \"$script\"\n\
         test -x \"$dir/rhema\" || {{ echo 'the installer did not place rhema' >&2; exit 1; }}\n\
         test -x \"$dir/mcp\" || {{ echo 'the installer did not place mcp' >&2; exit 1; }}"
    );
    let mut env = std::collections::BTreeMap::new();
    if let Ok(base) = std::env::var("RHEMA_DIST_BASE") {
        env.insert("RHEMA_DIST_BASE".to_owned(), base);
    }
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let mut progress = OutputOnly(|_| {});
    let outcome = sandbox
        .run(
            rhema_sandbox::RunRequest {
                command,
                cwd: PathBuf::from(workspace),
                timeout: Duration::from_secs(300),
                env,
            },
            &cancel,
            &mut progress,
        )
        .await
        .map_err(|err| anyhow::anyhow!("the installer did not run: {err}"))?;
    if outcome.code == Some(0) {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&outcome.stderr);
    let detail = detail.trim();
    Err(anyhow::anyhow!(
        "the installer exited {:?}{}",
        outcome.code,
        if detail.is_empty() {
            String::new()
        } else {
            format!(": {detail}")
        }
    ))
}

/// The env for a sandbox with no shared root: the kits' vars, then the
/// installed helper as every stub's binary, then the static init and
/// the per-session state paths. The helper wins over a wiring's host
/// binary, the same order `place_shared` applies.
pub(crate) fn remote_kit_env(
    remote: &rhema_sandbox::kit::SandboxKit,
    key: &str,
    jobs: bool,
    vision: bool,
    kits: &[Kit],
) -> std::collections::BTreeMap<String, String> {
    let mut env = std::collections::BTreeMap::new();
    for kit in kits {
        env.extend(kit.vars.clone());
    }
    for kit in kits {
        for stub in &kit.stubs {
            env.insert(stub.bin_var.clone(), remote.helper.clone());
        }
    }
    env.insert(
        rhema_bash::init::VAR_BASH_ENV.to_owned(),
        remote.init.clone(),
    );
    if jobs {
        env.insert(
            rhema_bash::jobs::VAR_SESSION_FILE.to_owned(),
            remote.jobs_session(key),
        );
    }
    if vision {
        env.insert(
            rhema_bash::vision::VAR_STAGING.to_owned(),
            remote.vision_staging(key),
        );
    }
    env
}

/// The static kit set every sandbox init carries. The per-session env
/// decides which features are available; a kit with no env is absent,
/// not broken.
fn sandbox_stub_kits() -> Vec<Kit> {
    vec![
        Kit::new(Feature::Jobs, Vec::new(), Needs::MACRO).with_shell(rhema_bash::jobs::shell()),
        Kit::new(Feature::Vision, Vec::new(), Needs::SHELL_STATE).with_shell(
            Shell::new(rhema_bash::vision::NAME, rhema_bash::vision::SHELL_BODY)
                .expect("the built-in vision macro is valid shell"),
        ),
        Kit::new(Feature::Search, Vec::new(), Needs::HOST_CALL).with_shell(
            Shell::new(
                rhema_bash::websearch::NAME,
                rhema_bash::websearch::SHELL_BODY,
            )
            .expect("the built-in search macro is valid shell"),
        ),
        Kit::new(Feature::Decision, Vec::new(), Needs::HOST_CALL).with_shell(
            Shell::new(rhema_bash::decision::NAME, rhema_bash::decision::SHELL_BODY)
                .expect("the built-in decide macro is valid shell"),
        ),
    ]
}

/// Single-quotes one word for a sandbox shell.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Builds the tool set a non-local choice runs the agent on: the
/// sandbox the choice names, seeded with the same discovered skills the
/// local path renders (and the user's SYSTEM.md, when one exists), then
/// wrapped in the built-in `bash`'s executor seam.
///
/// Startup failures are loud and name their key: a missing ssh host is
/// a configuration error, not a silent fall-back to local, only an
/// unparseable *kind* falls back, at [`resolve_choice`].
pub async fn assemble(
    choice: SandboxChoice,
    profile: &Profile,
    workspace: &Path,
    base_system: Option<&str>,
) -> anyhow::Result<Sandboxed> {
    let host_workspace = workspace.to_string_lossy().into_owned();
    // The shared instance's coordination, `Some` for the mounted
    // choices: the lock is taken exclusive before any ensure, the
    // mutation window no two assemblies may share, and carried out on
    // `Sandboxed` for the session and the exit to use.
    let mut instance_lock = None;
    let mut managed = None;
    // The runtime root a sharing backend mounts at the same path;
    // `None` for the postures without a mount, whose kits fall back to
    // the sandbox's own tree.
    let mut shared = None;
    // Whether the skills ride the mounts; the seeded postures copy them
    // into the workspace instead.
    let mut mounted_skills = false;
    // What the choice resolved to, the same value `Sandboxed::target`
    // carries out, set by whichever arm runs.
    let target;
    let sandbox: Arc<dyn Sandbox> = match choice {
        // The caller skips this arm; the fast path constructs nothing.
        SandboxChoice::Local => anyhow::bail!("the local sandbox needs no assembly"),
        SandboxChoice::Bwrap => {
            // The fs-sharing member with namespaces: the workspace is
            // the host directory itself, so the file routes stay plain
            // fs and only exec crosses the boundary.
            target = bwrap_identity(profile);
            let posture = bwrap_posture(profile)?;
            let root = FsRoot::new(workspace.to_path_buf())
                .map_err(|err| anyhow::anyhow!("bwrap sandbox root: {err}"))?;
            let runtime = mounted_runtime();
            let mut sandbox = BwrapSandbox::new(root, posture);
            if let Some(runtime) = &runtime {
                sandbox = sandbox.with_runtime(runtime.clone());
            }
            // The user's service bus goes in every posture; a posture
            // that maps the host also hides the credential directories
            // and the session store behind its root.
            let uid = workspace_owner(workspace)?.0;
            let masks = if posture.host == BwrapHost::None {
                bwrap_service_masks(uid)
            } else {
                match rhema_config::Home::discover() {
                    Ok(home) => bwrap_masks(&home, uid),
                    Err(err) => {
                        crate::notices::warn(format!("bwrap has no home to mask: {err}"));
                        bwrap_service_masks(uid)
                    }
                }
            };
            sandbox = sandbox.with_masks(masks);
            // The `none` posture maps no host home, so bind the two
            // skill trees the prompt names at their host paths. The
            // host-mapping postures already carry them through the
            // root bind.
            let skill_mounts = if posture.host == BwrapHost::None {
                match rhema_config::Home::discover() {
                    Ok(home) => [home.skills(), home.agents_skills()]
                        .into_iter()
                        .filter(|path| path.is_dir())
                        .collect(),
                    Err(_) => Vec::new(),
                }
            } else {
                Vec::new()
            };
            sandbox = sandbox.with_skill_mounts(skill_mounts);
            // Every bwrap posture now exposes the skill trees: the
            // host-mapping postures through the root bind, `none`
            // through the read-only mounts above.
            mounted_skills = true;
            shared = runtime.map(SharedRoot::new);
            Arc::new(sandbox)
        }
        SandboxChoice::Docker => {
            let stored = sandbox_target(profile, "docker");
            let container = stored
                .clone()
                .unwrap_or_else(|| derived_container_name(workspace));
            target = container.clone();
            let (uid, gid) = workspace_owner(workspace)?;
            let skills = global_skills_dir();
            let agents = agents_skills_dir();
            let lock = InstanceLock::acquire("docker", &container)
                .map_err(|err| anyhow::anyhow!("the docker sandbox lock: {err}"))?;
            let runtime = mounted_runtime();
            ensure_container(
                &container,
                &host_workspace,
                runtime.as_deref(),
                skills.as_deref(),
                agents.as_deref(),
            )
            .await?;
            shared = runtime.map(SharedRoot::new);
            instance_lock = Some(lock);
            managed = stored.is_none().then(|| ManagedInstance {
                kind: ManagedKind::Docker,
                name: container.clone(),
            });
            mounted_skills = true;
            // The workspace IS the bind mount: the sandbox-side path is
            // the host path itself, and FsRoot's file routes are plain
            // fs on the host side of the mount.
            let root = FsRoot::new(workspace.to_path_buf())
                .map_err(|err| anyhow::anyhow!("docker sandbox root: {err}"))?;
            Arc::new(
                DockerSandbox::new(container, root, host_workspace.clone()).with_user(uid, gid),
            )
        }
        SandboxChoice::Lxd => {
            let stored = sandbox_target(profile, "lxd");
            let instance = stored
                .clone()
                .unwrap_or_else(|| derived_lxd_name(workspace));
            target = instance.clone();
            let vm = profile
                .sandbox_instance_for("lxd")
                .map(|(_, stored)| stored.vm.unwrap_or(false))
                .unwrap_or_else(|| profile.sandbox_vm());
            let (uid, gid) = workspace_owner(workspace)?;
            let skills = global_skills_dir();
            let agents = agents_skills_dir();
            let lock = InstanceLock::acquire("lxd", &instance)
                .map_err(|err| anyhow::anyhow!("the lxd sandbox lock: {err}"))?;
            instance_lock = Some(lock);
            managed = stored.is_none().then(|| ManagedInstance {
                kind: ManagedKind::Lxd,
                name: instance.clone(),
            });
            mounted_skills = !vm;
            if vm {
                // A virtual machine takes no disk-device mount of a
                // host path: the attached posture, the workspace
                // carried in by the seed like ssh, exec through the
                // same lxc argv.
                ensure_lxd_instance(&instance, true, uid, gid).await?;
                Arc::new(
                    LxdSandbox::attached(&instance)
                        .with_workspace(&host_workspace)
                        .with_user(uid, gid),
                )
            } else {
                // The bind-mount posture: a disk device mirrors the
                // host workspace at its own path, so the sandbox-side
                // path is the host path itself and FsRoot's file
                // routes are plain fs on the host side.
                ensure_lxd_instance(&instance, false, uid, gid).await?;
                let runtime = mounted_runtime();
                ensure_lxd_mount(
                    &instance,
                    &host_workspace,
                    runtime.as_deref(),
                    skills.as_deref(),
                    agents.as_deref(),
                )
                .await?;
                shared = runtime.map(SharedRoot::new);
                let root = FsRoot::new(workspace.to_path_buf())
                    .map_err(|err| anyhow::anyhow!("lxd sandbox root: {err}"))?;
                Arc::new(
                    LxdSandbox::mounted(&instance, root, host_workspace.clone())
                        .with_user(uid, gid),
                )
            }
        }
        SandboxChoice::Ecrou => {
            // One-shot machines: nothing to stand up, provision, or
            // stop, every exec boots. The lock serializes the seed
            // the way it serializes every other assembly's mutation
            // window; the name is the workspace's derivation, stable
            // across sessions, never a stoppable instance.
            let image =
                sandbox_target(profile, "ecrou").unwrap_or_else(|| DEFAULT_IMAGE.to_owned());
            target = image.clone();
            let name = derived_ecrou_name(workspace);
            let lock = InstanceLock::acquire("ecrou", &name)
                .map_err(|err| anyhow::anyhow!("the ecrou sandbox lock: {err}"))?;
            instance_lock = Some(lock);
            // The skills ride the seed, not a read-only mount: the
            // strict snap ecrou ships in cannot see the config
            // directory a skills mount would name.
            let root = FsRoot::new(workspace.to_path_buf())
                .map_err(|err| anyhow::anyhow!("ecrou sandbox root: {err}"))?;
            // ecrou 0.3 boots one machine per command: the rootfs is
            // thrown away with it, and only the shares persist. A
            // `sandbox.persist` profile stays parsed and unsupported
            // until the backend grows a control-mode keeper.
            // The runtime root rides an extra share on every boot. The
            // snap's private `/tmp` cannot see the host's root, so a
            // snap install keeps it under the snap's durable area.
            let runtime = mounted_runtime()
                .map(|root| rhema_sandbox_ecrou::shared_root(&root))
                .and_then(|root| match ensure_private_dir(&root) {
                    Ok(()) => Some(root),
                    Err(err) => {
                        crate::notices::warn(format!(
                            "no ecrou runtime share, the sandbox kits stay off: {err}"
                        ));
                        None
                    }
                });
            // The virtiofs share carries the helper install and the
            // session state the kit macros need. A failed private
            // directory leaves the kits, MCP included, on the
            // sandbox-side fallback.
            shared = runtime.as_ref().map(SharedRoot::new);
            let sandbox = EcrouSandbox::new(image, root, host_workspace.clone());
            let sandbox = match &runtime {
                Some(root) => sandbox.with_shared_root(root.to_string_lossy()),
                None => sandbox,
            };
            Arc::new(sandbox)
        }
        SandboxChoice::Ssh => {
            // Stored only, no env tier: a stray variable must not
            // silently move where commands run (rhema-config's stance).
            let host = sandbox_target(profile, "ssh").ok_or_else(|| {
                anyhow::anyhow!(
                    "the ssh sandbox needs a host: name an ssh instance or set \
                     `sandbox.host` in the profile"
                )
            })?;
            // The remote workspace root is the workspace path itself, so
            // the seeded skills land where the prompt's list points.
            target = host.clone();
            let sandbox = SshSandbox::new(host).with_workspace(host_workspace.clone());
            Arc::new(sandbox)
        }
    };
    // The footer's label: the stored instance's name when one is
    // selected. bwrap's kind-only default must not pick up the first
    // stored instance the generic fallback would find, so it reads its
    // active pointer directly.
    let label = match choice {
        SandboxChoice::Bwrap => bwrap_active_instance(profile)
            .map(|(name, _)| name.to_owned())
            .unwrap_or_else(|| "bubblewrap".to_owned()),
        _ => profile
            .sandbox_instance_for(choice.stored_name())
            .map(|(name, _)| name.to_owned())
            .unwrap_or_else(|| target.clone()),
    };
    // The mount and ssh postures see the workspace at its own path.
    let workspace_string = host_workspace;
    let home = rhema_config::Home::discover().ok();
    let agents = home.as_ref().map(|home| home.agents_skills());
    let global = home.as_ref().map(|home| home.skills());
    let (skills, owned_bodies) = discovered_skills(
        agents.as_deref(),
        global.as_deref(),
        workspace,
        mounted_skills,
        &workspace_string,
    );
    let bodies: Vec<(&str, &str)> = owned_bodies
        .iter()
        .map(|(name, body)| (name.as_str(), body.as_str()))
        .collect();
    // The mounted postures carry the skills themselves. Seeding them
    // would only write the marker, and a SYSTEM.md copy, into a
    // workspace that already sees them.
    if !mounted_skills
        && let Err(err) = ensure_seeded(&*sandbox, &workspace_string, &bodies, base_system).await
    {
        // The instance this assembly derived is already up, and no
        // `Sandboxed` exists to stop it on the way out.
        abandon_instance(managed.as_ref(), instance_lock.as_ref());
        return Err(err);
    }
    // A mounted backend now has its helper: the sandbox's own
    // installer fetches the release for the sandbox's target, and the
    // shared root carries it. An install that fails closes the kits
    // instead of failing the session; the notice names why.
    if let Some(root) = shared.clone()
        && let Err(err) = install_helper(&*sandbox, &root).await
    {
        crate::notices::warn(format!(
            "the sandbox kit helper did not install, the shell kits stay off: {err}"
        ));
        shared = None;
    }
    // No shared root, by posture or by a failed helper install: run
    // the same installer into a sandbox-side cache. The MCP store puts
    // that cache on PATH and reads the config through the shell.
    let remote = if shared.is_none() {
        if choice == SandboxChoice::Ecrou {
            // A one-command rootfs loses the install before the next
            // probe can see it. Say so instead of paying for it.
            crate::notices::warn(
                "MCP stays off on a one-command ecrou sandbox: the install would not survive the boot",
            );
            None
        } else {
            match install_mcp_client(&*sandbox, &workspace_string).await {
                Ok(()) => match rhema_sandbox::kit::place_sandbox(
                    &*sandbox,
                    &workspace_string,
                    &sandbox_stub_kits(),
                )
                .await
                {
                    Ok(kit) => Some(kit),
                    Err(err) => {
                        crate::notices::warn(format!(
                            "the sandbox kits did not place, their prompt sections stay off: {err}"
                        ));
                        None
                    }
                },
                Err(err) => {
                    crate::notices::warn(format!(
                        "the sandbox helper did not install, the MCP client and kits stay off: {err}"
                    ));
                    None
                }
            }
        }
    } else {
        None
    };
    // The assembly is done, devices, provision, and seed all landed
    // under the exclusive hold. Downgrade to the session's shared
    // posture; the lock rides `Sandboxed` out to the exit path.
    if let Some(lock) = instance_lock.as_ref() {
        lock.share().map_err(|err| {
            abandon_instance(managed.as_ref(), instance_lock.as_ref());
            anyhow::anyhow!("the sandbox lock: {err}")
        })?;
    }
    let mcp = crate::mcp_config::McpStore::for_sandbox(
        Arc::clone(&sandbox),
        shared.as_ref(),
        &target,
        &workspace_string,
        &std::collections::BTreeSet::new(),
    )
    .await;
    let tools = Arc::new(ShellTools::with_executor(
        workspace_string.clone(),
        Arc::new(ShellSandbox::new(Arc::clone(&sandbox))),
    ));
    Ok(Sandboxed {
        choice,
        target,
        label,
        tools,
        workspace: workspace_string,
        skills,
        instance_lock,
        managed,
        shared,
        mcp,
        session: std::sync::Mutex::new(None),
        sandbox: Some(sandbox),
        remote,
        remote_session: std::sync::Mutex::new(None),
    })
}

impl Sandboxed {
    /// The sandbox-owned MCP state.
    pub(crate) fn mcp(&self) -> &crate::mcp_config::McpStore {
        &self.mcp
    }

    /// The runtime root the sandbox shares with this host, when the
    /// backend mounts one.
    pub(crate) fn shared(&self) -> Option<&SharedRoot> {
        self.shared.as_ref()
    }

    /// The kit placement for a sandbox with no shared root.
    pub(crate) fn remote(&self) -> Option<&rhema_sandbox::kit::SandboxKit> {
        self.remote.as_ref()
    }

    /// Starts the jobs poller for `tag`. SSH polls the daemon its host
    /// keeps. Bubblewrap starts a keeper first, because its per-command
    /// PID namespace would otherwise take the daemon down with the
    /// command. Ecrou has no process space between boots and no jobs.
    pub(crate) fn spawn_jobs_handle(
        &self,
        tag: &str,
        session_key: &str,
    ) -> Option<crate::jobs::JobsHandle> {
        match self.choice {
            crate::args::SandboxChoice::Ssh => self.spawn_ssh_jobs(tag),
            crate::args::SandboxChoice::Bwrap => self.spawn_bwrap_jobs(tag, session_key),
            _ => None,
        }
    }

    /// The init and tag files `place_shared` writes for `session_key`.
    /// The paths are deterministic, so a keeper can start before the
    /// files land; the poller's first failed listing is skipped.
    fn jobs_files(&self, session_key: &str) -> Option<JobsFiles> {
        let shared = self.shared.as_ref()?;
        let key = crate::shared_kit::runtime_session_key(session_key);
        let session = shared.session_dir(&key);
        Some(JobsFiles {
            init: session.join("init.sh").to_string_lossy().into_owned(),
            session_file: session.join("jobs/session").to_string_lossy().into_owned(),
        })
    }

    fn spawn_ssh_jobs(&self, tag: &str) -> Option<crate::jobs::JobsHandle> {
        let remote = self.remote.as_ref()?;
        if !remote.gob {
            return None;
        }
        let sandbox = self.sandbox.clone()?;
        crate::jobs::JobsHandle::spawn_remote(
            sandbox,
            self.workspace.clone(),
            tag.to_owned(),
            remote.init.clone(),
            remote.jobs_session(tag),
            std::collections::BTreeMap::new(),
        )
    }

    fn spawn_bwrap_jobs(&self, tag: &str, session_key: &str) -> Option<crate::jobs::JobsHandle> {
        let shared = self.shared.as_ref()?;
        let sandbox = self.sandbox.clone()?;
        let files = self.jobs_files(session_key)?;
        if jobs_env(shared, tag, &self.target).is_empty() {
            return None;
        }
        let keeper = keeper_env(shared, tag, &self.target);
        if keeper.is_empty() {
            crate::notices::warn("the bwrap jobs state dir did not open; jobs stay off");
            return None;
        }
        let run = jobs_runtime(shared, tag, &self.target);
        let socket = job_socket(&run);
        if !socket_alive(&socket) {
            let _ = std::fs::remove_dir_all(run.join("gob"));
            let gob = jobs_gob(shared);
            let request = rhema_sandbox::RunRequest {
                command: format!(
                    "exec {} events --all >/dev/null 2>&1",
                    rhema_sandbox::exec_util::shquote(&gob.to_string_lossy())
                ),
                cwd: PathBuf::from(&self.workspace),
                timeout: Duration::ZERO,
                env: keeper,
            };
            if let Err(err) = sandbox.spawn_daemon(&request) {
                crate::notices::warn(format!("the bwrap jobs keeper did not start: {err}"));
                return None;
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline && !socket_alive(&socket) {
                std::thread::sleep(Duration::from_millis(50));
            }
            if !socket_alive(&socket) {
                crate::notices::warn(format!(
                    "the bwrap jobs keeper did not answer on {}",
                    socket.display()
                ));
                return None;
            }
        }
        crate::jobs::JobsHandle::spawn_remote(
            sandbox,
            self.workspace.clone(),
            tag.to_owned(),
            files.init,
            files.session_file,
            jobs_env(shared, tag, &self.target),
        )
    }

    /// Stops the bwrap keeper for `tag` on an explicit sandbox switch.
    /// `gob shutdown` ends the keeper's event stream, the keeper's
    /// bwrap exits, and its PID namespace takes the daemon with it.
    pub(crate) fn stop_keeper(&self, tag: &str) {
        if self.choice != crate::args::SandboxChoice::Bwrap {
            return;
        }
        let Some(shared) = self.shared.as_ref() else {
            return;
        };
        let run = jobs_runtime(shared, tag, &self.target);
        let socket = job_socket(&run);
        if !socket_alive(&socket) {
            return;
        }
        let _ = std::process::Command::new(jobs_gob(shared))
            .arg("shutdown")
            .env("XDG_RUNTIME_DIR", &run)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    /// The env a bwrap shell needs to reach the keeper: the runtime
    /// dir `gob` uses and the socket the `job` macro checks before it
    /// lets `gob` autostart a throwaway daemon.
    pub(crate) fn jobs_env(&self, tag: &str) -> std::collections::BTreeMap<String, String> {
        match (self.shared.as_ref(), self.choice) {
            (Some(shared), crate::args::SandboxChoice::Bwrap) => {
                jobs_env(shared, tag, &self.target)
            }
            _ => std::collections::BTreeMap::new(),
        }
    }

    /// The kinds whose process space is not the backend's own.
    pub(crate) fn daemon_host(&self) -> rhema_sandbox::kit::DaemonHost {
        match self.choice {
            crate::args::SandboxChoice::Bwrap => rhema_sandbox::kit::DaemonHost::Spawn,
            crate::args::SandboxChoice::Local | crate::args::SandboxChoice::Ecrou => {
                rhema_sandbox::kit::DaemonHost::None
            }
            _ => rhema_sandbox::kit::DaemonHost::Backend,
        }
    }

    /// Records the remote session tree so dropping the assembly removes
    /// it. Replacing an old path sweeps the old one first.
    pub(crate) fn mark_remote_session(&self, path: String) {
        let mut slot = self
            .remote_session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.as_deref() == Some(path.as_str()) {
            return;
        }
        let old = slot.replace(path);
        drop(slot);
        if let Some(old) = old
            && let Some(sandbox) = self.sandbox.clone()
        {
            spawn_remote_remove(sandbox, old);
        }
    }

    /// Keeps the placed session tree alive until this assembly drops.
    pub(crate) fn keep_session(&self, session: rhema_sandbox::kit::SessionDir) {
        *self
            .session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(session);
    }

    /// Puts the assembled tool set and the seeded skill list on a
    /// host-agent config. Runs BEFORE the subagent wire: their inner
    /// shell inherits the executor installed here
    /// (`ShellTools::executor()`), while the skills discovery
    /// stays host-side.
    pub fn apply_tools(&self, config: &mut HostAgentConfig) {
        config.tools = Some(self.tools.clone());
        config.skills = Some(self.skills.clone());
    }

    /// Puts the sandbox-side workspace path on a host-agent config.
    /// Runs AFTER the subagent wire, so the path lands on the config
    /// the agent is finally built from.
    pub fn apply_workspace(&self, config: &mut HostAgentConfig) {
        config.workspace = PathBuf::from(&self.workspace);
    }

    /// Stop-on-exit: when the session ran on a rhema-derived instance
    /// and this process is its lock's sole holder, stop it, no peer
    /// session remains to lose the sandbox under. Everything else (a
    /// stored target the user owns, a peer still holding the session
    /// open, a choice with no instance) leaves the instance as it
    /// stands; the lock's release is the drop. Best-effort by design:
    /// a failed stop leaves the instance for the next assembly to find,
    /// which the safe direction, up, never killed under a peer.
    pub fn shutdown(&mut self) {
        // RHEMA_SANDBOX_TRACE=1 makes every no-stop decision say why on
        // stderr; the failures already speak for themselves.
        let trace = std::env::var_os("RHEMA_SANDBOX_TRACE")
            .is_some_and(|value| value == "1" || value == "true");
        let Some(managed) = self.managed.take() else {
            self.instance_lock = None;
            if trace {
                let why = match self.choice {
                    SandboxChoice::Docker | SandboxChoice::Lxd => {
                        "the profile names this instance; leaving it running"
                    }
                    // One-shot machines and transports without an
                    // instance: nothing persists past the session.
                    _ => "nothing persists to stop",
                };
                eprintln!("sandbox: {why}");
            }
            return;
        };
        let Some(lock) = self.instance_lock.take() else {
            return;
        };
        if !lock.is_sole() {
            // A peer holds the session open: the instance is its
            // problem now, and this process's hold releases on the drop.
            if trace {
                eprintln!(
                    "sandbox: a peer still holds {}; leaving it running",
                    managed.name
                );
            }
            return;
        }
        if trace {
            eprintln!("sandbox: stopping {}", managed.name);
        }
        let program = match managed.kind {
            ManagedKind::Docker => "docker",
            ManagedKind::Lxd => "lxc",
        };
        let mut argv = vec!["stop".to_owned()];
        if managed.kind == ManagedKind::Lxd {
            // The bound on the clean-shutdown wait; past it LXD stops
            // the instance the hard way, and this exit does not wait
            // past that either.
            argv.push("--timeout=30".to_owned());
        }
        argv.push(managed.name.clone());
        // Best effort, but not silent: a stop that could not run, the
        // client missing, the daemon gone, a refused command, names
        // itself, so "the instance is still up" has an author on the
        // terminal the TUI just restored. The safe direction is
        // unchanged: up, never killed under a peer.
        match stop_instance(program, &argv) {
            Ok(true) => {
                if trace {
                    eprintln!("sandbox: stopped {}", managed.name);
                }
            }
            Ok(false) => eprintln!(
                "warning: the {} instance stays up: `{program} {}` failed",
                managed.name,
                argv.join(" ")
            ),
            Err(err) => eprintln!("warning: the {} instance stays up: {err}", managed.name),
        }
    }
}

/// Stops an instance a failed assembly created, so a fall-back to the
/// host does not leave a container running with no owner. The lock is
/// still held exclusively here, so no peer can have attached; a
/// derived instance the user named themselves is never touched.
fn abandon_instance(managed: Option<&ManagedInstance>, lock: Option<&InstanceLock>) {
    let Some(managed) = managed else {
        return;
    };
    if lock.is_some_and(|lock| !lock.is_sole()) {
        return;
    }
    let program = match managed.kind {
        ManagedKind::Docker => "docker",
        ManagedKind::Lxd => "lxc",
    };
    let mut argv = vec!["stop".to_owned()];
    if managed.kind == ManagedKind::Lxd {
        argv.push("--timeout=30".to_owned());
    }
    argv.push(managed.name.clone());
    match stop_instance(program, &argv) {
        Ok(true) => eprintln!(
            "sandbox: stopped {} after the assembly failed",
            managed.name
        ),
        Ok(false) => eprintln!(
            "warning: the {} instance stays up: `{program} {}` failed",
            managed.name,
            argv.join(" ")
        ),
        Err(err) => eprintln!("warning: the {} instance stays up: {err}", managed.name),
    }
}

/// Runs one stop command, output discarded. The bool answers "the
/// command ran and succeeded"; `Err` is the command never starting.
fn stop_instance(program: &str, argv: &[String]) -> std::io::Result<bool> {
    std::process::Command::new(program)
        .args(argv)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
}

/// The `bwrap` instance the section's active pointer names, only when
/// it is a `bwrap` instance. The kind-only default must not fall back
/// to the first stored instance the generic lookup would pick: it runs
/// the built-in posture.
fn bwrap_active_instance(profile: &Profile) -> Option<(&str, &rhema_config::SandboxInstance)> {
    let active = profile.sandbox.as_ref()?.active.as_deref()?;
    let instance = profile.sandbox_instances.get(active)?;
    (instance.kind == "bwrap").then_some((active, instance))
}

/// The posture settings in force: the active instance's own block when
/// one is selected, else the section's, else none (the defaults).
fn bwrap_settings(profile: &Profile) -> Option<&rhema_config::BwrapSettings> {
    match bwrap_active_instance(profile) {
        Some((_, instance)) => instance.bwrap.as_ref(),
        None => profile.sandbox_bwrap(),
    }
}

/// The stable runtime dir a bwrap session's jobs daemon lives in. It
/// is keyed by the conversation tag and the bwrap identity, not by the
/// process id, so a new Rhema process can attach to the old keeper.
pub(crate) fn jobs_runtime(shared: &SharedRoot, tag: &str, target: &str) -> PathBuf {
    let clean = |value: &str| -> String {
        value
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .take(96)
            .collect()
    };
    shared
        .host
        .join("jobs")
        .join(format!("{}-{}", clean(tag), clean(target)))
        .join("run")
}

/// The socket `gob` creates under a runtime dir.
pub(crate) fn job_socket(run: &Path) -> PathBuf {
    run.join("gob/daemon.sock")
}

/// The keeper's environment: the runtime dir for the socket and a
/// state dir of its own, so its `gob` daemon never reads or writes the
/// host's job list. Jobs get the client's environment, not this one.
fn keeper_env(
    shared: &SharedRoot,
    tag: &str,
    target: &str,
) -> std::collections::BTreeMap<String, String> {
    let Ok(run) = ensure_private_jobs_dir(shared, tag, target) else {
        return std::collections::BTreeMap::new();
    };
    let state = run.join("state");
    if let Err(err) = std::fs::create_dir_all(&state) {
        crate::notices::warn(format!("the bwrap job state dir: {err}"));
        return std::collections::BTreeMap::new();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700));
    }
    std::collections::BTreeMap::from([
        (
            "XDG_RUNTIME_DIR".to_owned(),
            run.to_string_lossy().into_owned(),
        ),
        (
            "XDG_STATE_HOME".to_owned(),
            state.to_string_lossy().into_owned(),
        ),
    ])
}

/// The env that points a shell at a bwrap keeper.
fn jobs_env(
    shared: &SharedRoot,
    tag: &str,
    target: &str,
) -> std::collections::BTreeMap<String, String> {
    let Ok(run) = ensure_private_jobs_dir(shared, tag, target) else {
        return std::collections::BTreeMap::new();
    };
    std::collections::BTreeMap::from([
        (
            "XDG_RUNTIME_DIR".to_owned(),
            run.to_string_lossy().into_owned(),
        ),
        (
            "RHEMA_JOBS_SOCKET".to_owned(),
            job_socket(&run).to_string_lossy().into_owned(),
        ),
    ])
}

/// Creates the jobs tree with owner-only permissions, the socket's
/// parent included. A failure is the caller's no-jobs answer.
fn ensure_private_jobs_dir(
    shared: &SharedRoot,
    tag: &str,
    target: &str,
) -> std::io::Result<PathBuf> {
    let base = shared.host.join("jobs");
    let run = jobs_runtime(shared, tag, target);
    let session = run.parent().unwrap_or(&run);
    for dir in [&base, session, &run] {
        std::fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(run)
}

/// The installed `gob`, host-visible beside the helper.
fn jobs_gob(shared: &SharedRoot) -> PathBuf {
    shared.install_dir(&KIT_VERSION.to_string()).join("gob")
}

/// Whether a Unix socket has a listener. The check never starts a
/// daemon, so it is safe before the keeper exists.
fn socket_alive(path: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::net::UnixStream::connect(path).is_ok()
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

/// The parsed posture, with an unknown `host` spelling an error that
/// names the value: a config typo must not silently widen the sandbox.
fn bwrap_posture(profile: &Profile) -> anyhow::Result<rhema_sandbox_bwrap::Posture> {
    let settings = bwrap_settings(profile);
    rhema_sandbox_bwrap::Posture::from_parts(
        settings.and_then(|settings| settings.host.as_deref()),
        settings.and_then(|settings| settings.network),
    )
    .map_err(|err| anyhow::anyhow!("the bwrap sandbox posture: {err}"))
}

/// The identity a profile switch compares: the instance's name (when
/// one is selected) plus the stored posture. Two profiles naming the
/// same instance with different postures must re-assemble.
fn bwrap_identity(profile: &Profile) -> String {
    let settings = bwrap_settings(profile);
    let host = settings
        .and_then(|settings| settings.host.as_deref())
        .unwrap_or("ro");
    let network = settings
        .and_then(|settings| settings.network)
        .unwrap_or(true);
    match bwrap_active_instance(profile) {
        Some((name, _)) => format!("{name}:{host}:{network}"),
        None => format!("bwrap:{host}:{network}"),
    }
}

/// The host paths the host-mapping postures hide: the settings and secret
/// store, the session cache and state, and the well-known credential
/// directories. Paths that do not exist are skipped by the backend.
fn bwrap_masks(home: &rhema_config::Home, uid: u32) -> Vec<PathBuf> {
    let mut masks = vec![
        home.config_file(),
        home.secrets_file(),
        home.secrets_key(),
        home.cache.clone(),
        home.state.clone(),
    ];
    for relative in [
        ".ssh",
        ".gnupg",
        ".aws",
        ".azure",
        ".kube",
        ".docker",
        ".netrc",
        ".git-credentials",
        ".npmrc",
        ".pypirc",
        ".cargo/credentials.toml",
        ".password-store",
        ".local/share/keyrings",
        ".config/gh",
        ".config/gcloud",
        ".mozilla",
        ".config/google-chrome",
        ".config/chromium",
        ".config/BraveSoftware",
    ] {
        masks.push(home.home.join(relative));
    }
    masks.extend(bwrap_service_masks(uid));
    masks
}

/// The host services no command needs: the per-user runtime tree (the
/// session bus, pipewire, the user's systemd sockets) and the system
/// bus. The runtime root the backend shares is re-bound after the mask.
fn bwrap_service_masks(uid: u32) -> Vec<PathBuf> {
    vec![
        PathBuf::from(format!("/run/user/{uid}")),
        PathBuf::from("/run/dbus/system_bus_socket"),
    ]
}

/// The target a non-local `kind` execs in: the named instance's first
///, the active pointer or the first stored of the kind, then the
/// section's own single-instance fact, the shape the map grew out of.
/// `None` means neither place has one and the caller derives or
/// refuses.
pub(crate) fn sandbox_target(profile: &Profile, kind: &str) -> Option<String> {
    // bwrap's identity is its posture, not a host target: a stored
    // `target` on the instance is not the thing the session binds to.
    if kind == "bwrap" {
        return Some(bwrap_identity(profile));
    }
    profile
        .sandbox_instance_for(kind)
        .and_then(|(_, instance)| instance.target.clone())
        .map(|target| target.trim().to_owned())
        .filter(|target| !target.is_empty())
        .or_else(|| match kind {
            "docker" => profile.sandbox_container(),
            "lxd" => profile.sandbox_instance(),
            "ecrou" => profile.sandbox_image(),
            "ssh" => profile.sandbox_host(),
            _ => None,
        })
}

/// The tool set a sandbox instance is prepared with: what the bash
/// tool's sessions lean on, installed once per instance so a stock
/// image arrives ready. The fd binary installs as `fdfind` on the
/// debian family; the script links the name the rest of the world
/// uses.
pub(crate) const SANDBOX_TOOLS: &str = "git ripgrep fd-find jq sd curl python3 build-essential";

/// The container name a workspace derives when none is stored:
/// `rhema-sandbox-<basename>-<hash>`, recognizable in `docker ps`,
/// unique per workspace path, and valid whatever the directory is
/// called (docker names take a narrow charset; the basename is
/// filtered and capped).
fn derived_container_name(workspace: &Path) -> String {
    let raw = workspace
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "workspace".to_owned());
    let mut base: String = raw
        .chars()
        .take(32)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '-'
            }
        })
        .collect();
    if base.is_empty() || base.starts_with('.') || base.starts_with('-') {
        base.insert(0, 'w');
    }
    format!(
        "rhema-sandbox-{base}-{}",
        path_hash(&workspace.to_string_lossy())
    )
}

/// The instance name a workspace derives when none is stored: the
/// docker pattern, `rhema-sandbox-<basename>-<hash>`, recognizable
/// in `lxc list`, unique per workspace path, and valid whatever the
/// directory is called (LXD names take a narrow charset; the basename
/// is filtered and capped).
fn derived_lxd_name(workspace: &Path) -> String {
    derived_container_name(workspace)
}

/// The ecrou lock's name: the same derivation. There is no instance
/// to list, the name keys the assembly's cross-process lock only,
/// the seed's mutation window.
fn derived_ecrou_name(workspace: &Path) -> String {
    derived_container_name(workspace)
}

/// FNV-1a over the workspace path, hex, a hash pinned here so a
/// workspace's derived container name is stable across rhema builds
/// and Rust versions (std's `DefaultHasher` makes no such promise).
fn path_hash(path: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in path.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

//! The bubblewrap backend: the local process family, wrapped in mount,
//! pid, ipc, uts, and network namespaces.
//!
//! [`BwrapSandbox`] is the fs-sharing family's namespace member (spec
//! §4's "bwrap / nsjail" row). The workspace is the host directory the
//! [`FsRoot`] maps; the file routes give up its prefix before mapping,
//! and exec uses the host paths the namespace mounts at the same paths.
//! Exec is the same `timeout --kill-after=5 <secs>` prefix with one
//! extra program in front: `bwrap`, carrying the posture's
//! `--ro-bind`/`--bind`/`--tmpfs` tree, `--unshare-all`, and the
//! `--chdir` and `--setenv` the direct path gets from the child
//! process itself. The local crate owns the spawn, the pump, the caps,
//! and the exit classification; this crate owns the argv.
//!
//! Three host-access modes:
//!
//! - [`HostAccess::ReadOnly`] mounts the whole host read-only and masks
//!   the caller's secret paths (rhema's config and secret store, the
//!   well-known credential directories, the session cache). The
//!   workspace and the runtime root are the only writable trees.
//! - [`HostAccess::ReadWrite`] mounts the whole host read-write, with
//!   the same masks. The workspace, the runtime root, and the host
//!   tree are writable; the masked credential paths stay hidden.
//! - [`HostAccess::None`] mounts the system tree (`/usr`, `/etc`,
//!   `/lib*`, `/run`, and friends) read-only and gives the sandbox a
//!   private, empty home under `/tmp`. The two skill trees the prompt
//!   names ride a read-only bind at their host paths; no other host
//!   home is visible.
//!
//! `network: false` removes the shared network namespace, so the
//! command sees only a loopback interface. The sandbox is a process
//! and filesystem boundary, not a kernel boundary: the command runs as
//! the same uid and shares the kernel, so this is lighter than a VM and
//! stronger than the bare host.
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;

use rhema_sandbox::exec_util::{self, under_workspace};
use rhema_sandbox::fsroot::FsRoot;
use rhema_sandbox::{RunOutcome, RunRequest, Sandbox, SandboxError, ToolProgress, WorkspaceSeed};
use rhema_sandbox_local::{CommandSpec, CommandWrapper, LocalSandbox};

/// How long the availability probe waits for `bwrap` to set its
/// namespaces up: a healthy binary answers in milliseconds, a host
/// with unprivileged user namespaces disabled refuses at once, and a
/// wedged one must not hold the startup path.
pub const PROBE_BUDGET: Duration = Duration::from_secs(2);

/// How much of the host filesystem the sandbox maps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HostAccess {
    /// The system tree only (`/usr`, `/etc`, `/lib*`, `/run`, and
    /// friends), read-only, with a private home under `/tmp`. The two
    /// skill trees are bound read-only at their host paths; no host
    /// home is visible.
    None,
    /// The whole host, read-only, with the caller's masks applied.
    /// The workspace and the runtime root are the writable exceptions.
    #[default]
    ReadOnly,
    /// The whole host, read-write, with the caller's masks applied.
    /// The workspace, the runtime root, and the host tree are writable;
    /// the credential paths the caller masks stay hidden.
    ReadWrite,
}

impl HostAccess {
    /// The stored spelling: `none`, `ro`, or `rw`.
    pub fn stored_name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ReadOnly => "ro",
            Self::ReadWrite => "rw",
        }
    }

    /// The settings-page spelling: `none`, `read-only`, or `read-write`.
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ReadOnly => "read-only",
            Self::ReadWrite => "read-write",
        }
    }

    /// Parses the stored spelling. An unknown value is the caller's
    /// error to report, never a silent fallback to a wider posture.
    pub fn from_stored(value: Option<&str>) -> Result<Self, String> {
        match value.map(str::trim).filter(|value| !value.is_empty()) {
            None | Some("ro") => Ok(Self::ReadOnly),
            Some("none") => Ok(Self::None),
            Some("rw") => Ok(Self::ReadWrite),
            Some(other) => Err(format!(
                "unknown bwrap host access `{other}`; expected `none`, `ro`, or `rw`"
            )),
        }
    }
}

/// One instance's posture: how much of the host is mapped and whether
/// the host network is shared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Posture {
    /// How much of the host filesystem is mapped.
    pub host: HostAccess,
    /// Whether the host network is shared. `false` unshares it, leaving
    /// a loopback-only namespace.
    pub network: bool,
}

impl Default for Posture {
    fn default() -> Self {
        Self {
            host: HostAccess::ReadOnly,
            network: true,
        }
    }
}

impl Posture {
    /// Parses the stored spelling: `host` is `none`, `ro`, or `rw`, and
    /// `network` is the stored bool with `true` when unset.
    pub fn from_parts(host: Option<&str>, network: Option<bool>) -> Result<Self, String> {
        Ok(Self {
            host: HostAccess::from_stored(host)?,
            network: network.unwrap_or(true),
        })
    }

    /// A short human label for the settings page and diagnostics.
    pub fn describe(self) -> &'static str {
        match (self.host, self.network) {
            (HostAccess::None, true) => "system files only · network",
            (HostAccess::None, false) => "system files only · no network",
            (HostAccess::ReadOnly, true) => "read-only host · network",
            (HostAccess::ReadOnly, false) => "read-only host · no network",
            (HostAccess::ReadWrite, true) => "read-write host · network",
            (HostAccess::ReadWrite, false) => "read-write host · no network",
        }
    }
}

/// The bubblewrap sandbox a session's commands run in: the local
/// backend's exec body, with the posture's argv in front.
#[derive(Debug, Clone)]
pub struct BwrapSandbox {
    /// The host directory standing in as the sandbox filesystem.
    root: FsRoot,
    /// The instance's posture.
    posture: Posture,
    /// The shared runtime root, bound read-write at the same path: the
    /// kit helper, the session trees, and the cap socket live there.
    runtime: Option<PathBuf>,
    /// Host paths hidden inside the sandbox: files become
    /// `/dev/null` binds, directories become empty tmpfs mounts.
    masks: Vec<PathBuf>,
    /// Skill trees bound read-only at their host paths. The `none`
    /// posture maps no host home, so these are how the prompt's global
    /// and cross-agent skills stay visible without copying them into
    /// the workspace.
    skill_mounts: Vec<PathBuf>,
}

impl BwrapSandbox {
    /// A sandbox over `root` with `posture`, no runtime bind, and no
    /// masks beyond what the posture itself hides.
    pub fn new(root: FsRoot, posture: Posture) -> Self {
        Self {
            root,
            posture,
            runtime: None,
            masks: Vec::new(),
            skill_mounts: Vec::new(),
        }
    }

    /// Binds `runtime` read-write at the same path inside the sandbox.
    pub fn with_runtime(mut self, runtime: impl Into<PathBuf>) -> Self {
        self.runtime = Some(runtime.into());
        self
    }

    /// Hides `masks` inside the sandbox. Only paths that exist on the
    /// host are emitted, so a machine without `~/.aws` pays nothing.
    pub fn with_masks(mut self, masks: Vec<PathBuf>) -> Self {
        self.masks = masks;
        self
    }

    /// Binds `mounts` read-only at their host paths. The `none`
    /// posture uses this for the skill trees the host tree does not
    /// carry, so discovery's paths are readable without a seed.
    pub fn with_skill_mounts(mut self, mounts: Vec<PathBuf>) -> Self {
        self.skill_mounts = mounts;
        self
    }

    /// The workspace as a string, the prefix the host-absolute file
    /// routes give up before they map through the root.
    fn workspace(&self) -> String {
        self.root.root().to_string_lossy().into_owned()
    }

    /// Starts a command in a detached bwrap and returns once it is
    /// spawned. The keeper omits `--die-with-parent` and sits in its
    /// own session, so it outlives this frontend. `setsid` is the
    /// detach; a host without it gets the same argv without the
    /// session call, which still survives the parent but not a
    /// terminal hangup.
    pub fn spawn_daemon(&self, request: &RunRequest) -> Result<(), SandboxError> {
        let spec = BwrapCommand {
            posture: self.posture,
            runtime: self.runtime.clone(),
            masks: self.masks.clone(),
            skill_mounts: self.skill_mounts.clone(),
            die_with_parent: false,
        }
        .command(request, &self.root)?;
        let mut command = Command::new("setsid");
        command
            .arg(&spec.program)
            .args(&spec.args)
            .current_dir(&spec.current_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for (key, value) in &spec.envs {
            command.env(key, value);
        }
        match command.spawn() {
            Ok(_) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let mut direct = Command::new(&spec.program);
                direct
                    .args(&spec.args)
                    .current_dir(&spec.current_dir)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                for (key, value) in &spec.envs {
                    direct.env(key, value);
                }
                direct.spawn()?;
                Ok(())
            }
            Err(err) => Err(err.into()),
        }
    }

    /// The local sandbox this instance's exec goes through: the same
    /// root and the command wrapper that carries the posture.
    fn local(&self) -> LocalSandbox {
        LocalSandbox::with_wrapper(
            self.root.clone(),
            Arc::new(BwrapCommand {
                posture: self.posture,
                runtime: self.runtime.clone(),
                masks: self.masks.clone(),
                skill_mounts: self.skill_mounts.clone(),
                die_with_parent: true,
            }),
        )
    }
}

#[async_trait]
impl Sandbox for BwrapSandbox {
    async fn run(
        &self,
        request: RunRequest,
        cancelled: &std::sync::atomic::AtomicBool,
        progress: &mut dyn ToolProgress,
    ) -> Result<RunOutcome, SandboxError> {
        self.local().run(request, cancelled, progress).await
    }

    fn spawn_daemon(&self, request: &RunRequest) -> Result<(), SandboxError> {
        BwrapSandbox::spawn_daemon(self, request)
    }

    async fn seed(&self, seed: &WorkspaceSeed) -> Result<(), SandboxError> {
        self.local().seed(seed).await
    }

    async fn read_file(&self, path: &str) -> Result<Vec<u8>, SandboxError> {
        // The file route speaks host paths: the workspace's own path
        // is the sandbox's root here, so the prefix comes off before
        // the root maps the rest.
        let path = under_workspace(&self.workspace(), path);
        self.local().read_file(&path).await
    }

    async fn write_file(&self, path: &str, contents: &[u8]) -> Result<(), SandboxError> {
        let path = under_workspace(&self.workspace(), path);
        self.local().write_file(&path, contents).await
    }
}

/// The command wrapper the local crate calls. It owns the bwrap argv
/// and the environment the sandbox sees; the local crate owns
/// everything after the spawn.
#[derive(Debug, Clone)]
struct BwrapCommand {
    posture: Posture,
    runtime: Option<PathBuf>,
    masks: Vec<PathBuf>,
    skill_mounts: Vec<PathBuf>,
    /// Whether the kernel kills the sandbox when this frontend exits.
    /// A keeper turns it off and detaches, so its process space
    /// survives the frontend that started it.
    die_with_parent: bool,
}

impl CommandWrapper for BwrapCommand {
    fn command(&self, request: &RunRequest, root: &FsRoot) -> Result<CommandSpec, SandboxError> {
        let workspace = root.root();
        let mut args: Vec<OsString> = Vec::new();
        args.push("--unshare-all".into());
        args.push("--hostname".into());
        args.push("rhema".into());
        if self.posture.network {
            args.push("--share-net".into());
        }
        if self.die_with_parent {
            args.push("--die-with-parent".into());
        }
        args.push("--new-session".into());
        args.push("--cap-drop".into());
        args.push("ALL".into());
        args.push("--clearenv".into());

        // The root: the whole host read-only or read-write, or the
        // system tree only.
        match self.posture.host {
            HostAccess::ReadOnly => {
                bind_pair(&mut args, "--ro-bind", Path::new("/"), Path::new("/"))
            }
            HostAccess::ReadWrite => bind_pair(&mut args, "--bind", Path::new("/"), Path::new("/")),
            HostAccess::None => {
                for dir in [
                    "/usr", "/etc", "/run", "/lib", "/lib64", "/lib32", "/bin", "/sbin", "/opt",
                    "/nix",
                ] {
                    let path = Path::new(dir);
                    if path.exists() {
                        bind_pair(&mut args, "--ro-bind-try", path, path);
                    }
                }
            }
        }
        bind_one(&mut args, "--proc", Path::new("/proc"));
        bind_one(&mut args, "--dev", Path::new("/dev"));
        bind_one(&mut args, "--tmpfs", Path::new("/tmp"));

        // The masks hide host trees the command has no business
        // reading. They land after the root and before the writable
        // binds, so a mask never wins over the workspace or the runtime.
        for mask in &self.masks {
            match std::fs::symlink_metadata(mask) {
                Ok(meta) if meta.is_dir() => bind_one(&mut args, "--tmpfs", mask),
                Ok(_) => {
                    args.push("--ro-bind".into());
                    args.push("/dev/null".into());
                    args.push(mask.as_os_str().to_owned());
                }
                Err(_) => {}
            }
        }

        // The `none` posture has no host home, so the skill trees the
        // prompt names are bound at their host paths. `--ro-bind-try`
        // keeps a machine without one of them working.
        for path in &self.skill_mounts {
            bind_pair(&mut args, "--ro-bind-try", path, path);
        }

        bind_pair(&mut args, "--bind", workspace, workspace);
        if let Some(runtime) = &self.runtime {
            bind_pair(&mut args, "--bind", runtime, runtime);
        }
        // The cap endpoint is the one host socket a command may reach;
        // it can sit in a session temp dir outside anything bound so
        // far. Bind the socket file itself, never its parent: a parent
        // of `/tmp` would hand the host's whole temp tree back. Read
        // the path from the request the shell itself gets.
        if let Some(socket) = request.env.get(rhema_bash_cap_socket()) {
            let socket = Path::new(socket);
            if socket.exists() {
                bind_pair(&mut args, "--bind", socket, socket);
            }
        }

        let mut env = BTreeMap::<OsString, OsString>::new();
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let host_home = home.clone();
        let path = std::env::var_os("PATH")
            .unwrap_or_else(|| OsString::from("/usr/local/bin:/usr/bin:/bin"));
        env.insert("PATH".into(), path);
        match self.posture.host {
            HostAccess::None => {
                for dir in [
                    "/tmp/home",
                    "/tmp/home/.cache",
                    "/tmp/home/.config",
                    "/tmp/home/.local/state",
                ] {
                    bind_one(&mut args, "--dir", Path::new(dir));
                }
                env.insert("HOME".into(), "/tmp/home".into());
                env.insert("XDG_CACHE_HOME".into(), "/tmp/home/.cache".into());
                env.insert("XDG_CONFIG_HOME".into(), "/tmp/home/.config".into());
                env.insert("XDG_STATE_HOME".into(), "/tmp/home/.local/state".into());
            }
            HostAccess::ReadOnly | HostAccess::ReadWrite => {
                if let Some(home) = &host_home {
                    env.insert("HOME".into(), home.as_os_str().to_owned());
                    env.insert(
                        "XDG_CONFIG_HOME".into(),
                        std::env::var_os("XDG_CONFIG_HOME")
                            .map(PathBuf::from)
                            .unwrap_or_else(|| home.join(".config"))
                            .as_os_str()
                            .to_owned(),
                    );
                }
                let cache = self
                    .runtime
                    .as_ref()
                    .map(|runtime| runtime.join("cache"))
                    .unwrap_or_else(|| PathBuf::from("/tmp/cache"));
                if self.runtime.is_none() {
                    bind_one(&mut args, "--dir", Path::new("/tmp/cache"));
                }
                env.insert("XDG_CACHE_HOME".into(), cache.as_os_str().to_owned());
                env.insert(
                    "XDG_STATE_HOME".into(),
                    PathBuf::from("/tmp/state").as_os_str().to_owned(),
                );
                bind_one(&mut args, "--dir", Path::new("/tmp/state"));
            }
        }
        env.insert("TMPDIR".into(), "/tmp".into());
        if let Some(term) = std::env::var_os("TERM") {
            env.insert("TERM".into(), term);
        } else {
            env.insert("TERM".into(), "dumb".into());
        }
        if let Some(lang) = std::env::var_os("LANG") {
            env.insert("LANG".into(), lang);
        }
        for name in ["USER", "LOGNAME"] {
            if let Some(value) = std::env::var_os(name) {
                env.insert(name.into(), value);
            }
        }
        for (key, value) in exec_util::NONINTERACTIVE_ENV {
            env.insert((*key).into(), (*value).into());
        }
        for (key, value) in &request.env {
            env.insert(key.into(), value.into());
        }

        // The namespace mounts the host at its own paths, so a cwd
        // that names a host path is already the chdir target. The
        // empty cwd and `/` name the sandbox root, which is the
        // workspace for this posture.
        let chdir = if request.cwd.as_os_str().is_empty() || request.cwd == Path::new("/") {
            workspace.to_path_buf()
        } else {
            if !request.cwd.is_absolute() {
                return Err(SandboxError::Failed(format!(
                    "sandbox path must be absolute: {:?}",
                    request.cwd
                )));
            }
            if request
                .cwd
                .components()
                .any(|part| part == std::path::Component::ParentDir)
            {
                return Err(SandboxError::Failed(format!(
                    "sandbox path escapes the workspace: {:?}",
                    request.cwd
                )));
            }
            request.cwd.clone()
        };
        bind_one(&mut args, "--chdir", &chdir);
        for (key, value) in env {
            args.push("--setenv".into());
            args.push(key);
            args.push(value);
        }
        args.push("--".into());
        args.push("bash".into());
        args.push("-c".into());
        args.push(request.command.clone().into());

        Ok(CommandSpec {
            program: OsString::from("bwrap"),
            args,
            // bwrap changes into the chdir target itself; the process
            // it is spawned from only needs a directory that exists in
            // the new root.
            current_dir: PathBuf::from("/"),
            envs: Vec::new(),
        })
    }
}

/// The cap socket variable, repeated here so the backend does not take
/// a dependency on the bash tool: the shell's contract owns the name.
fn rhema_bash_cap_socket() -> &'static str {
    "RHEMA_CAP_SOCKET"
}

/// Appends one `flag path` option (`--tmpfs`, `--proc`, `--chdir`).
fn bind_one(args: &mut Vec<OsString>, flag: &str, path: &Path) {
    args.push(flag.into());
    args.push(path.as_os_str().to_owned());
}

/// Appends one `flag source destination` option (`--bind`, `--ro-bind`).
fn bind_pair(args: &mut Vec<OsString>, flag: &str, source: &Path, destination: &Path) {
    args.push(flag.into());
    args.push(source.as_os_str().to_owned());
    args.push(destination.as_os_str().to_owned());
}

/// Whether `bwrap` can build a sandbox on this machine. A version
/// check is not enough: kernels and container runtimes that forbid
/// unprivileged user namespaces answer `--version` and then refuse the
/// mount setup, so the probe runs a real one-command sandbox at a
/// budget.
pub fn probe() -> bool {
    let Ok(mut child) = std::process::Command::new("bwrap")
        .args([
            "--ro-bind",
            "/",
            "/",
            "--unshare-all",
            "--die-with-parent",
            "true",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = Instant::now() + PROBE_BUDGET;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => return false,
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn request(command: &str) -> RunRequest {
        RunRequest {
            command: command.to_owned(),
            cwd: "/".into(),
            timeout: Duration::from_secs(30),
            ..Default::default()
        }
    }

    fn argv(posture: Posture) -> Vec<String> {
        argv_with(posture, true)
    }

    fn argv_with(posture: Posture, die_with_parent: bool) -> Vec<String> {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = FsRoot::new(dir.path().to_path_buf()).expect("root");
        let command = BwrapCommand {
            posture,
            runtime: None,
            masks: Vec::new(),
            skill_mounts: Vec::new(),
            die_with_parent,
        };
        let spec = command
            .command(&request("true"), &root)
            .expect("the command builds");
        spec.args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    fn pair(args: &[String], flag: &str, value: &str) -> bool {
        args.windows(2)
            .any(|pair| pair[0] == flag && pair[1] == value)
    }

    #[test]
    fn the_standard_posture_mounts_the_host_read_only_and_shares_net() {
        let args = argv(Posture::default());
        assert!(pair(&args, "--ro-bind", "/"), "{args:?}");
        assert!(args.iter().any(|arg| arg == "--share-net"), "{args:?}");
        assert!(args.iter().any(|arg| arg == "--unshare-all"), "{args:?}");
        assert!(args.iter().any(|arg| arg == "--clearenv"), "{args:?}");
        assert!(pair(&args, "--tmpfs", "/tmp"), "{args:?}");
    }

    #[test]
    fn a_keeper_omits_die_with_parent() {
        let args = argv_with(Posture::default(), false);
        assert!(
            !args.iter().any(|arg| arg == "--die-with-parent"),
            "{args:?}"
        );
        assert!(args.iter().any(|arg| arg == "--unshare-all"), "{args:?}");
    }

    #[test]
    fn the_read_write_posture_binds_the_host_read_write() {
        let args = argv(Posture {
            host: HostAccess::ReadWrite,
            network: true,
        });
        assert!(pair(&args, "--bind", "/"), "{args:?}");
        assert!(!pair(&args, "--ro-bind", "/"), "{args:?}");
        assert!(args.iter().any(|arg| arg == "--share-net"), "{args:?}");
    }

    #[test]
    fn the_read_write_posture_writes_outside_the_workspace() {
        if !probe() {
            eprintln!("bwrap is not available here; the read-write test skips");
            return;
        }
        let ws = tempfile::tempdir().expect("workspace");
        let Ok(base) = std::env::var("CARGO_TARGET_TMPDIR") else {
            eprintln!("the read-write test needs CARGO_TARGET_TMPDIR; it skips");
            return;
        };
        let outside = tempfile::tempdir_in(base).expect("outside");
        let target = outside.path().join("written");
        let root = FsRoot::new(ws.path().to_path_buf()).expect("root");
        let sandbox = BwrapSandbox::new(
            root,
            Posture {
                host: HostAccess::ReadWrite,
                network: true,
            },
        );
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let command = format!(
            "echo ok > '{}' && cat '{}'",
            target.display(),
            target.display()
        );
        let outcome = runtime
            .block_on(sandbox.run(
                request(&command),
                &std::sync::atomic::AtomicBool::new(false),
                &mut rhema_sandbox::OutputOnly(|_| {}),
            ))
            .expect("the command runs");
        assert!(target.is_file(), "the host file is written");
        assert!(String::from_utf8_lossy(&outcome.stdout).contains("ok"));
    }

    #[test]
    fn the_read_write_posture_still_hides_a_masked_path() {
        if !probe() {
            eprintln!("bwrap is not available here; the read-write mask test skips");
            return;
        }
        let Ok(base) = std::env::var("CARGO_TARGET_TMPDIR") else {
            eprintln!("the read-write mask test needs CARGO_TARGET_TMPDIR; it skips");
            return;
        };
        let ws = tempfile::tempdir().expect("workspace");
        let outside = tempfile::tempdir_in(base).expect("outside");
        let secret = outside.path().join("secret.txt");
        std::fs::write(&secret, "classified").expect("secret");
        let root = FsRoot::new(ws.path().to_path_buf()).expect("root");
        let sandbox = BwrapSandbox::new(
            root,
            Posture {
                host: HostAccess::ReadWrite,
                network: true,
            },
        )
        .with_masks(vec![secret.clone()]);
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let command = format!(
            "if [ -s '{}' ]; then cat '{}'; else echo hidden; fi",
            secret.display(),
            secret.display()
        );
        let outcome = runtime
            .block_on(sandbox.run(
                request(&command),
                &std::sync::atomic::AtomicBool::new(false),
                &mut rhema_sandbox::OutputOnly(|_| {}),
            ))
            .expect("the command runs");
        assert!(String::from_utf8_lossy(&outcome.stdout).contains("hidden"));
    }

    #[test]
    fn the_none_posture_has_no_host_root_and_no_network() {
        let args = argv(Posture {
            host: HostAccess::None,
            network: false,
        });
        assert!(
            !args.windows(2).any(|pair| pair == ["--ro-bind", "/"]),
            "{args:?}"
        );
        assert!(!args.iter().any(|arg| arg == "--share-net"), "{args:?}");
        assert!(pair(&args, "--ro-bind-try", "/usr"), "{args:?}");
        assert!(pair(&args, "--dir", "/tmp/home"), "{args:?}");
    }

    #[test]
    fn the_none_posture_binds_the_skill_trees_read_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = FsRoot::new(dir.path().to_path_buf()).expect("root");
        let skills = dir.path().join("skills");
        std::fs::create_dir_all(&skills).expect("skills");
        let command = BwrapCommand {
            posture: Posture {
                host: HostAccess::None,
                network: true,
            },
            runtime: None,
            masks: Vec::new(),
            skill_mounts: vec![skills.clone()],
            die_with_parent: true,
        };
        let spec = command
            .command(&request("true"), &root)
            .expect("the command builds");
        let args: Vec<String> = spec
            .args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(
            pair(&args, "--ro-bind-try", &skills.to_string_lossy()),
            "{args:?}"
        );
    }

    #[test]
    fn the_none_posture_reads_a_skill_tree_without_seeding_a_home() {
        if !probe() {
            eprintln!("bwrap is not available here; the skill mount test skips");
            return;
        }
        let ws = tempfile::tempdir().expect("workspace");
        let home = tempfile::tempdir().expect("home");
        let skills = home.path().join("skills");
        std::fs::create_dir_all(&skills).expect("skills");
        let skill = skills.join("SKILL.md");
        std::fs::write(&skill, "from the host").expect("skill");
        let root = FsRoot::new(ws.path().to_path_buf()).expect("root");
        let sandbox = BwrapSandbox::new(
            root,
            Posture {
                host: HostAccess::None,
                network: true,
            },
        )
        .with_skill_mounts(vec![skills]);
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let command = format!("cat '{}'", skill.display());
        let outcome = runtime
            .block_on(sandbox.run(
                request(&command),
                &std::sync::atomic::AtomicBool::new(false),
                &mut rhema_sandbox::OutputOnly(|_| {}),
            ))
            .expect("the command runs");
        assert_eq!(outcome.code, Some(0));
        assert!(
            String::from_utf8_lossy(&outcome.stdout).contains("from the host"),
            "stdout={:?}",
            String::from_utf8_lossy(&outcome.stdout)
        );
    }

    #[test]
    fn the_workspace_is_bound_writable_after_the_masks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = FsRoot::new(dir.path().to_path_buf()).expect("root");
        let secret = dir.path().join("secret");
        std::fs::write(&secret, "hidden").expect("write");
        let command = BwrapCommand {
            posture: Posture::default(),
            runtime: None,
            masks: vec![secret.clone()],
            skill_mounts: Vec::new(),
            die_with_parent: true,
        };
        let spec = command
            .command(&request("true"), &root)
            .expect("the command builds");
        let args: Vec<String> = spec
            .args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let workspace = root.root().to_string_lossy().into_owned();
        let workspace_at = args
            .windows(2)
            .position(|pair| pair[0] == "--bind" && pair[1] == workspace)
            .expect("the workspace bind");
        let mask_at = args
            .windows(3)
            .position(|triple| {
                triple[0] == "--ro-bind"
                    && triple[1] == "/dev/null"
                    && triple[2] == secret.to_string_lossy()
            })
            .expect("the mask");
        assert!(mask_at < workspace_at, "{args:?}");
    }

    #[test]
    fn a_host_workspace_cwd_is_the_chdir_target_once() {
        let dir = tempfile::tempdir().expect("workspace");
        let root = FsRoot::new(dir.path().to_path_buf()).expect("root");
        let workspace = root.root().to_path_buf();
        // The mapped form LocalSandbox hands the wrapper: the guest
        // workspace path prefixed with the root, which is the doubling
        // the wrapper must not carry into --chdir.
        let command = BwrapCommand {
            posture: Posture::default(),
            runtime: None,
            masks: Vec::new(),
            skill_mounts: Vec::new(),
            die_with_parent: true,
        };
        let mut req = request("true");
        req.cwd = workspace.clone();
        let spec = command.command(&req, &root).expect("the command builds");
        let args: Vec<String> = spec
            .args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let chdir = args
            .windows(2)
            .find(|pair| pair[0] == "--chdir")
            .map(|pair| pair[1].clone())
            .expect("the chdir");
        assert_eq!(chdir, workspace.to_string_lossy(), "{args:?}");
        // `/` is the FsRoot root, the workspace, and stays there.
        let spec = command
            .command(&request("true"), &root)
            .expect("the command builds");
        let args: Vec<String> = spec
            .args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let chdir = args
            .windows(2)
            .find(|pair| pair[0] == "--chdir")
            .map(|pair| pair[1].clone())
            .expect("the chdir");
        assert_eq!(chdir, workspace.to_string_lossy(), "{args:?}");
    }

    #[test]
    fn a_workspace_absolute_file_route_lands_at_the_workspace() {
        let ws = tempfile::tempdir().expect("workspace");
        let root = FsRoot::new(ws.path().to_path_buf()).expect("root");
        let sandbox = BwrapSandbox::new(root, Posture::default());
        let path = ws.path().join(".rhema").join(".seeded");
        let path = path.to_string_lossy().into_owned();
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        runtime
            .block_on(sandbox.write_file(&path, b"1"))
            .expect("the write lands");
        assert!(ws.path().join(".rhema").join(".seeded").is_file());
        let doubled = ws
            .path()
            .join(ws.path().strip_prefix("/").expect("an absolute tempdir"));
        assert!(
            !doubled.join(".rhema").join(".seeded").exists(),
            "the workspace prefix is not mapped twice"
        );
        assert_eq!(
            runtime
                .block_on(sandbox.read_file(&path))
                .expect("the read lands"),
            b"1"
        );
    }

    #[test]
    fn a_real_sandbox_starts_in_the_host_workspace_path() {
        if !probe() {
            eprintln!("bwrap is not available here; the cwd test skips");
            return;
        }
        let ws = tempfile::tempdir().expect("workspace");
        std::fs::write(ws.path().join("note.txt"), "here").expect("the note is written");
        let root = FsRoot::new(ws.path().to_path_buf()).expect("root");
        let workspace = std::fs::canonicalize(ws.path()).expect("the workspace resolves");
        let sandbox = BwrapSandbox::new(root, Posture::default());
        let mut req = request("pwd && cat note.txt");
        req.cwd = workspace.clone();
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let outcome = runtime
            .block_on(sandbox.run(
                req,
                &std::sync::atomic::AtomicBool::new(false),
                &mut rhema_sandbox::OutputOnly(|_| {}),
            ))
            .expect("the command runs");
        let stdout = String::from_utf8_lossy(&outcome.stdout);
        assert_eq!(outcome.code, Some(0), "stdout={stdout:?}");
        assert_eq!(
            stdout.lines().next(),
            Some(workspace.to_string_lossy().as_ref()),
            "the command starts in the workspace, not a doubled path: {stdout:?}"
        );
        assert!(stdout.contains("here"), "{stdout}");
    }

    #[test]
    fn postures_parse_the_stored_spellings() {
        assert_eq!(Posture::from_parts(None, None), Ok(Posture::default()));
        assert_eq!(
            Posture::from_parts(Some("none"), Some(false)),
            Ok(Posture {
                host: HostAccess::None,
                network: false,
            })
        );
        assert_eq!(
            Posture::from_parts(Some("rw"), None),
            Ok(Posture {
                host: HostAccess::ReadWrite,
                network: true,
            })
        );
        assert!(Posture::from_parts(Some("everything"), None).is_err());
    }

    #[test]
    fn masks_hide_a_shared_directory_and_the_runtime_survives_them() {
        if !probe() {
            eprintln!("bwrap is not available here; the mask test skips");
            return;
        }
        let ws = tempfile::tempdir().expect("workspace");
        let outside = tempfile::tempdir().expect("outside");
        let runtime = outside.path().join("runtime");
        std::fs::create_dir_all(&runtime).expect("runtime");
        std::fs::write(outside.path().join("secret.txt"), "classified").expect("secret");
        let root = FsRoot::new(ws.path().to_path_buf()).expect("root");
        let sandbox = BwrapSandbox::new(root, Posture::default())
            .with_masks(vec![outside.path().to_path_buf()])
            .with_runtime(runtime.clone());
        let command = format!(
            "(cat {}/secret.txt 2>/dev/null || echo hidden) && echo ok > {}/marker",
            outside.path().display(),
            runtime.display()
        );
        let runtime_handle = tokio::runtime::Runtime::new().expect("runtime");
        let outcome = runtime_handle
            .block_on(sandbox.run(
                request(&command),
                &std::sync::atomic::AtomicBool::new(false),
                &mut rhema_sandbox::OutputOnly(|_| {}),
            ))
            .expect("the command runs");
        let stdout = String::from_utf8_lossy(&outcome.stdout);
        assert!(stdout.contains("hidden"), "{stdout}");
        assert!(
            runtime.join("marker").is_file(),
            "the runtime bind lands after the mask"
        );
    }

    #[test]
    fn a_cap_socket_outside_the_workspace_is_bound_for_the_command() {
        if !probe() {
            eprintln!("bwrap is not available here; the cap test skips");
            return;
        }
        let ws = tempfile::tempdir().expect("workspace");
        let caps = tempfile::tempdir().expect("caps");
        let socket = caps.path().join("cap.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).expect("the socket binds");
        let root = FsRoot::new(ws.path().to_path_buf()).expect("root");
        let sandbox = BwrapSandbox::new(root, Posture::default());
        let mut req = request(r#"[ -S "$RHEMA_CAP_SOCKET" ] && echo sock"#);
        req.env.insert(
            "RHEMA_CAP_SOCKET".into(),
            socket.to_string_lossy().into_owned(),
        );
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let outcome = runtime
            .block_on(sandbox.run(
                req,
                &std::sync::atomic::AtomicBool::new(false),
                &mut rhema_sandbox::OutputOnly(|_| {}),
            ))
            .expect("the command runs");
        let stdout = String::from_utf8_lossy(&outcome.stdout);
        assert!(stdout.contains("sock"), "{stdout}");
    }

    #[test]
    fn the_none_posture_has_no_host_home_and_a_writable_private_one() {
        if !probe() {
            eprintln!("bwrap is not available here; the system test skips");
            return;
        }
        let ws = tempfile::tempdir().expect("workspace");
        let root = FsRoot::new(ws.path().to_path_buf()).expect("root");
        let sandbox = BwrapSandbox::new(
            root,
            Posture {
                host: HostAccess::None,
                network: true,
            },
        );
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let outcome = runtime
            .block_on(sandbox.run(
                request(
                    r#"[ -d /home ] && echo home || echo nohome; echo ok > "$HOME/x" && cat "$HOME/x""#,
                ),
                &std::sync::atomic::AtomicBool::new(false),
                &mut rhema_sandbox::OutputOnly(|_| {}),
            ))
            .expect("the command runs");
        let stdout = String::from_utf8_lossy(&outcome.stdout);
        assert!(stdout.contains("nohome"), "{stdout}");
        assert!(stdout.contains("ok"), "{stdout}");
    }

    #[test]
    fn a_real_sandbox_keeps_the_workspace_and_hides_the_rest() {
        if !probe() {
            eprintln!("bwrap is not available here; the smoke test skips");
            return;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let outside = tempfile::tempdir().expect("outside");
        let root = FsRoot::new(dir.path().to_path_buf()).expect("root");
        let sandbox = BwrapSandbox::new(root, Posture::default());
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let command = format!(
            "echo inside > inside.txt && cat inside.txt && \
             (echo no > {}/written 2>/dev/null || echo denied)",
            outside.path().display()
        );
        let outcome = runtime
            .block_on(sandbox.run(
                request(&command),
                &std::sync::atomic::AtomicBool::new(false),
                &mut rhema_sandbox::OutputOnly(|_| {}),
            ))
            .expect("the command runs");
        let stdout = String::from_utf8_lossy(&outcome.stdout);
        assert!(
            stdout.contains("inside"),
            "stdout={stdout:?} stderr={:?} code={:?}",
            String::from_utf8_lossy(&outcome.stderr),
            outcome.code
        );
        assert!(stdout.contains("denied"), "{stdout}");
        assert!(dir.path().join("inside.txt").is_file());
        assert!(!outside.path().join("written").exists());
    }
}

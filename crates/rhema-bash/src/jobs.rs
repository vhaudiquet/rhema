//! The `job` macro: background shells the model starts now and reads
//! from on a later turn.
//!
//! A dev server, a watcher, or a build outlives one `bash` call, and a
//! foreground call that waits on it burns the tool's timeout and the
//! model's context. So the surface is a bash function, the same shape as
//! [`crate::vision`]:
//!
//! ```sh
//! job run "npm run dev"
//! job logs abc
//! job stop abc
//! ```
//!
//! The macro is shell text ([`SHELL_BODY`]): it drives the backend
//! directly, so no helper process sits between the model and `gob`.
//! [`BACKEND`] is the only place the backend's name appears. This module
//! owns the pieces around that text:
//!
//! - **The row projection.** [`rows_for`] reads the backend's JSON into
//!   [`JobRow`]: the `bash -c` wrapper comes off, the `[<session>]`
//!   description tag becomes the owner, and a job started outside the
//!   macro is nobody's.
//! - **The self-stop record.** The body's ending verbs (`stop`, `rm`,
//!   `shutdown`) append the ids and run keys they stopped to a
//!   session-scoped file under the temp dir, and the frontend reads it
//!   ([`stopped_records`]) before minting a finish: a job the model
//!   ordered stopped must not come back as a notice telling it what it
//!   just did. The run key keeps an old stop from suppressing a restart.
//! - **The gate.** [`available`] probes `gob add --description` once per
//!   process. Without the flag there is no `job` function and no prompt
//!   section.
//!
//! The backend owns the daemon, the logs, the exit codes, and the
//! readiness heuristics. The frontend subscribes to its event stream and
//! reads the same row shape ([`parse_event_line`]).

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};

pub mod kind;

/// The bash function's name, and the model's whole interface. A rename is
/// this constant, the prompt section, and the spec text.
pub const NAME: &str = "job";

/// The env var carrying the session id the jobs are tagged with.
pub const VAR_SESSION: &str = "RHEMA_SESSION";

/// The env var naming the file the tag lives in. A shell keeps the env
/// map it was wired with, so a frontend that switches conversations
/// cannot retag it by rebuilding the config; it rewrites this file
/// instead, and the shell body reads the tag there first. The file sits
/// in the process's own directory.
pub const VAR_SESSION_FILE: &str = "RHEMA_JOBS_SESSION";

/// The backend CLI the macro and the strip drive. Swapping it means a
/// new name and the row projection in one module; the prompt and the
/// function name never name it.
pub const BACKEND: &str = "gob";

/// The longest owner tag [`owner_of`] trusts. A session id is 19
/// characters (`<millis:016>-<n:02>`), and the tag is that id, so the
/// bound has to sit above it; a longer token means the description's
/// brackets are something else entirely.
const MAX_ID_CHARS: usize = 32;

/// Exit code when the backend binary is missing from the machine: the
/// listing answers with it, and the subscription reads it as "no jobs
/// here, give up".
pub const EXIT_NO_BACKEND: i32 = 5;

/// The system-prompt section a wired frontend renders: the macro's whole
/// documentation, as [`include_str!`] of the file beside this module,
/// the same crate-root data file the system template ships as. No
/// trailing newline: the template interpolates the bytes verbatim.
pub const PROMPT_SECTION: &str = include_str!("../SYSTEM_JOBS.md");

/// The function body: it drives `gob` directly and reads its JSON with
/// `jq`, with no helper process between the model and the backend.
pub const SHELL_BODY: &str = include_str!("jobs/shell.sh");

/// The `job` shell macro, for a placement that has no helper to exec.
pub fn shell() -> crate::runtime::Shell {
    crate::runtime::Shell::new(NAME, SHELL_BODY).expect("the jobs macro is valid shell")
}

/// One process's wiring: the env map a frontend layers over
/// `HostAgentConfig::shell_env` and the prompt section to render.
pub struct Wiring {
    /// The env map: `RHEMA_SESSION` and `RHEMA_JOBS_SESSION`.
    pub shell_env: BTreeMap<String, String>,
    /// The prompt's `jobs` section text, verbatim.
    pub section: &'static str,
    dir: PathBuf,
}

impl Wiring {
    /// The file holding the tag this shell runs under.
    fn session_path(&self) -> PathBuf {
        self.dir.join("session")
    }

    /// Rewrites the tag the shells read. The init file and the env map
    /// stay as wired: only the tag follows the frontend, which is the
    /// one thing that changes when it attaches another conversation.
    pub fn retag(&self, session: &str) -> std::io::Result<()> {
        std::fs::write(self.session_path(), session.as_bytes())
    }

    fn set_session(&self, session: &str) -> std::io::Result<()> {
        self.retag(session)
    }
}

impl Drop for Wiring {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

static WIRED: OnceLock<Option<Arc<Wiring>>> = OnceLock::new();

/// The process's wiring, built on first use and kept for the process's
/// life. `None` when the backend is not installed: a machine without
/// `gob` gets no `job` function and no prompt section, rather than a
/// command that fails at the model's first use.
///
/// The `session` here is the first session only: the tag rides the tag
/// file and moves with [`retag`] when the frontend attaches another
/// conversation. A wiring is never rebuilt, because the shells already
/// holding its env map would keep the old tag.
pub fn wire(session: &str) -> Option<&'static Arc<Wiring>> {
    WIRED
        .get_or_init(|| {
            if !available() {
                return None;
            }
            let dir = crate::init::temp_dir("rhema-jobs").ok()?;
            provision_in_dir(dir, session).map(Arc::new).ok()
        })
        .as_ref()
}

/// Points every shell wired in this process at `session`: the tag file
/// the shells read is rewritten, so a frontend that attaches another
/// conversation keeps `job run` tagging its jobs under the session it
/// now owns, without rebuilding an agent that is already out.
///
/// `None` when nothing is wired (no backend, or no shell yet).
///
/// # Errors
///
/// As the write: a tag file that cannot be rewritten leaves the shells
/// on the previous session, and the caller says so.
pub fn retag(session: &str) -> Option<std::io::Result<()>> {
    WIRED
        .get()
        .and_then(|wired| wired.as_ref())
        .map(|wiring| wiring.retag(session))
}

/// What the one edition of the backend on `PATH` can do.
enum Installed {
    /// No backend: a session without `job`, which is not a fault.
    Absent,
    /// A backend with the flag this module cannot work without.
    Ready,
    /// Installed, answers `--version`, and cannot tag a job.
    TooOld(&'static str),
}

/// What `PATH` holds, probed once per process.
///
/// The probe asks for the flag rather than the version number: `gob add
/// --description` is the whole attribution mechanism, and the backend
/// reports its version as `dev` when built from source, so a number would
/// gate nothing. A backend that lacks the flag would take the job and
/// lose its owner, which is worse than refusing to wire at all.
fn installed() -> &'static Installed {
    static STATE: OnceLock<Installed> = OnceLock::new();
    STATE.get_or_init(|| probe(Path::new(BACKEND)))
}

/// The probe itself, on a named binary: the cached [`installed`] asks
/// `PATH`, the tests ask a script written for the question.
fn probe(backend: &Path) -> Installed {
    // `help add`, never `add --help`: the backend forwards unknown flags
    // after the verb to the job it is starting, so `add --help` tries to
    // run a program called `--help`.
    let Ok(help) = Command::new(backend).arg("help").arg("add").output() else {
        return Installed::Absent;
    };
    let text = String::from_utf8_lossy(&help.stdout).into_owned();
    if help.status.success() && text.contains("--description") {
        return Installed::Ready;
    }
    Installed::TooOld(Box::leak(
        format!(
            "`{BACKEND}` is too old: `{NAME}` needs `{BACKEND} add --description` (gob 3.x). Install the release tarball or the Homebrew tap; `go install ...@latest` fetches 1.x, because the module path has no major-version suffix."
        )
        .into_boxed_str(),
    ))
}

/// Whether the backend CLI on `PATH` can serve this module, probed once
/// per process. This is what keeps a missing backend quiet everywhere
/// else: no function, no prompt section, no strip.
pub fn available() -> bool {
    matches!(installed(), Installed::Ready)
}

/// The one-line reason `job` is switched off, when the backend is
/// installed but cannot do the job. `None` when the backend is fine and
/// when it is absent: nobody needs a warning for a feature they never
/// asked to install.
pub fn backend_problem() -> Option<&'static str> {
    match installed() {
        Installed::TooOld(reason) => Some(reason),
        Installed::Absent | Installed::Ready => None,
    }
}

/// Provisions the state into `dir`, the shared-root placement: the
/// sandbox session tree owns the directory, and the returned wiring
/// keeps it alive for the process's life. The tag file lands at
/// `dir/session`, the path the shared kit env names.
///
/// # Errors
///
/// The directory or the tag file cannot be written.
pub fn provision_shared(dir: PathBuf, session: &str) -> std::io::Result<Wiring> {
    provision_in_dir(dir, session)
}

/// The state provision: the 0700 dir, the env map, the tag file. The
/// kit init file is not written here; placement writes the one every
/// shell reads.
fn provision_in_dir(dir: PathBuf, session: &str) -> std::io::Result<Wiring> {
    std::fs::create_dir_all(&dir)?;
    let mut shell_env = BTreeMap::new();
    shell_env.insert(VAR_SESSION.to_owned(), session.to_owned());

    let mut wiring = Wiring {
        shell_env,
        section: PROMPT_SECTION,
        dir,
    };
    wiring.shell_env.insert(
        VAR_SESSION_FILE.to_owned(),
        wiring.session_path().display().to_string(),
    );
    // The env var is what a fresh shell reads; the file is what a shell
    // already wired reads, after a frontend retagged the session under
    // it (see [`retag`]). Both are written here, so the two agree until
    // a retag moves them.
    wiring.set_session(session)?;
    Ok(wiring)
}

/// One job as the backend reports it: the backend's fields the frontend
/// draws, with the command unwrapped from the `bash -c` this module
/// added. The frontend parses `job ls --json` into these and never talks
/// to the backend itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRow {
    /// The backend's job id: what `logs`, `stop`, and `wait` take.
    pub id: String,
    /// An opaque key for the current run. It changes when the backend
    /// restarts a job, and falls back to `started_at` when no run id is
    /// exposed.
    pub run_key: Option<String>,
    /// `running`, `stopped`, or whatever the backend names it.
    pub status: String,
    /// The process's exit code once stopped, when the backend reports one.
    pub exit_code: Option<i32>,
    /// The shell line as the model wrote it, unwrapped.
    pub command: String,
    /// The session that started it, from the description tag. `None` for
    /// a job started outside this macro.
    pub session: Option<String>,
    /// When the backend says the job started (its own clock and format).
    pub started_at: Option<String>,
}

impl JobRow {
    /// The key used to match a self-stop record to this run. Rows from
    /// older producers may only carry `started_at`.
    pub fn run_key(&self) -> Option<&str> {
        self.run_key.as_deref().or(self.started_at.as_deref())
    }
}

/// The backend's listing entry: only the fields this module reads, with
/// every optional one defaulted, so a backend that adds fields keeps
/// working.
#[derive(Debug, Clone, Deserialize)]
struct BackendJob {
    id: String,
    status: String,
    command: Vec<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    exit_code: Option<i32>,
    #[serde(default)]
    started_at: Option<String>,
    #[serde(default)]
    run_id: Option<String>,
    #[serde(default)]
    current_run_id: Option<String>,
    #[serde(default)]
    stdout_path: Option<String>,
}

impl BackendJob {
    /// The current run's key, preferring the backend's explicit id and
    /// then the run id in its log path. The timestamp is only a fallback
    /// for backends that expose neither.
    fn run_key(&self) -> Option<String> {
        self.run_id
            .clone()
            .or_else(|| self.current_run_id.clone())
            .or_else(|| {
                self.stdout_path.as_deref().and_then(|path| {
                    Path::new(path)
                        .file_name()?
                        .to_str()?
                        .strip_suffix(".stdout.log")
                        .map(str::to_owned)
                })
            })
            .or_else(|| self.started_at.clone())
    }

    /// The row the listing prints and the frontend parses.
    fn row(&self) -> JobRow {
        JobRow {
            id: self.id.clone(),
            run_key: self.run_key(),
            status: self.status.clone(),
            exit_code: self.exit_code,
            command: unwrap_command(&self.command),
            session: owner_of(self.description.as_deref()),
            started_at: self.started_at.clone(),
        }
    }
}

/// A backend command line as the model wrote it: the `bash -c` wrapper
/// this module adds is undone, and a job started outside the macro shows
/// its argv joined by spaces.
fn unwrap_command(command: &[String]) -> String {
    match command {
        [shell, flag, line] if shell == "bash" && flag == "-c" => line.clone(),
        _ => command.join(" "),
    }
}

/// The session id a description is tagged with, if any: `[<id>] <cmd>`.
fn owner_of(description: Option<&str>) -> Option<String> {
    let rest = description?.strip_prefix('[')?;
    let (id, _) = rest.split_once(']')?;
    let id = id.trim();
    (!id.is_empty() && id.chars().count() <= MAX_ID_CHARS).then(|| id.to_owned())
}

/// One self-stop record. The run key distinguishes two runs that share
/// a backend job id.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StopRecord {
    /// The backend's job id.
    pub id: String,
    /// The run key captured before the stop, when the backend exposed one.
    pub run_key: Option<String>,
}

impl StopRecord {
    /// Builds a record for a job id and its optional run key.
    pub fn new(id: impl Into<String>, run_key: Option<String>) -> Self {
        Self {
            id: id.into(),
            run_key,
        }
    }

    /// Parses one `id` or `id<TAB>run_key` line. The tab-separated form
    /// is written by the current shell macro; the bare form is accepted
    /// for records left by older versions.
    pub fn parse(line: &str) -> Option<Self> {
        let line = line.trim();
        if line.is_empty() {
            return None;
        }
        let (id, run_key) = line
            .split_once('\t')
            .map_or((line, None), |(id, key)| (id, Some(key)));
        if id.is_empty() {
            return None;
        }
        Some(Self {
            id: id.to_owned(),
            run_key: run_key.filter(|key| !key.is_empty()).map(str::to_owned),
        })
    }

    /// Whether this record describes the run in `row`. A legacy bare id
    /// matches only when the row has no run key either. If just one side
    /// has a key, the record is ambiguous and fails open so it cannot
    /// hide a finish.
    pub fn matches(&self, row: &JobRow) -> bool {
        if self.id != row.id {
            return false;
        }
        match (self.run_key.as_deref(), row.run_key()) {
            (Some(expected), Some(actual)) => expected == actual,
            (None, None) => true,
            _ => false,
        }
    }
}

/// The record of the jobs a session stopped through this macro: one id
/// and optional run key per line, in the temp dir, keyed by the session
/// tag. The ending verbs append; the frontend's subscription reads
/// before minting. Records stay append-only, but a restart's new run key
/// makes an earlier record irrelevant to the replacement run.
fn stopped_record_path(session: &str) -> PathBuf {
    std::env::temp_dir().join(format!("rhema-jobs-{session}-stopped"))
}

/// The records at `path`. An absent file records nothing; a line torn by
/// a failing write simply never matches a row.
fn stopped_records_in(path: &Path) -> HashSet<StopRecord> {
    std::fs::read_to_string(path)
        .map(|text| text.lines().filter_map(StopRecord::parse).collect())
        .unwrap_or_default()
}

/// Removes the record at `path`: the session is over, its suppressions
/// are history. Best effort.
fn forget_stopped_in(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// The runs this session stopped through the macro: what the frontend's
/// subscription consults before minting a finish.
pub fn stopped_records(session: &str) -> HashSet<StopRecord> {
    stopped_records_in(&stopped_record_path(session))
}

/// The ids in the self-stop record, without their run keys. Kept for
/// callers that only need the legacy id view; notification matching uses
/// [`stopped_records`] so a restart cannot inherit an old suppression.
pub fn stopped_ids(session: &str) -> HashSet<String> {
    stopped_records(session)
        .into_iter()
        .map(|record| record.id)
        .collect()
}

/// Forgets the record: the session's process is on its way out.
pub fn forget_stopped(session: &str) {
    forget_stopped_in(&stopped_record_path(session));
}

/// The rows one listing prints. A job started outside the macro has no tag
/// and is never "ours", which keeps a hand-started `gob add` out of a
/// session's strip.
fn owned_rows(backend: &Path, cwd: &Path, session: &str) -> Result<Vec<JobRow>, i32> {
    let jobs = list_backend(backend, cwd)?;
    Ok(jobs
        .iter()
        .filter(|job| owner_of(job.description.as_deref()).as_deref() == Some(session))
        .map(BackendJob::row)
        .collect())
}

/// Why a listing did not answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListingError {
    /// The backend binary is not on `PATH`. The job kind reads this as
    /// "no job backend", not as a lost job.
    NoBackend,
    /// The backend answered with an error, or its JSON did not parse.
    Failed(String),
}

/// One session's rows, as the job kind reads them: the listing scoped
/// by the tag, whatever directory the jobs were started in.
pub fn rows_for(backend: &Path, cwd: &Path, tag: &str) -> Result<Vec<JobRow>, ListingError> {
    owned_rows(backend, cwd, tag).map_err(|code| {
        if code == EXIT_NO_BACKEND {
            ListingError::NoBackend
        } else {
            ListingError::Failed(format!("the listing exited with {code}"))
        }
    })
}

/// One daemon event's kind, from the `events` stream's `type` field.
/// The stream also carries run-level twins of these (`run_started`,
/// `run_stopped`) whenever a job restarts; this module reads only the
/// job-level events, so a restart is one `Started`, not three lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    /// A new job was created.
    Added,
    /// A stopped job was started again.
    Started,
    /// A running job's process ended.
    Stopped,
    /// A job was removed from the listing.
    Removed,
}

/// One daemon event from the `events` stream: the kind, and the job's
/// row exactly as the listing would carry it, so the same tag filter,
/// command unwrap, and exit-code vocabulary apply to both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobEvent {
    /// What happened.
    pub kind: EventKind,
    /// The job as the listing names it at the moment of the event.
    pub row: JobRow,
}

/// The event line's envelope: the fields this module reads, with the
/// rest ignored, so a backend that adds fields keeps working.
#[derive(Debug, Deserialize)]
struct EventLine {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    job: Option<BackendJob>,
}

/// One line of the daemon's event stream, parsed. `None` for anything
/// that carries no job-level event: the run-level twins, a banner, a
/// torn write. The `job` payload is the listing's own shape, defaulted
/// the same way, so an `Added` event simply carries no exit code yet.
pub fn parse_event_line(line: &str) -> Option<JobEvent> {
    let parsed: EventLine = serde_json::from_str(line).ok()?;
    let kind = match parsed.kind.as_str() {
        "job_added" => EventKind::Added,
        "job_started" => EventKind::Started,
        "job_stopped" => EventKind::Stopped,
        "job_removed" => EventKind::Removed,
        _ => return None,
    };
    let row = parsed.job?.row();
    Some(JobEvent { kind, row })
}

/// The daemon's event stream as a child command: one subscription,
/// one JSON line per event on stdout, open until the daemon goes away
/// or the reader kills it. `--all`, like the listing, because the
/// session tag is the real filter and a job started in a
/// subdirectory must still reach its session.
pub fn events_command(backend: &Path) -> Command {
    let mut command = Command::new(backend);
    command.arg("events").arg("--all");
    command
}

/// The backend's machine-wide listing, parsed. The error is the exit
/// code the caller returns.
fn list_backend(backend: &Path, cwd: &Path) -> Result<Vec<BackendJob>, i32> {
    let mut command = Command::new(backend);
    command
        .current_dir(cwd)
        .arg("list")
        .arg("--json")
        .arg("--all");
    let output = match command.output() {
        Ok(output) => output,
        Err(_) => return Err(EXIT_NO_BACKEND),
    };
    if !output.status.success() {
        return Err(1);
    }
    let text = String::from_utf8_lossy(&output.stdout);
    // An empty listing is a legal answer, and a backend may print nothing
    // at all rather than `[]`.
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str(&text).map_err(|_| 1)
}

#[cfg(test)]
mod tests;

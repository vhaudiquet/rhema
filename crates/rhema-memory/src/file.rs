//! The durable [`MemoryStore`]: one markdown file per record, in a flat
//! directory the consumer chooses.
//!
//! ```text
//! root/
//!   20261008T113456-00000000.md
//!   20261008T113457-00000001.md
//! ```
//!
//! Each file is YAML frontmatter followed by the body verbatim:
//!
//! ```yaml
//! ---
//! id: 20261008T113456-00000000
//! scope: Global
//! tags: [commits, convention]
//! created_at: 1759923296123
//! updated_at: 1759923296123
//! decay: long
//! status: {kind: active}
//! ---
//! Commit messages follow Conventional Commits with component scopes.
//! ```
//!
//! The id is the filename, so `ls` reads chronologically and a
//! model-supplied id can never name a path outside the root
//! ([`check_id`](crate::record) guards every entry point). Scope lives in
//! the frontmatter rather than the directory tree, so re-scoping is a
//! rewrite, not a move. A stray `---` line in a body cannot be confused
//! with the delimiter, the frontmatter ends at the *second* delimiter.
//!
//! The temporal fields ([`valid_from`](crate::record::MemoryRecord), the
//! horizon, decay, provenance, subject, status, verification, hint) are
//! optional in the frontmatter with derivable defaults, so a directory
//! written before they existed reads unchanged and enriches itself as
//! each record is next touched.
//!
//! Writes are atomic: a `put` writes to a `.tmp` sibling, `sync_all`s it,
//! renames, and fsyncs the directory, so a `put` that returned `Ok`
//! survives a crash. A crash
//! *during* a write can leave a `.tmp` behind; the `.md`-only scan ignores
//! it. Files a hand edit corrupted are skipped by `search` and reported
//! by `get`/`put` as [`MemoryError::Corrupt`], never taken down, and
//! `forget` still removes them.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::record::{
    Decay, IdCounter, MemoryDraft, MemoryRecord, Scope, Source, Status, VerifyHint, check_id,
    compose, normalize_tags, with_defaults,
};
use crate::review::ReviewItem;
use crate::search::{KeywordRanker, MemoryQuery, Ranker, Ranking, select_ranked};
use crate::store::{MemoryError, MemoryStore};

/// The durable [`MemoryStore`] over a directory of markdown records.
/// Shareable; every operation is serialized by an internal mutex, so all
/// of its mutations are atomic.
pub struct FileMemoryStore {
    root: PathBuf,
    ids: IdCounter,
    lock: Mutex<()>,
    ranker: Box<dyn Ranker>,
}

/// The frontmatter half of a record file; the body follows the second
/// delimiter. Every temporal field defaults, so a v1 file, which carried
/// none of them, parses unchanged.
#[derive(Serialize, Deserialize)]
struct RecordMeta {
    id: String,
    scope: Scope,
    tags: Vec<String>,
    created_at: u64,
    updated_at: u64,
    #[serde(default)]
    valid_from: Option<u64>,
    #[serde(default)]
    valid_until: Option<u64>,
    #[serde(default)]
    decay: Option<Decay>,
    #[serde(default)]
    source: Option<Source>,
    #[serde(default)]
    subject: Option<String>,
    #[serde(default)]
    status: Option<Status>,
    #[serde(default)]
    verified_at: Option<u64>,
    #[serde(default)]
    verify_hint: Option<VerifyHint>,
}

impl FileMemoryStore {
    /// A store rooted at `root`, created if missing, fail fast on an
    /// unwritable root rather than at first write.
    pub fn new(root: impl Into<PathBuf>) -> io::Result<Self> {
        let root = root.into();
        fs::create_dir_all(&root)?;
        Ok(Self {
            root,
            ids: IdCounter::default(),
            lock: Mutex::new(()),
            ranker: Box::new(KeywordRanker),
        })
    }

    /// The same store with a different ranking policy, for example a
    /// semantic one. Visibility is not the ranker's to change, so the
    /// store keeps every other rule as it was.
    pub fn with_ranker(mut self, ranker: Box<dyn Ranker>) -> Self {
        self.ranker = ranker;
        self
    }

    /// A record file's path: the id is the filename.
    fn path(&self, id: &str) -> PathBuf {
        self.root.join(format!("{id}.md"))
    }

    /// A fresh id whose file does not exist yet, the counter is
    /// process-local, so a second lifetime in the same wall-clock second
    /// retries through here.
    fn fresh_id(&self, now: SystemTime) -> String {
        loop {
            let candidate = self.ids.fresh(now);
            if !self.path(&candidate).exists() {
                return candidate;
            }
        }
    }
}

fn now_millis(now: SystemTime) -> u64 {
    now.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Renders a record to its file text: frontmatter, then the body
/// verbatim, round-trips are exact, so no newline is added or stripped.
fn serialize(record: &MemoryRecord) -> Result<String, MemoryError> {
    let meta = RecordMeta {
        id: record.id.clone(),
        scope: record.scope.clone(),
        tags: record.tags.clone(),
        created_at: record.created_at,
        updated_at: record.updated_at,
        valid_from: Some(record.valid_from),
        valid_until: record.valid_until,
        decay: Some(record.decay),
        source: Some(record.source.clone()),
        subject: record.subject.clone(),
        status: Some(record.status.clone()),
        verified_at: record.verified_at,
        verify_hint: record.verify_hint.clone(),
    };
    let yaml = serde_saphyr::to_string(&meta)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let yaml = yaml.strip_prefix("---\n").unwrap_or(&yaml);
    Ok(format!("---\n{yaml}---\n{}", record.body))
}

/// Names one process's temp files; see [`write_file`].
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Writes through a uniquely named `.tmp` sibling, `sync_all`ed, then
/// renamed with the directory synced, the return is the moment the write
/// is durable: the rename alone is not, a crash can lose a directory
/// entry the fs did not yet flush.
///
/// The temp name carries the pid and a per-process sequence and is opened
/// with `create_new`: a fixed name let two processes on one root open the
/// same temp, truncate each other's bytes, and rename the mixture over the
/// good record.
fn write_file(path: &Path, record: &MemoryRecord) -> Result<(), MemoryError> {
    let text = serialize(record)?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("memory");
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let (tmp, mut file) = loop {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!(".{name}.{}.{seq}.tmp", std::process::id()));
        // A memory file holds conversation-derived content, so it lands
        // `0600` at creation like every other store's files; a plain
        // `fs::write` takes the umask's `0644`.
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&candidate) {
            Ok(file) => break (candidate, file),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.into()),
        }
    };
    let written = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    if let Err(err) = written {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    fs::rename(&tmp, path)?;
    sync_dir(path)
}

/// Fsyncs the directory that now names the file, the same tail
/// `rhema-session-store-file`'s atomic write performs: platforms that
/// refuse a directory handle (and filesystems that refuse its fsync)
/// are ignored, there the rename is all the durability there is.
/// Windows takes the non-unix arm because it refuses to open a
/// directory as a file at all.
fn sync_dir(path: &Path) -> Result<(), MemoryError> {
    #[cfg(unix)]
    {
        let dir = path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let handle = match fs::File::open(dir) {
            Ok(handle) => handle,
            Err(err) if unsupported(&err) => return Ok(()),
            Err(err) => return Err(err.into()),
        };
        match handle.sync_all() {
            Ok(()) => Ok(()),
            Err(err) if unsupported(&err) => Ok(()),
            Err(err) => Err(err.into()),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

/// Whether the platform declined the directory fsync rather than failing.
#[cfg(unix)]
fn unsupported(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
    )
}

/// Parses a record file. `Corrupt` says what was wrong; `search` skips
/// these, `get` and `put` report them.
fn read_file(path: &Path) -> Result<MemoryRecord, MemoryError> {
    let text = fs::read_to_string(path)?;
    let corrupt = |reason: &str| MemoryError::Corrupt {
        path: path.to_path_buf(),
        reason: reason.to_owned(),
    };
    let rest = text
        .strip_prefix("---\n")
        .ok_or_else(|| corrupt("missing frontmatter"))?;
    let (yaml, body) = rest
        .split_once("\n---\n")
        .ok_or_else(|| corrupt("unterminated frontmatter"))?;
    let meta: RecordMeta = serde_saphyr::from_str(yaml).map_err(|e| corrupt(&e.to_string()))?;
    check_id(&meta.id).map_err(|e| corrupt(&e.to_string()))?;
    if body.trim().is_empty() {
        return Err(corrupt("empty body"));
    }
    let (valid_from, decay, source, status) = with_defaults(
        meta.valid_from,
        meta.created_at,
        meta.decay,
        &meta.tags,
        meta.source,
        meta.status,
    );
    Ok(MemoryRecord {
        id: meta.id,
        scope: meta.scope,
        tags: meta.tags,
        body: body.to_owned(),
        created_at: meta.created_at,
        updated_at: meta.updated_at,
        valid_from,
        valid_until: meta.valid_until,
        decay,
        source,
        subject: meta.subject,
        status,
        verified_at: meta.verified_at,
        verify_hint: meta.verify_hint,
    })
}

impl MemoryStore for FileMemoryStore {
    fn put(&self, draft: MemoryDraft) -> Result<MemoryRecord, MemoryError> {
        draft.validate()?;
        let tags = normalize_tags(&draft.tags);
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let now = SystemTime::now();
        let now_ms = now_millis(now);
        let (id, existing) = match &draft.id {
            Some(id) => {
                let path = self.path(id);
                if !path.exists() {
                    return Err(MemoryError::UnknownId { id: id.clone() });
                }
                // `created_at` is the one field an update may not touch;
                // it lives only in the existing file.
                (id.clone(), Some(read_file(&path)?))
            }
            None => (self.fresh_id(now), None),
        };
        let created_at = existing.as_ref().map_or(now_ms, |e| e.created_at);
        let record = compose(&draft, tags, existing, id, created_at, now_ms);
        write_file(&self.path(&record.id), &record)?;
        Ok(record)
    }

    fn get(&self, id: &str) -> Result<Option<MemoryRecord>, MemoryError> {
        check_id(id)?;
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let path = self.path(id);
        if !path.exists() {
            return Ok(None);
        }
        read_file(&path).map(Some)
    }

    fn search(&self, query: MemoryQuery) -> Result<Vec<MemoryRecord>, MemoryError> {
        Ok(self
            .search_ranked(query)?
            .records
            .into_iter()
            .map(|ranked| ranked.record)
            .collect())
    }

    fn search_ranked(&self, query: MemoryQuery) -> Result<Ranking, MemoryError> {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let mut records = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let path = entry?.path();
            if path.extension().is_none_or(|ext| ext != "md") {
                continue;
            }
            match read_file(&path) {
                Ok(record) => records.push(record),
                // A hand-edited file must not take search down; it is
                // simply invisible until fixed.
                Err(MemoryError::Corrupt { .. }) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(select_ranked(
            records,
            &query,
            now_millis(SystemTime::now()),
            &*self.ranker,
        ))
    }

    fn forget(&self, id: &str) -> Result<bool, MemoryError> {
        check_id(id)?;
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        match fs::remove_file(self.path(id)) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    fn supersede(&self, id: &str, by: &str) -> Result<MemoryRecord, MemoryError> {
        check_id(id)?;
        check_id(by)?;
        self.retire(id, |now_ms, mut record| {
            record.status = Status::Superseded {
                by: by.to_owned(),
                at: now_ms,
            };
            record.updated_at = now_ms;
            record
        })
    }

    fn retract(&self, id: &str, why: &str) -> Result<MemoryRecord, MemoryError> {
        check_id(id)?;
        self.retire(id, |now_ms, mut record| {
            record.status = Status::Retracted {
                why: why.to_owned(),
                at: now_ms,
            };
            record.updated_at = now_ms;
            record
        })
    }

    fn verify(&self, id: &str) -> Result<MemoryRecord, MemoryError> {
        check_id(id)?;
        self.retire(id, |now_ms, mut record| {
            record.verified_at = Some(now_ms);
            record
        })
    }

    fn due_for_review(&self, now: u64) -> Result<Vec<ReviewItem>, MemoryError> {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let mut records = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let path = entry?.path();
            if path.extension().is_none_or(|ext| ext != "md") {
                continue;
            }
            match read_file(&path) {
                Ok(record) => records.push(record),
                Err(MemoryError::Corrupt { .. }) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(crate::review::due_for_review(records, now))
    }
}

impl FileMemoryStore {
    /// Rewrites one record in place through `change`, the shared body of
    /// supersede/retract/verify: read, mutate, write atomically, the
    /// record is never erased, whatever the transition.
    fn retire(
        &self,
        id: &str,
        change: impl FnOnce(u64, MemoryRecord) -> MemoryRecord,
    ) -> Result<MemoryRecord, MemoryError> {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let path = self.path(id);
        if !path.exists() {
            return Err(MemoryError::UnknownId { id: id.to_owned() });
        }
        let now_ms = now_millis(SystemTime::now());
        let record = change(now_ms, read_file(&path)?);
        write_file(&path, &record)?;
        Ok(record)
    }
}

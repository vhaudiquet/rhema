//! [`FileStore`]: the managed layout, one bare-JSON session per file.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rhema_core::Session;
use rhema_session_store::{Meta, SessionId, SessionStore, StoreError, opening_prompt};

use crate::layout::encode_workspace;
use crate::write::write_atomic;

/// A store over one directory of `<id>.json` files, optionally grouped
/// by an encoded workspace.
///
/// The directory is created `0700` and each file `0600` on the save
/// path. A store that has never been saved to lists as empty; a missing
/// directory is not an error.
#[derive(Debug, Clone)]
pub struct FileStore {
    /// The root the directories are private relative to. For a scoped
    /// store this is the shared parent, tightened before the workspace
    /// directory below it.
    base: PathBuf,
    /// The directory the session files live in.
    dir: PathBuf,
}

impl FileStore {
    /// A flat store at `base`: `<base>/<id>.json`. ACP's old layout
    /// and the contract tests' simple shape; new conversations use
    /// [`Self::scoped`].
    pub fn new(base: impl Into<PathBuf>) -> Self {
        let base = base.into();
        Self {
            dir: base.clone(),
            base,
        }
    }

    /// A store at `<base>/<encoded-workspace>`, the TUI's shape.
    pub fn scoped(base: impl Into<PathBuf>, workspace: &Path) -> Self {
        let base = base.into();
        let dir = base.join(encode_workspace(workspace));
        Self { base, dir }
    }

    /// The directory the session files live in.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The file `id` saves to. Validated ids are the only path
    /// construction the store performs.
    pub fn path_for(&self, id: &SessionId) -> PathBuf {
        self.dir.join(format!("{}.json", id.as_str()))
    }

    /// Allocates the next free `<millis:016>-<n:02>` id.
    ///
    /// The fixed widths make lexicographic name order time order. A
    /// scoped store checks every sibling workspace directory too, so
    /// the same id never names two sessions in one all-workspace
    /// listing. The directory is created `0700`; nothing else is
    /// written. Two processes can pick the same name in the same
    /// millisecond, and the second `save` wins.
    pub fn next_id(&self) -> Result<SessionId, StoreError> {
        self.ensure_dir()?;
        let millis = now_millis();
        let mut n = 0u32;
        loop {
            let raw = format!("{millis:016}-{n:02}");
            let id = SessionId::new(raw.clone()).map_err(|_| {
                StoreError::Backend(format!("allocated session id {raw:?} is invalid"))
            })?;
            if !self.taken(&id) {
                return Ok(id);
            }
            n += 1;
        }
    }

    /// Whether `id` names a file in this scope or, for a scoped store,
    /// any sibling workspace directory under the same base.
    fn taken(&self, id: &SessionId) -> bool {
        if self.path_for(id).exists() {
            return true;
        }
        if self.dir == self.base {
            return false;
        }
        let name = format!("{}.json", id.as_str());
        let Ok(entries) = fs::read_dir(&self.base) else {
            return false;
        };
        entries.flatten().any(|entry| {
            let path = entry.path();
            path != self.dir
                && !entry.file_name().to_string_lossy().starts_with('.')
                && path.is_dir()
                && path.join(&name).exists()
        })
    }

    /// Creates and tightens both directories on the save path.
    fn ensure_dir(&self) -> Result<(), StoreError> {
        rhema_config::privacy::private_dir(&self.base).map_err(|source| StoreError::Io {
            path: self.base.clone(),
            source,
        })?;
        if self.dir != self.base {
            rhema_config::privacy::private_dir(&self.dir).map_err(|source| StoreError::Io {
                path: self.dir.clone(),
                source,
            })?;
        }
        Ok(())
    }

    /// Reads and parses one record; the shared body of [`Self::load`].
    ///
    /// The file is read whole and parsed from the slice. serde_json's
    /// streaming reader walks the document a byte at a time and costs
    /// several times the time of its slice reader on the same bytes,
    /// and every resume pays it; the buffer is one allocation the size
    /// of the file, dropped when the parse returns.
    fn read(&self, id: &SessionId) -> Result<Option<Session>, StoreError> {
        let path = self.path_for(id);
        let raw = match fs::read(&path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(source) => return Err(StoreError::Io { path, source }),
        };
        let store = crate::blob::store_for(&path);
        let parsed = rhema_core::blob::with_store(Some(store), || serde_json::from_slice(&raw));
        parsed
            .map(Some)
            .map_err(|source| match source.io_error_kind() {
                Some(kind) => StoreError::Io {
                    path,
                    source: io::Error::new(kind, source.to_string()),
                },
                None => StoreError::Corrupt {
                    id: id.clone(),
                    source,
                },
            })
    }
}

impl SessionStore for FileStore {
    fn load(&self, id: &SessionId) -> Result<Option<Session>, StoreError> {
        let mut session = self.read(id)?;
        if let Some(session) = session.as_mut() {
            // A blob the store lost costs the conversation its pixels,
            // not its resume: the note is what the model and the log
            // read from then on.
            rhema_core::blob::degrade_missing_blobs(session);
        }
        Ok(session)
    }

    fn save(&self, id: &SessionId, session: &Session) -> Result<(), StoreError> {
        self.ensure_dir()?;
        let path = self.path_for(id);
        write_atomic(&path, id.as_str(), session)?;
        // The picker's row for this session is known here: recording it
        // now is what keeps the next listing from parsing the file.
        let mut index = crate::index::read(&self.dir);
        if let Some(entry) = entry_for(&path, session) {
            index.put(id.as_str(), entry);
            crate::index::write(&self.dir, &index);
        }
        Ok(())
    }

    fn delete(&self, id: &SessionId) -> Result<bool, StoreError> {
        let path = self.path_for(id);
        let blobs = crate::blob::DirBlobs::for_session(&path);
        let _ = fs::remove_dir_all(blobs.dir());
        match fs::remove_file(&path) {
            Ok(()) => {
                let mut index = crate::index::read(&self.dir);
                index.remove(id.as_str());
                crate::index::write(&self.dir, &index);
                Ok(true)
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(source) => Err(StoreError::Io {
                path: self.path_for(id),
                source,
            }),
        }
    }

    fn list(&self) -> Result<Vec<Meta>, StoreError> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => {
                return Err(StoreError::Io {
                    path: self.dir.clone(),
                    source,
                });
            }
        };
        let mut out = Vec::new();
        let mut index = crate::index::read(&self.dir);
        let mut fresh = false;
        for entry in entries {
            let Ok(entry) = entry else {
                continue;
            };
            let name = entry.file_name();
            let name = name.to_string_lossy();
            // Dot entries are temp files and anything else that never
            // became a record.
            if name.starts_with('.') {
                continue;
            }
            let Some(stem) = name.strip_suffix(".json") else {
                continue;
            };
            let Ok(id) = SessionId::new(stem) else {
                continue;
            };
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if !metadata.is_file() {
                continue;
            }
            let path = entry.path();
            // A record never vanishes because its clock is unreadable:
            // the id's leading millisecond field is the fallback, and 0
            // the last resort.
            let saved_at = metadata
                .modified()
                .ok()
                .and_then(millis)
                .or_else(|| name_millis(&id))
                .unwrap_or(0);
            // The index answers for a file it saw at this exact size and
            // mtime; anything else is parsed, and the parse is the one
            // chance to compact a session written before blobs existed,
            // so a legacy 679 MB file costs this listing once, not every
            // listing.
            let facts = match index.get(id.as_str(), metadata.len(), saved_at) {
                Some(entry) => entry.clone(),
                None => {
                    let entry = parse_for_listing(&path, saved_at);
                    index.put(id.as_str(), entry.clone());
                    fresh = true;
                    entry
                }
            };
            out.push(Meta {
                id,
                saved_at: facts.saved_at,
                bytes: facts.bytes,
                opening_prompt: facts.prompt,
                cwd: facts.cwd,
                title: facts.title,
            });
        }
        if fresh {
            crate::index::write(&self.dir, &index);
        }
        out.sort_by(|a, b| b.saved_at.cmp(&a.saved_at).then_with(|| a.id.cmp(&b.id)));
        Ok(out)
    }
}

/// The index entry for the file at `path`, just written from `session`.
fn entry_for(path: &Path, session: &Session) -> Option<crate::index::Entry> {
    let metadata = fs::metadata(path).ok()?;
    let (cwd, title) = rhema_session_store::driver_facts(session);
    Some(crate::index::Entry {
        bytes: metadata.len(),
        saved_at: metadata
            .modified()
            .ok()
            .and_then(millis)
            .unwrap_or_else(now_millis),
        prompt: opening_prompt(session),
        cwd,
        title,
    })
}

/// Parses the session at `path` for the facts a listing shows.
///
/// The session's own store is installed, so the parse migrates a legacy
/// file's pixels the same way a resume does; when it did, the compacted
/// form replaces the file, and the returned facts describe the new one.
/// A body that does not parse still lists, with no prompt: the resume
/// reports the corruption.
fn parse_for_listing(path: &Path, fallback_saved_at: u64) -> crate::index::Entry {
    let Some(session) = read_for_listing(path) else {
        let bytes = fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
        return crate::index::Entry {
            bytes,
            saved_at: fallback_saved_at,
            prompt: None,
            cwd: None,
            title: None,
        };
    };
    let (session, moved) = (session.0, session.1);
    let prompt = opening_prompt(&session);
    let (cwd, title) = rhema_session_store::driver_facts(&session);
    if moved {
        let tag = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| "session".to_owned());
        let _ = write_atomic(path, &tag, &session);
        // Compacting a legacy file while listing it is not a message
        // write: keep the date the sidebar already showed.
        if let Ok(file) = fs::OpenOptions::new().write(true).open(path) {
            let _ =
                file.set_modified(UNIX_EPOCH + std::time::Duration::from_millis(fallback_saved_at));
        }
    }
    let metadata = fs::metadata(path).ok();
    let bytes = metadata.as_ref().map(|meta| meta.len()).unwrap_or(0);
    let saved_at = if moved {
        fallback_saved_at
    } else {
        metadata
            .and_then(|meta| meta.modified().ok())
            .and_then(millis)
            .unwrap_or(fallback_saved_at)
    };
    crate::index::Entry {
        bytes,
        saved_at,
        prompt,
        cwd,
        title,
    }
}

/// The session at `path` and whether the parse had to move images out of
/// it.
fn read_for_listing(path: &Path) -> Option<(Session, bool)> {
    let raw = fs::read(path).ok()?;
    let counting = std::sync::Arc::new(crate::blob::Counting::new(crate::blob::store_for(path)));
    let store: std::sync::Arc<dyn rhema_core::BlobStore> = counting.clone();
    let session =
        rhema_core::blob::with_store(Some(store), || serde_json::from_slice::<Session>(&raw).ok())?;
    Some((session, counting.wrote()))
}

/// Milliseconds since the epoch; a clock before it reads as 0.
fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_millis() as u64)
        .unwrap_or(0)
}

/// A system time in milliseconds, `None` when it sits before the epoch.
fn millis(at: SystemTime) -> Option<u64> {
    at.duration_since(UNIX_EPOCH)
        .ok()
        .map(|since| since.as_millis() as u64)
}

/// The millisecond field of an allocated id, `None` for any other
/// shape.
fn name_millis(id: &SessionId) -> Option<u64> {
    let (millis, suffix) = id.as_str().split_once('-')?;
    if millis.len() != 16
        || suffix.len() != 2
        || !millis.bytes().all(|byte| byte.is_ascii_digit())
        || !suffix.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    millis.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhema_core::{Message, Role};
    use rhema_session_store::contract;

    fn session_with(prompt: &str) -> Session {
        Session {
            history: vec![Message::text(Role::User, prompt)],
            ..Session::default()
        }
    }

    fn temp_store() -> (tempfile::TempDir, FileStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = FileStore::new(dir.path().join("sessions"));
        (dir, store)
    }

    #[test]
    fn the_contract_suite_passes() {
        let (_dir, store) = temp_store();
        contract::run_all(&store);
    }

    #[test]
    fn next_id_never_returns_a_taken_name() {
        let (_dir, store) = temp_store();
        let first = store.next_id().unwrap();
        assert!(
            !store.path_for(&first).exists(),
            "allocation writes nothing"
        );
        store.save(&first, &session_with("taken")).unwrap();
        let second = store.next_id().unwrap();
        assert_ne!(first, second);
        assert!(!store.path_for(&second).exists());
    }

    #[test]
    fn a_scoped_id_avoids_a_sibling_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("sessions");
        let one = FileStore::scoped(&base, Path::new("/home/u/one"));
        let two = FileStore::scoped(&base, Path::new("/home/u/two"));
        let id = SessionId::new(format!("{:016}-00", now_millis())).unwrap();
        one.save(&id, &session_with("in one")).unwrap();
        assert!(!two.path_for(&id).exists());
        assert!(
            two.taken(&id),
            "a scoped allocation sees the sibling bucket's id"
        );
    }

    #[test]
    fn listing_orders_by_mtime_newest_first() {
        let (_dir, store) = temp_store();
        let old = store.next_id().unwrap();
        store.save(&old, &session_with("old")).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
        let new = store.next_id().unwrap();
        store.save(&new, &session_with("new")).unwrap();
        let rows = store.list().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, new);
        assert_eq!(rows[1].id, old);
        assert_eq!(rows[0].opening_prompt.as_deref(), Some("new"));
    }

    #[test]
    fn a_leftover_temp_never_lists() {
        let (_dir, store) = temp_store();
        let id = store.next_id().unwrap();
        store.save(&id, &session_with("real")).unwrap();
        fs::write(store.dir().join(".0001793121258253-00.json.4242.tmp"), b"{").unwrap();
        assert_eq!(store.list().unwrap().len(), 1);
    }

    #[test]
    fn a_save_over_a_record_leaves_no_temp() {
        let (_dir, store) = temp_store();
        let id = store.next_id().unwrap();
        store.save(&id, &session_with("first")).unwrap();
        store.save(&id, &session_with("second")).unwrap();
        let leftovers: Vec<_> = fs::read_dir(store.dir())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temp litter: {leftovers:?}");
    }

    #[test]
    fn a_corrupt_file_lists_without_a_prompt_and_fails_to_load() {
        let (_dir, store) = temp_store();
        let id = store.next_id().unwrap();
        store.save(&id, &session_with("prompt")).unwrap();
        fs::write(store.path_for(&id), "{not json").unwrap();

        let rows = store.list().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].opening_prompt, None);
        let err = store.load(&id).unwrap_err();
        assert!(matches!(err, StoreError::Corrupt { .. }), "{err}");
    }

    #[test]
    fn stray_names_are_skipped_and_a_stray_valid_id_lists() {
        let (_dir, store) = temp_store();
        store.ensure_dir().unwrap();
        fs::write(store.dir().join("notes.txt"), b"not a session").unwrap();
        fs::write(store.dir().join("foo.json"), b"{not json").unwrap();
        let rows = store.list().unwrap();
        assert_eq!(rows.len(), 1, "only the valid id lists: {rows:?}");
        assert_eq!(rows[0].id.as_str(), "foo");
        assert!(rows[0].saved_at > 0, "the mtime is the clock");
        assert!(matches!(
            store.load(&SessionId::new("foo").unwrap()),
            Err(StoreError::Corrupt { .. })
        ));
    }

    #[test]
    fn a_hand_written_bare_session_loads_unchanged() {
        let (_dir, store) = temp_store();
        store.ensure_dir().unwrap();
        let session = Session {
            history: vec![Message::text(Role::User, "from the old code")],
            driver_state: serde_json::json!({ "kept": true }),
            cost_usd: 3.5,
            usage_stats: serde_json::json!({ "requests": 1 }),
        };
        let path = store.path_for(&SessionId::new("0001759000000000-00").unwrap());
        fs::write(&path, serde_json::to_string_pretty(&session).unwrap()).unwrap();
        let id = SessionId::new("0001759000000000-00").unwrap();
        assert_eq!(store.load(&id).unwrap(), Some(session));
        let rows = store.list().unwrap();
        assert_eq!(rows.len(), 1);
        assert!(
            rows[0].saved_at > 0,
            "the id's millis field is the fallback"
        );
    }

    #[test]
    #[cfg(unix)]
    fn the_store_lands_private() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, store) = temp_store();
        let id = store.next_id().unwrap();
        store.save(&id, &session_with("prompt")).unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(dir.path().join("sessions").as_path()), 0o700);
        assert_eq!(mode(store.path_for(&id).as_path()), 0o600);
        fs::set_permissions(store.path_for(&id), fs::Permissions::from_mode(0o644)).unwrap();
        store.save(&id, &session_with("again")).unwrap();
        assert_eq!(mode(store.path_for(&id).as_path()), 0o600);
    }

    #[test]
    fn a_scoped_store_tightens_its_base_too() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileStore::scoped(dir.path().join("sessions"), Path::new("/home/u/proj"));
        let id = store.next_id().unwrap();
        store.save(&id, &session_with("scoped")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(dir.path().join("sessions").as_path()), 0o700);
            assert_eq!(mode(store.dir()), 0o700);
        }
        assert!(store.dir().to_string_lossy().contains("%2Fhome%2Fu%2Fproj"));
    }

    #[test]
    fn a_concurrent_reader_never_sees_a_partial_file() {
        let (_dir, store) = temp_store();
        let id = store.next_id().unwrap();
        let mut big = session_with("concurrent");
        big.history = (0..400)
            .map(|n| Message::text(Role::User, format!("message {n}")))
            .collect();
        store.save(&id, &big).unwrap();
        let writer = {
            let store = store.clone();
            let id = id.clone();
            let big = big.clone();
            std::thread::spawn(move || {
                for _ in 0..40 {
                    store.save(&id, &big).unwrap();
                }
            })
        };
        for _ in 0..200 {
            let parsed = store.load(&id).unwrap().expect("the file is always whole");
            assert_eq!(parsed.history.len(), 400);
        }
        writer.join().unwrap();
    }

    #[test]
    fn deleting_a_missing_id_is_false() {
        let (_dir, store) = temp_store();
        let id = SessionId::new("missing").unwrap();
        assert!(!store.delete(&id).unwrap());
        store.save(&id, &session_with("here")).unwrap();
        assert!(store.delete(&id).unwrap());
    }

    #[test]
    fn an_empty_store_lists_empty() {
        let (_dir, store) = temp_store();
        assert!(store.list().unwrap().is_empty());
    }
}

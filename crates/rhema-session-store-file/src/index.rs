//! The picker's cache beside a directory of sessions.
//!
//! `list` answers five facts per session: when it was saved, how big
//! its file is, the opening prompt, and the workspace and title the
//! driver volunteers. Deriving the prompt means
//! parsing the session, and for a conversation that screenshots its
//! work that file is hundreds of megabytes; the picker cannot pay that
//! on every open. The index keeps what the last parse learned, in
//! `.index.json` beside the files.
//!
//! The index is a hint, never the truth: an entry counts only while the
//! file's size and mtime still match what was recorded, so an edited,
//! restored, or replaced session file is parsed again. A missing,
//! unreadable, or stale entry costs one parse, never a wrong row.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// The file name of the index inside a session directory.
pub(crate) const INDEX_FILE: &str = ".index.json";

/// What `list` needs from a parsed session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Entry {
    /// The size of the session file the entry describes.
    pub bytes: u64,
    /// The file's mtime in milliseconds.
    pub saved_at: u64,
    /// The conversation's first prompt, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// The workspace root the driver volunteers, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<std::path::PathBuf>,
    /// The display title the driver volunteers, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// The index of one directory, keyed by session id.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Index {
    #[serde(default)]
    sessions: BTreeMap<String, Entry>,
}

impl Index {
    /// The entry for `id`, when it still describes a file of `bytes`
    /// saved at `saved_at`.
    pub fn get(&self, id: &str, bytes: u64, saved_at: u64) -> Option<&Entry> {
        self.sessions
            .get(id)
            .filter(|entry| entry.bytes == bytes && entry.saved_at == saved_at)
    }

    /// Records `entry` for `id`.
    pub fn put(&mut self, id: &str, entry: Entry) {
        self.sessions.insert(id.to_owned(), entry);
    }

    /// Drops `id`, when the file it named is gone.
    pub fn remove(&mut self, id: &str) {
        self.sessions.remove(id);
    }
}

/// Reads the index at `dir`; a missing or unreadable one is empty, and
/// the listing then parses what it must and writes a fresh one.
pub(crate) fn read(dir: &Path) -> Index {
    fs::read(dir.join(INDEX_FILE))
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default()
}

/// Replaces the index at `dir`, best effort: a cache that cannot be
/// written costs the next listing a parse, nothing more.
pub(crate) fn write(dir: &Path, index: &Index) {
    let Ok(raw) = serde_json::to_vec(index) else {
        return;
    };
    let _ = rhema_config::privacy::private_write_atomic(&dir.join(INDEX_FILE), raw);
}

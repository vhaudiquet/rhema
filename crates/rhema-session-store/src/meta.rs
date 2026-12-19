//! The listing row: metadata only, never the session body.

use std::path::PathBuf;

use rhema_core::Session;

use crate::id::SessionId;

/// One saved session as a picker needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Meta {
    /// The saved record's id.
    pub id: SessionId,
    /// When it was saved, in milliseconds since the Unix epoch (the
    /// file's mtime, or the save clock for SQLite).
    pub saved_at: u64,
    /// The record's byte length.
    pub bytes: u64,
    /// The first non-empty user text, cut to
    /// [`OPENING_PROMPT_WIDTH`](crate::OPENING_PROMPT_WIDTH) characters;
    /// `None` when the record has no user text or its body does not
    /// parse.
    pub opening_prompt: Option<String>,
    /// The workspace root the session runs in, when the driver
    /// volunteers it (see [`driver_facts`]). `None` otherwise: a record
    /// from a driver that does not name its workspace, or written
    /// before the row carried one.
    pub cwd: Option<PathBuf>,
    /// The driver's display title for the session, when the driver
    /// volunteers it (see [`driver_facts`]). `None` otherwise.
    pub title: Option<String>,
}

/// The listing facts a driver may volunteer in its `driver_state`:
/// the workspace root under `"cwd"`, the display title under
/// `"title"`. A driver owns its `driver_state` shape; the store reads
/// these two keys when they are strings and stays out of the way
/// otherwise — missing keys, other JSON types, and other drivers'
/// shapes all answer `(None, None)`.
pub fn driver_facts(session: &Session) -> (Option<PathBuf>, Option<String>) {
    let cwd = session
        .driver_state
        .get("cwd")
        .and_then(|value| value.as_str())
        .map(PathBuf::from);
    let title = session
        .driver_state
        .get("title")
        .and_then(|value| value.as_str())
        .map(str::to_owned);
    (cwd, title)
}

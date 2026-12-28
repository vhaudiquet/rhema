//! The SQLite stores share one file with independent schema stamps.

use std::path::Path;

use rhema_identity::SqliteIdentityStore;
use rhema_rsd::SqliteStore as DispatchStore;
use rhema_session_store_sqlite::SqliteStore as SessionStore;

/// Opens every Rhema SQLite store against one file, in the given order.
fn open_all(path: &Path, sessions_first: bool) {
    if sessions_first {
        SessionStore::open(path).expect("sessions opens");
        DispatchStore::open(path).expect("dispatch opens");
        SqliteIdentityStore::open(path).expect("identity opens");
    } else {
        SqliteIdentityStore::open(path).expect("identity opens");
        DispatchStore::open(path).expect("dispatch opens");
        SessionStore::open(path).expect("sessions opens");
    }
}

#[test]
fn dispatch_identity_and_sessions_share_one_database_in_any_order() {
    for sessions_first in [false, true] {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("claw.db");
        open_all(&path, sessions_first);
        // Every store reads its own per-store stamp on the next boot; the
        // file-wide user_version left by one of them must not block another.
        open_all(&path, sessions_first);
    }
}

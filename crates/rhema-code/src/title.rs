//! Session title generation — re-exported from `rhema-title`.
//!
//! The implementation lives in `rhema-title` so both the TUI and the
//! ACP server share the same code path.

pub use rhema_title::generate_and_store_title;

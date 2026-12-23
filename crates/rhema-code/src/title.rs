//! Session title generation — re-exported from `rhema-title-generator`.
//!
//! The implementation lives in `rhema-title-generator` so both the TUI and the
//! ACP server share the same code path.

pub use rhema_title_generator::generate_and_store_title;

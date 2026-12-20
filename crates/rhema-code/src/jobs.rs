//! The session's background-job view, shared with the other frontends.
//!
//! The monitor and its finish feed live in `rhema-runtime-kit`; this
//! module keeps the TUI's existing import path without owning a second
//! implementation.

pub use rhema_runtime_kit::jobs::*;

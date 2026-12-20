//! Mounted-sandbox jobs and vision state, shared with other frontends.

use rhema_sandbox::kit::SharedRoot;

pub(crate) use rhema_runtime_kit::shared::{Wirings, runtime_session_key};

/// Provisions the session's state and reports failures through the
/// TUI's notice feed rather than stderr.
pub(crate) fn wire(root: &SharedRoot, key: &str, jobs_tag: &str) -> Wirings {
    rhema_runtime_kit::shared::wire_with(root, key, jobs_tag, crate::notices::warn)
}

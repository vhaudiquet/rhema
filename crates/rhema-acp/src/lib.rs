//! rhema-acp, the Agent Client Protocol adapter: rhema's host agent
//! as an ACP agent subprocess.
//!
//! ACP (agentclientprotocol.com) is to coding agents what LSP is to
//! language servers: one JSON-RPC protocol, spoken over stdio, between
//! an editor (the *client*) and an agent subprocess. Serving it makes
//! rhema a first-class agent in every ACP client, Zed, JetBrains,
//! Neovim's CodeCompanion, Emacs agent-shell, the VS Code extensions,
//! without a plugin per editor.
//!
//! The adapter is a *frontend*, the third consumer of
//! [`HostAgent`](rhema_host_agent::HostAgent) after the TUI and
//! the headless one-shot: sessions carry the model choice and workspace
//! (`session/new`'s `cwd`), a prompt is one [`turn`](rhema_host_agent::HostAgent::turn),
//! engine events stream to the client as `session/update` notifications,
//! the approval seam is answered by `session/request_permission`, and a
//! turn drop repairs dangling tool calls, every seam the TUI already
//! exercises, none of them new. The session's spending is reported
//! too: context window, cost, and per-turn token totals.
//!
//! Layout:
//! - `serve`: the agent surface: handlers, session slots, `serve()`
//! - [`backend`]: provider/model resolution from stored config + flags
//! - `sink`: engine events to `session/update`, and the session's
//!   usage meter (crate-private)
//! - `approval`: `Approval` to `session/request_permission`
//!   (crate-private)
//!
//! Wire discipline: stdin/stdout carry only ACP frames (the SDK owns
//! them); everything rhema has to say goes to stderr. The SDK speaks
//! protocol v1, the stable baseline every current client implements.

#![forbid(unsafe_code)]

pub mod backend;
pub mod serve;

mod approval;
mod sink;

pub use serve::{AcpOptions, serve, serve_over};
/// The protocol v2 serve path, behind the `v2` feature: `serve_v2`
/// blocks over stdio, `serve_v2_over` awaits one transport, the seam
/// an in-memory test client drives.
#[cfg(feature = "v2")]
pub use serve::{serve_v2, serve_v2_over};

/// The pagination the `session/list` handler runs, exposed for the
/// protocol tests: same behavior, page size in hand. Test-only; the
/// shape is nothing a client depends on.
#[cfg(feature = "mock")]
#[doc(hidden)]
pub mod test_support {
    use rhema_session_store::Meta;
    use std::path::Path;

    /// The handler's pagination at its real page size.
    pub fn paginate(
        rows: Vec<Meta>,
        cwd: Option<&Path>,
        cursor: Option<&str>,
    ) -> (Vec<Meta>, Option<String>) {
        crate::serve::paginate(rows, cwd, cursor, crate::serve::LIST_PAGE)
    }

    /// The handler's pagination at a test-sized page.
    pub fn paginate_rows_capped(
        rows: Vec<Meta>,
        cwd: Option<&Path>,
        cursor: Option<&str>,
        page: usize,
    ) -> (Vec<Meta>, Option<String>) {
        crate::serve::paginate(rows, cwd, cursor, page)
    }
}

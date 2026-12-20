//! The `search` macro: how a query becomes ranked web results the
//! model reads as shell output.
//!
//! There is no native tool for this, search results are text like any
//! other shell output, so the surface is a bash function the model
//! calls directly:
//!
//! ```sh
//! search "rust async book"
//! search -n 5 --news "rust 1.90 release"
//! ```
//!
//! [`SHELL_BODY`] is the whole function, written into the session's
//! init file. It posts the argv to the session's host endpoint, which
//! runs the profile's provider chain in the host process and returns
//! the markdown. No helper binary and no key ride the shell: the
//! endpoint's socket and token are the only settings it sees, and
//! `env` in it is printable.
//!
//! A backend with no route to the host, such as HTTP today, wires
//! nothing.

use std::collections::BTreeMap;
use std::sync::Arc;

/// The bash function's name, and the model's whole interface. A rename
/// is this constant plus the prompt section and the spec text.
pub const NAME: &str = "search";

/// The exit code for a query the chain refused to serve as typed: no
/// query, an unknown flag. The host endpoint returns it; the model
/// reads the usage text on stderr.
pub const EXIT_USAGE: i32 = 2;

/// The system-prompt section a wired frontend renders: the macro's
/// whole documentation, as [`include_str!`] of the file beside this
/// module, the same crate-root data file the system template ships
/// as. No trailing newline: the template interpolates the bytes
/// verbatim.
pub const PROMPT_SECTION: &str = include_str!("../SYSTEM_SEARCH.md");

/// The `search` function a host endpoint session installs. The
/// function sends its argv to the host over the session's Unix
/// socket; the provider keys stay on the host.
pub const SHELL_BODY: &str = r#"if [ -z "${RHEMA_CAP_SOCKET:-}" ] || [ -z "${RHEMA_CAP_TOKEN:-}" ]; then
  printf '%s\n' "search is not available in this session" >&2
  return 4
fi
if ! command -v curl >/dev/null 2>&1; then
  printf '%s\n' "search: curl is required in this shell" >&2
  return 4
fi
if ! command -v jq >/dev/null 2>&1; then
  printf '%s\n' "search: jq is required in this shell" >&2
  return 4
fi
local __rhema_body __rhema_reply __rhema_code
__rhema_body=$(jq -cn --args '{argv:$ARGS.positional}' -- "$@") || {
  printf '%s\n' "search: could not encode the request" >&2
  return 2
}
local __rhema_try=0
while ! __rhema_reply=$(curl -sS --unix-socket "$RHEMA_CAP_SOCKET" \
    -H "Authorization: Bearer $RHEMA_CAP_TOKEN" \
    -H 'Content-Type: application/json' \
    -X POST --data-binary "$__rhema_body" \
    http://localhost/v1/search 2>/dev/null); do
  __rhema_try=$((__rhema_try + 1))
  if [ "$__rhema_try" -ge 20 ]; then
    printf '%s\n' "search: the host endpoint is unreachable" >&2
    return 4
  fi
  sleep 0.1
done
__rhema_code=$(printf '%s' "$__rhema_reply" | jq -r '.code // 1' 2>/dev/null) || __rhema_code=1
printf '%s' "$__rhema_reply" | jq -j '.stdout // ""' 2>/dev/null
printf '%s' "$__rhema_reply" | jq -j '.stderr // ""' 2>/dev/null >&2
return "$__rhema_code"
"#;

/// The shell function definition for the runtime kit.
pub fn shell() -> crate::runtime::Shell {
    crate::runtime::Shell::new(NAME, SHELL_BODY).expect("the search macro is valid shell")
}

/// One process's wiring: the env map a frontend layers over
/// `HostAgentConfig::shell_env`, the prompt section to render, and the
/// endpoint owner kept alive beside it. The endpoint is a socket
/// listener; dropping the last wiring closes it.
pub struct Wiring {
    /// The env map: the session endpoint's socket and token.
    pub shell_env: BTreeMap<String, String>,
    /// The prompt's `websearch` section text, verbatim.
    pub section: &'static str,
    /// The endpoint owner, held for the wiring's life.
    pub keepalive: Option<Arc<dyn std::any::Any + Send + Sync>>,
}

/// The host-endpoint provision: the env map the frontend built, and
/// the endpoint's owner kept alive beside it. No helper binary, no
/// profile name, and no key rides the shell.
pub fn provision_host_call(
    shell_env: BTreeMap<String, String>,
    keepalive: Arc<dyn std::any::Any + Send + Sync>,
) -> Wiring {
    Wiring {
        shell_env,
        section: PROMPT_SECTION,
        keepalive: Some(keepalive),
    }
}

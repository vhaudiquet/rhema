//! The `decide` macro: how the model asks a decision model from the
//! shell.
//!
//! A decision model (TypeSafe's Jev, Cloudflare's Clef, or one
//! OpenRouter routes to) answers typed questions with probabilities
//! and generates no text, so the answers are shell data like any
//! other command's output, and the surface is a bash function the
//! model calls directly:
//!
//! ```sh
//! decide noul "the order never arrived" "Does the customer want a person?"
//! decide choice "the order never arrived" "Which team" billing=Payments shipping=Delivery
//! decide <<'JSON'
//! { "state": "…", "questions": { "urgent": { "type": "noul", "instructions": "…" } } }
//! JSON
//! ```
//!
//! [`SHELL_BODY`] is the whole function, written into the session's
//! init file. It posts the argv and any stdin to the session's host
//! endpoint, which resolves the profile's decision instance in the
//! host process and returns the answers. No helper binary, no profile
//! name, and no key ride the shell.
//!
//! A backend with no route to the host, such as HTTP today, wires
//! nothing.

use std::collections::BTreeMap;
use std::sync::Arc;

/// The bash function's name, and the model's whole interface. A rename
/// is this constant plus the prompt section and the spec text.
pub const NAME: &str = "decide";

/// The exit code for a request the host endpoint cannot serve as
/// typed: no verb, an unknown flag, a shorthand missing its words,
/// JSON that is not a request. The model reads the usage text on
/// stderr.
pub const EXIT_USAGE: i32 = 2;
/// The exit code for a request refused as invalid: the seam's own
/// validation or a vendor's 400. Distinct from a provider
/// failure, because the fix is in the request, not in a retry.
pub const EXIT_INVALID: i32 = 3;

/// The system-prompt section a wired frontend renders: the macro's
/// whole documentation, as [`include_str!`] of the file beside this
/// module, the same crate-root data file the system template ships
/// as. No trailing newline: the template interpolates the bytes
/// verbatim.
pub const PROMPT_SECTION: &str = include_str!("../SYSTEM_DECISION.md");

/// The `decide` function a host endpoint session installs. The
/// function sends its argv and stdin to the host over the session's
/// Unix socket; the provider key stays on the host.
pub const SHELL_BODY: &str = r#"if [ -z "${RHEMA_CAP_SOCKET:-}" ] || [ -z "${RHEMA_CAP_TOKEN:-}" ]; then
  printf '%s\n' "decide is not available in this session" >&2
  return 4
fi
if ! command -v curl >/dev/null 2>&1; then
  printf '%s\n' "decide: curl is required in this shell" >&2
  return 4
fi
if ! command -v jq >/dev/null 2>&1; then
  printf '%s\n' "decide: jq is required in this shell" >&2
  return 4
fi
local __rhema_stdin= __rhema_file=0 __rhema_word=0 __rhema_body __rhema_reply __rhema_code
local -a __rhema_argv=()
while [ "$#" -gt 0 ]; do
  case "$1" in
    -f|--file)
      shift
      if [ "$#" -eq 0 ]; then
        printf '%s\n' "decide: -f needs a path" >&2
        return 2
      fi
      if ! __rhema_stdin=$(cat -- "$1" 2>/dev/null); then
        printf '%s\n' "decide: cannot read $1" >&2
        return 2
      fi
      __rhema_file=1
      ;;
    -*) __rhema_argv+=("$1") ;;
    *)  __rhema_argv+=("$1"); __rhema_word=1 ;;
  esac
  shift
done
if [ "$__rhema_file" -eq 1 ] && [ "$__rhema_word" -eq 1 ]; then
  printf '%s\n' "decide: -f names the whole request; no words beside it" >&2
  return 2
fi
if [ "${#__rhema_argv[@]}" -eq 0 ]; then
  if ! __rhema_stdin=$(cat); then
    printf '%s\n' "decide: reading stdin failed" >&2
    return 2
  fi
fi
__rhema_body=$(jq -cn --arg stdin "$__rhema_stdin" --args '{argv:$ARGS.positional,stdin:$stdin}' -- "${__rhema_argv[@]}") || {
  printf '%s\n' "decide: could not encode the request" >&2
  return 2
}
local __rhema_try=0
while ! __rhema_reply=$(curl -sS --unix-socket "$RHEMA_CAP_SOCKET" \
    -H "Authorization: Bearer $RHEMA_CAP_TOKEN" \
    -H 'Content-Type: application/json' \
    -X POST --data-binary "$__rhema_body" \
    http://localhost/v1/decide 2>/dev/null); do
  __rhema_try=$((__rhema_try + 1))
  if [ "$__rhema_try" -ge 20 ]; then
    printf '%s\n' "decide: the host endpoint is unreachable" >&2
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
    crate::runtime::Shell::new(NAME, SHELL_BODY).expect("the decide macro is valid shell")
}

/// One process's wiring: the env map a frontend layers over
/// `HostAgentConfig::shell_env`, the prompt section to render, and the
/// endpoint owner kept alive beside it. The endpoint is a socket
/// listener; dropping the last wiring closes it.
pub struct Wiring {
    /// The env map: the session endpoint's socket and token.
    pub shell_env: BTreeMap<String, String>,
    /// The prompt's `decision` section text, verbatim.
    pub section: &'static str,
    /// The endpoint owner, held for the wiring's life.
    pub keepalive: Option<Arc<dyn std::any::Any + Send + Sync>>,
}

/// The host-endpoint provision: the env map the frontend built, and
/// the endpoint's owner kept alive beside it. No helper binary, no
/// profile name, and no instance or key rides the shell.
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

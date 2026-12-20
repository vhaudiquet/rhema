//! Session wiring for shell macros whose providers run in the host.
//!
//! A frontend supplies its profile and the route from its sandbox to
//! the host. This crate resolves the search chain and decision
//! instance, owns one authenticated endpoint per session, and returns
//! the bash kits and prompt sections both frontends install.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use rhema_bash::cap::Endpoint;
use rhema_bash::placement::Registry;
use rhema_bash::runtime::{Feature, Kit, Needs};
use rhema_config::Profile;
use rhema_config::secrets::SecretStore;
use rhema_sandbox::Sandbox;
use rhema_sandbox::kit::SharedRoot;

/// The search operation's endpoint path.
pub const SEARCH_PATH: &str = "/v1/search";
/// The decision operation's endpoint path.
pub const DECISION_PATH: &str = "/v1/decide";

/// The route from a session's shell to its host endpoint.
#[derive(Clone)]
pub enum Route {
    /// The shell runs on the host. A private temporary socket serves it.
    Local,
    /// The backend mounts one root at paths known on both sides.
    Shared(SharedRoot),
    /// The backend can forward a remote socket to the host.
    Forward(Arc<dyn Sandbox>),
    /// The backend has no route to the host, so host calls stay off.
    Unavailable,
}

/// The host-backed kits one session resolved.
#[derive(Default)]
pub struct SessionWiring {
    /// The search macro, when the profile resolved a provider chain.
    pub search: Option<Arc<rhema_bash::websearch::Wiring>>,
    /// The decision macro, when the profile resolved an instance.
    pub decision: Option<Arc<rhema_bash::decision::Wiring>>,
}

impl SessionWiring {
    /// The runtime kits a frontend adds to its session's shared init file.
    pub fn kits(&self) -> Vec<Kit> {
        let mut kits = Vec::new();
        if let Some(wiring) = &self.search {
            kits.push(
                Kit::new(Feature::Search, Vec::new(), Needs::HOST_CALL)
                    .with_shell(rhema_bash::websearch::shell())
                    .with_vars(wiring.shell_env.clone()),
            );
        }
        if let Some(wiring) = &self.decision {
            kits.push(
                Kit::new(Feature::Decision, Vec::new(), Needs::HOST_CALL)
                    .with_shell(rhema_bash::decision::shell())
                    .with_vars(wiring.shell_env.clone()),
            );
        }
        kits
    }

    /// Keeps the session endpoint alive until `registry` drops.
    ///
    /// Call this before discarding the wiring. The kits carry only
    /// environment values and cannot keep the listener alive themselves.
    pub fn keep(&self, registry: &Registry) {
        if let Some(wiring) = &self.search {
            registry.keep(wiring.clone());
        }
        if let Some(wiring) = &self.decision {
            registry.keep(wiring.clone());
        }
    }

    /// Whether neither host-backed macro resolved.
    pub fn is_empty(&self) -> bool {
        self.search.is_none() && self.decision.is_none()
    }
}

/// Resolves and wires one session's host-backed shell macros.
///
/// The endpoint is shared by search and decision and reused when a
/// frontend rebuilds an agent for the same session key. Provider keys
/// stay in the handlers. Shells receive only the socket and bearer token.
pub fn wire(
    session_key: &str,
    profile: &Profile,
    secrets: Option<&dyn SecretStore>,
    route: Route,
) -> SessionWiring {
    let chain = rhema_websearch_registry::assemble_chain(Some(profile), secrets);
    let decision = rhema_decision_registry::selection(Some(profile), secrets);
    if chain.is_none() && decision.is_none() {
        return SessionWiring::default();
    }
    let Some(endpoint) = session_endpoint(session_key, route) else {
        return SessionWiring::default();
    };
    let mut wiring = SessionWiring::default();
    if let Some(chain) = chain {
        endpoint
            .endpoint
            .handle(SEARCH_PATH, rhema_websearch_registry::host::handler(chain));
        wiring.search = Some(Arc::new(rhema_bash::websearch::provision_host_call(
            endpoint.endpoint.env(),
            endpoint.clone(),
        )));
    }
    if let Some((instance, key)) = decision {
        endpoint.endpoint.handle(
            DECISION_PATH,
            rhema_decision_registry::host::handler(instance, key),
        );
        wiring.decision = Some(Arc::new(rhema_bash::decision::provision_host_call(
            endpoint.endpoint.env(),
            endpoint.clone(),
        )));
    }
    wiring
}

struct SessionEndpoint {
    endpoint: Endpoint,
    _local: Option<tempfile::TempDir>,
}

static ENDPOINTS: OnceLock<Mutex<BTreeMap<String, Weak<SessionEndpoint>>>> = OnceLock::new();
static NOTICED: OnceLock<Mutex<std::collections::BTreeSet<String>>> = OnceLock::new();

fn registry() -> &'static Mutex<BTreeMap<String, Weak<SessionEndpoint>>> {
    ENDPOINTS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn notice(session: &str, message: &str) {
    let mut seen = NOTICED
        .get_or_init(|| Mutex::new(std::collections::BTreeSet::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if seen.insert(session.to_owned()) {
        eprintln!("warning: {message}");
    }
}

fn session_endpoint(session_key: &str, route: Route) -> Option<Arc<SessionEndpoint>> {
    let mut registry = registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(endpoint) = registry.get(session_key).and_then(Weak::upgrade) {
        return Some(endpoint);
    }

    let runtime_key = runtime_session_key(session_key);
    let (host_socket, shell_socket, local, forward) = match route {
        Route::Local => {
            let (host, shell, local) = local_endpoint(session_key)?;
            (host, shell, local, None)
        }
        Route::Shared(shared) => {
            let dir = shared.session_dir(&runtime_key);
            if let Err(err) = std::fs::create_dir_all(&dir) {
                notice(
                    session_key,
                    &format!("search and decide are off: the cap directory: {err}"),
                );
                return None;
            }
            let host = dir.join("cap.sock");
            let shell = Path::new(&shared.sandbox)
                .join("sessions")
                .join(&runtime_key)
                .join("cap.sock")
                .to_string_lossy()
                .into_owned();
            (host, shell, None, None)
        }
        Route::Forward(sandbox) => {
            let (host, _, local) = local_endpoint(session_key)?;
            let remote = remote_socket(&runtime_key);
            (host, remote.clone(), local, Some((sandbox, remote)))
        }
        Route::Unavailable => {
            notice(
                session_key,
                "search and decide are off: this sandbox has no forward path to the host",
            );
            return None;
        }
    };

    let endpoint = match Endpoint::bind(&host_socket, shell_socket) {
        Ok(endpoint) => endpoint,
        Err(err) => {
            notice(
                session_key,
                &format!("search and decide are off: the host endpoint: {err}"),
            );
            return None;
        }
    };
    endpoint.handle(SEARCH_PATH, unavailable("search"));
    endpoint.handle(DECISION_PATH, unavailable("decide"));
    let endpoint = Arc::new(SessionEndpoint {
        endpoint,
        _local: local,
    });

    if let Some((sandbox, remote)) = forward {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            notice(
                session_key,
                "search and decide are off: no async runtime to establish the sandbox forward",
            );
            return None;
        };
        let task_host = host_socket.clone();
        let task_session = session_key.to_owned();
        runtime.spawn(async move {
            if let Err(err) = sandbox.forward_host_call(&remote, &task_host).await {
                notice(
                    &task_session,
                    &format!(
                        "search and decide are off: the sandbox could not forward the host endpoint: {err}"
                    ),
                );
            }
        });
    }

    registry.insert(session_key.to_owned(), Arc::downgrade(&endpoint));
    Some(endpoint)
}

fn local_endpoint(session_key: &str) -> Option<(PathBuf, String, Option<tempfile::TempDir>)> {
    let dir = match tempfile::tempdir() {
        Ok(dir) => dir,
        Err(err) => {
            notice(
                session_key,
                &format!("search and decide are off: the cap temp dir: {err}"),
            );
            return None;
        }
    };
    let socket = dir.path().join("cap.sock");
    let shell = socket.to_string_lossy().into_owned();
    Some((socket, shell, Some(dir)))
}

fn unavailable(name: &'static str) -> rhema_bash::cap::Handler {
    Arc::new(move |_| rhema_bash::cap::Reply {
        code: 4,
        stdout: String::new(),
        stderr: format!("{name} is not available in this session\n"),
    })
}

/// The session's runtime key: a filesystem-safe session name plus the
/// process id, so two live processes never share a state tree.
pub fn runtime_session_key(session_key: &str) -> String {
    let clean: String = session_key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(96)
        .collect();
    format!("{clean}-{}", std::process::id())
}

/// The remote socket path for a forwarded session. Short enough for
/// the kernel's 108-byte Unix-socket limit.
fn remote_socket(runtime_key: &str) -> String {
    let short: String = runtime_key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(72)
        .collect();
    format!("/tmp/rhema-cap-{short}.sock")
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use rhema_config::{DecisionInstance, DecisionSettings, WebSearchInstance};
    use std::io::{Read as _, Write as _};
    use std::os::unix::net::UnixListener;

    fn profile() -> Profile {
        let mut profile = Profile {
            decision: Some(DecisionSettings {
                instances: BTreeMap::from([(
                    "local".to_owned(),
                    DecisionInstance {
                        provider: "jev".into(),
                        api_key: Some("decision-literal-key".into()),
                        model: Some("m".into()),
                        base_url: Some("http://box".into()),
                        ..DecisionInstance::default()
                    },
                )]),
                ..DecisionSettings::default()
            }),
            ..Profile::default()
        };
        profile.websearch.insert(
            "brave-main".into(),
            WebSearchInstance {
                provider: "brave".into(),
                api_key: Some("search-literal-key".into()),
                secret_ref: None,
                base_url: None,
            },
        );
        profile.websearch_order = vec!["brave-main".into()];
        profile
    }

    #[test]
    fn local_search_and_decision_share_one_endpoint() {
        let wiring = wire("host-calls-local", &profile(), None, Route::Local);
        let search = wiring.search.as_ref().expect("search wires");
        let decision = wiring.decision.as_ref().expect("decision wires");
        assert_eq!(search.shell_env, decision.shell_env);
        assert_eq!(
            search.shell_env.get("RHEMA_CAP_TOKEN").map(String::len),
            Some(64)
        );
        assert_eq!(wiring.kits().len(), 2);
        assert!(
            search
                .shell_env
                .values()
                .all(|value| !value.contains("literal-key"))
        );
    }

    #[test]
    fn no_providers_and_each_off_switch_close_their_own_wiring() {
        assert!(
            wire(
                "host-calls-no-providers",
                &Profile::default(),
                None,
                Route::Local,
            )
            .is_empty()
        );

        let mut search_off = profile();
        search_off.websearch_enabled = Some(false);
        let wiring = wire("host-calls-search-off", &search_off, None, Route::Local);
        assert!(wiring.search.is_none());
        assert!(wiring.decision.is_some());

        let mut decision_off = profile();
        decision_off.decision_enabled = Some(false);
        let wiring = wire("host-calls-decision-off", &decision_off, None, Route::Local);
        assert!(wiring.search.is_some());
        assert!(wiring.decision.is_none());

        let mut disabled = profile();
        disabled.websearch_enabled = Some(false);
        disabled.decision_enabled = Some(false);
        assert!(
            wire("host-calls-disabled", &disabled, None, Route::Local).is_empty(),
            "the off switches close both environment and profile tiers"
        );
    }

    #[test]
    fn a_shared_route_uses_the_sandbox_path_and_never_the_key() {
        let dir = tempfile::tempdir().unwrap();
        let shared = SharedRoot {
            host: dir.path().join("host"),
            sandbox: "/sandbox".into(),
        };
        let wiring = wire(
            "host-calls-shared",
            &profile(),
            None,
            Route::Shared(shared.clone()),
        );
        let search = wiring.search.as_ref().expect("search wires");
        let socket = search.shell_env.get("RHEMA_CAP_SOCKET").unwrap();
        assert!(socket.starts_with("/sandbox/sessions/"), "{socket}");
        assert!(socket.ends_with("/cap.sock"), "{socket}");
        let host = shared
            .session_dir(&runtime_session_key("host-calls-shared"))
            .join("cap.sock");
        assert!(host.exists(), "the host bound {}", host.display());
        assert!(
            search
                .shell_env
                .values()
                .all(|value| !value.contains("literal-key"))
        );
    }

    #[test]
    fn an_unavailable_route_wires_nothing() {
        assert!(
            wire(
                "host-calls-unavailable",
                &profile(),
                None,
                Route::Unavailable
            )
            .is_empty()
        );
    }

    #[test]
    fn the_search_shell_body_reaches_the_shared_endpoint() {
        let endpoint = session_endpoint("host-calls-search-shell", Route::Local).unwrap();
        let winner = rhema_websearch::mock::MockSearchProvider::new("brave").shared();
        winner.push_ok(vec![rhema_websearch::SearchResult::new(
            "T",
            "https://x",
            "snippet",
        )]);
        let mut chain = rhema_websearch::Chain::new();
        chain.push("brave-main", winner);
        endpoint.endpoint.handle(
            SEARCH_PATH,
            rhema_websearch_registry::host::handler(Arc::new(chain)),
        );
        let dir = tempfile::tempdir().unwrap();
        let init = dir.path().join("init.bash");
        std::fs::write(&init, rhema_bash::websearch::shell().line()).unwrap();
        let output = std::process::Command::new("bash")
            .args([
                "--noprofile",
                "--norc",
                "-c",
                &format!("source {} && search rust", init.display()),
            ])
            .envs(endpoint.endpoint.env())
            .output()
            .expect("bash runs");
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("https://x"),
            "stdout: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }

    #[test]
    fn the_decide_shell_body_sends_argv_and_reads_the_answer() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("cap.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            loop {
                let read = stream.read(&mut chunk).unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..read]);
                if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                    let header = String::from_utf8_lossy(&request[..end]).into_owned();
                    let length = header
                        .lines()
                        .find_map(|line| line.strip_prefix("Content-Length: "))
                        .and_then(|value| value.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if request.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            let text = String::from_utf8_lossy(&request);
            assert!(text.contains(r#""argv":["noul","state","q"]"#), "{text}");
            let body = r#"{"code":0,"stdout":"noul: 0.90 yes\n","stderr":""}"#;
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(reply.as_bytes()).unwrap();
        });
        let init = dir.path().join("init.bash");
        std::fs::write(&init, rhema_bash::decision::shell().line()).unwrap();
        let output = std::process::Command::new("bash")
            .args([
                "--noprofile",
                "--norc",
                "-c",
                &format!("source {} && decide noul state q", init.display()),
            ])
            .env("RHEMA_CAP_SOCKET", &socket)
            .env("RHEMA_CAP_TOKEN", "t")
            .output()
            .expect("bash runs");
        server.join().unwrap();
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout), "noul: 0.90 yes\n");
    }
}

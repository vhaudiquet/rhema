//! The `search` macro's host end: the session wiring and the request
//! the shell posts to it.
//!
//! The agent's shell calls the session's `search` function, which posts
//! the argv to the host endpoint in [`crate::cap`]. The host parses it,
//! runs the profile's chain, and returns the rendered markdown. One
//! parser, one chain, one renderer, so no two transports can drift.
//!
//! A profile with no providers wires nothing, no function and no
//! prompt section (`specs/rhema-websearch.md` §8). The host resolves
//! the profile's chain once, at session setup, and keeps it in this
//! process. The shell sees the session socket and its token, never a
//! provider key.

#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::sync::Arc;

use rhema_config::Profile;
use rhema_config::secrets::SecretStore;

/// The usage text the host endpoint returns on stderr, and the model reads, on
/// a query it cannot serve as typed.
const USAGE: &str = "search: web search through this session's providers

    search \"query text\"          general index
    search -n 5 \"query\"          cap the results (default 8, max 20)
    search --news \"query\"        the news index

    exit 0: results printed      exit 1: every provider failed
    exit 2: bad usage            exit 4: not wired in this shell";

/// Wires the session's search macro: the profile's chain is resolved
/// here, in the host process, and the shell only gets the session
/// endpoint's socket and token. `None` when the profile has no chain
/// or the backend has no route to the host endpoint.
pub(crate) fn wire_for_session(
    session_key: &str,
    profile: &Profile,
    secrets: Option<&dyn SecretStore>,
    sandboxed: Option<&crate::sandbox::Sandboxed>,
    _bash_env: Option<OsString>,
) -> Option<Arc<rhema_bash::websearch::Wiring>> {
    let chain = rhema_websearch_registry::assemble_chain(Some(profile), secrets)?;
    let endpoint = crate::cap::wire(session_key, sandboxed, crate::cap::Block::Search(chain))?;
    let wiring = rhema_bash::websearch::provision_host_call(endpoint.env(), endpoint);
    Some(Arc::new(wiring))
}

/// One parsed invocation: the query text and the two flags. `parse`
/// is the whole argv contract, so it is testable without a process or
/// a secret store.
#[derive(Clone)]
pub(crate) struct Invocation {
    /// The query text, the flags-free remainder joined with spaces.
    pub query: rhema_websearch::SearchQuery,
}

/// Parses the request's argv. A usage error
/// is [`rhema_bash::websearch::EXIT_USAGE`]; the caller prints
/// [`USAGE`].
pub(crate) fn parse(args: &[OsString]) -> Result<Invocation, ()> {
    let mut news = false;
    let mut count: Option<u8> = None;
    let mut words: Vec<String> = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.to_string_lossy().as_ref() {
            "--news" => news = true,
            "-n" => {
                let Some(value) = iter.next() else {
                    return Err(());
                };
                // Parse wide, then clamp: `-n 300` asks for more than
                // the seam allows, which the query clamps to 20, not
                // a usage error.
                let Ok(parsed) = value.to_string_lossy().parse::<u32>() else {
                    return Err(());
                };
                count = Some(u8::try_from(parsed).unwrap_or(u8::MAX));
            }
            other if other.starts_with('-') => return Err(()),
            other => words.push(other.to_owned()),
        }
    }
    let text = words.join(" ");
    if text.trim().is_empty() {
        return Err(());
    }
    let mut query = rhema_websearch::SearchQuery::new(text);
    if let Some(count) = count {
        query = query.with_max_results(count);
    }
    Ok(Invocation {
        query: query.with_news(news),
    })
}

/// One invocation's whole answer before it reaches a stream. The host
/// endpoint serializes it.
// Only the Unix host endpoint reads it; the stub has no request to
// answer, so the fields go unread there.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) struct Outcome {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Runs one invocation against the chain the host resolved at wiring
/// time.
pub(crate) fn run_outcome(invocation: &Invocation, chain: &rhema_websearch::Chain) -> Outcome {
    let invocation = invocation.clone();
    let chain = chain.clone();
    let outcome = std::thread::scope(|scope| {
        scope
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a current-thread runtime cannot fail to build");
                runtime.block_on(chain.search(&invocation.query))
            })
            .join()
            .expect("the search thread carries no panic of its own")
    });
    match outcome {
        Ok(outcome) => Outcome {
            code: 0,
            stdout: format!("{}\n", rhema_websearch::render(&outcome)),
            stderr: String::new(),
        },
        Err(err) => Outcome {
            code: 1,
            stdout: String::new(),
            stderr: format!("search: {err}\n"),
        },
    }
}

/// Parses and runs one host endpoint request: the argv the shell
/// sent, against the chain the host resolved at wiring time.
// Only the Unix host endpoint calls this; the stub has no request
// to run.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn execute_argv(argv: &[String], chain: &rhema_websearch::Chain) -> Outcome {
    let args: Vec<OsString> = argv.iter().map(OsString::from).collect();
    match parse(&args) {
        Ok(invocation) => run_outcome(&invocation, chain),
        Err(()) => Outcome {
            code: rhema_bash::websearch::EXIT_USAGE,
            stdout: String::new(),
            stderr: format!("{USAGE}\n"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhema_websearch::mock::MockSearchProvider;

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn the_query_is_the_flag_free_remainder() {
        let invocation = parse(&os(&["rust", "async", "book"])).unwrap();
        assert_eq!(invocation.query.text, "rust async book");
        assert_eq!(
            invocation.query.max_results,
            rhema_websearch::query::DEFAULT_MAX_RESULTS
        );
        assert!(!invocation.query.news);
    }

    #[test]
    fn the_flags_are_count_and_news() {
        let invocation = parse(&os(&["-n", "5", "--news", "rust", "release"])).unwrap();
        assert_eq!(invocation.query.max_results, 5);
        assert!(invocation.query.news);
        assert_eq!(invocation.query.text, "rust release");
    }

    #[test]
    fn a_lone_or_bad_count_is_usage() {
        assert!(parse(&os(&["-n"])).is_err());
        assert!(parse(&os(&["-n", "many", "q"])).is_err());
    }

    #[test]
    fn an_unknown_flag_and_an_empty_query_are_usage() {
        assert!(parse(&os(&["--deep", "q"])).is_err());
        assert!(parse(&os(&["-x"])).is_err());
        assert!(parse(&os(&[])).is_err());
        assert!(parse(&os(&[""])).is_err(), "blank is no query");
        assert!(parse(&os(&["  ", "\t"])).is_err(), "whitespace is no query");
    }

    #[test]
    fn an_over_large_count_clamps_instead_of_failing() {
        let invocation = parse(&os(&["-n", "300", "q"])).unwrap();
        assert_eq!(invocation.query.max_results, 20);
        let invocation = parse(&os(&["-n", "0", "q"])).unwrap();
        assert_eq!(invocation.query.max_results, 1);
    }

    #[test]
    fn a_query_of_flags_only_is_usage() {
        assert!(parse(&os(&["--news"])).is_err(), "no query text, no run");
    }

    #[test]
    fn the_outcome_carries_the_win_and_the_ladder() {
        let winner = MockSearchProvider::new("brave").shared();
        winner.push_ok(vec![rhema_websearch::SearchResult::new(
            "T",
            "https://x",
            "snippet",
        )]);
        let mut chain = rhema_websearch::Chain::new();
        chain.push("brave-main", winner);
        let invocation = parse(&os(&["rust"])).unwrap();
        assert_eq!(run_outcome(&invocation, &chain).code, 0);

        let loser = MockSearchProvider::new("exa").shared();
        loser.push_err(rhema_websearch::SearchError::RateLimited);
        let mut chain = rhema_websearch::Chain::new();
        chain.push("exa-work", loser);
        assert_eq!(run_outcome(&invocation, &chain).code, 1);
    }

    #[test]
    fn the_wiring_gate_closes_on_sandbox_and_on_no_providers() {
        let profile = Profile::default();
        assert!(
            wire_for_session("personal", &profile, None, None, None).is_none(),
            "no providers, no wiring"
        );
        // The sandbox case needs a Sandboxed handle, the assembly's
        // own; its None arm is the same early return the providerless
        // case exercises, and app tests cover the gated path.
    }

    #[test]
    fn the_profiles_off_switch_closes_the_wiring() {
        let mut profile = Profile::default();
        profile.websearch.insert(
            "brave-main".into(),
            rhema_config::WebSearchInstance {
                provider: "brave".into(),
                api_key: Some("k".into()),
                secret_ref: None,
                base_url: None,
            },
        );
        profile.websearch_order.push("brave-main".into());
        profile.websearch_enabled = Some(false);
        assert!(
            wire_for_session("personal", &profile, None, None, None).is_none(),
            "a stored provider and its key stay out while the switch is off"
        );
    }
}

#[cfg(test)]
mod runtime_tests {
    use super::*;
    use rhema_websearch::mock::MockSearchProvider;

    /// The regression: the binary's main is #[tokio::main], and the
    /// host endpoint can be asked from inside that runtime. A runtime
    /// of its own, built or blocked on here, panics
    /// with the nested-runtime error before a single provider is
    /// asked. The worker-thread escape survives the same context —
    /// and the plain #[test]s already pin the outside-a-runtime
    /// side, so both shapes of caller stay covered.
    #[tokio::test]
    async fn a_run_inside_a_runtime_does_not_panic() {
        let winner = MockSearchProvider::new("exa").shared();
        let mut chain = rhema_websearch::Chain::new();
        chain.push("Exa", winner);
        let invocation = Invocation {
            query: rhema_websearch::SearchQuery::new("tokio vs smol"),
        };
        let outcome = tokio::task::spawn_blocking(move || run_outcome(&invocation, &chain))
            .await
            .unwrap();
        assert_eq!(outcome.code, 0, "the mock answers, the row exits clean");
    }
}

#[cfg(test)]
mod sandbox_tests {
    use super::*;
    use crate::args::SandboxChoice;
    use crate::sandbox::Sandboxed;
    use rhema_bash::ShellTools;
    use rhema_config::{SandboxSettings, WebSearchInstance};
    use std::sync::Arc;

    fn sandboxed(shared: bool) -> (Sandboxed, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let sandboxed = Sandboxed {
            choice: SandboxChoice::Docker,
            target: "test".to_owned(),
            label: "test".to_owned(),
            tools: Arc::new(ShellTools::new("/workspace")),
            workspace: "/workspace".to_owned(),
            skills: Vec::new(),
            instance_lock: None,
            managed: None,
            shared: shared.then(|| rhema_sandbox::kit::SharedRoot::new(dir.path())),
            mcp: crate::mcp_config::McpStore::local(None, &std::collections::BTreeSet::new()),
            session: Default::default(),
            sandbox: None,
            remote: None,
            remote_session: Default::default(),
        };
        (sandboxed, dir)
    }

    fn profile(inject: bool) -> Profile {
        let mut profile = Profile {
            sandbox: Some(SandboxSettings {
                inject_credentials: inject,
                ..SandboxSettings::default()
            }),
            ..Profile::default()
        };
        profile.websearch.insert(
            "exa-work".into(),
            WebSearchInstance {
                provider: "exa".into(),
                api_key: Some("literal-key".into()),
                secret_ref: None,
                base_url: None,
            },
        );
        profile.websearch_order = vec!["exa-work".into()];
        profile
    }

    fn remote_sandbox() -> Sandboxed {
        Sandboxed {
            choice: SandboxChoice::Ssh,
            target: "deploy@box".to_owned(),
            label: "deploy@box".to_owned(),
            tools: Arc::new(ShellTools::new("/workspace")),
            workspace: "/workspace".to_owned(),
            skills: Vec::new(),
            instance_lock: None,
            managed: None,
            shared: None,
            mcp: crate::mcp_config::McpStore::local(None, &std::collections::BTreeSet::new()),
            session: Default::default(),
            sandbox: None,
            remote: Some(rhema_sandbox::kit::SandboxKit {
                helper: "/home/sandbox/.cache/rhema/kit/3/rhema".into(),
                helper_dir: "/home/sandbox/.cache/rhema/kit/3".into(),
                init: "/home/sandbox/.cache/rhema/runtime/init.sh".into(),
                root: "/home/sandbox/.cache/rhema/runtime".into(),
                gob: true,
            }),
            remote_session: Default::default(),
        }
    }

    #[test]
    fn a_remote_sandbox_with_no_forward_path_does_not_wire() {
        let sandboxed = remote_sandbox();
        assert!(
            wire_for_session(
                "sandbox-search-ssh-no-forward",
                &profile(true),
                None,
                Some(&sandboxed),
                None,
            )
            .is_none()
        );
    }

    #[test]
    fn a_mounted_sandbox_wires_the_endpoint_and_never_the_key() {
        let (sandboxed, _dir) = sandboxed(true);
        let wiring = wire_for_session(
            "sandbox-search-endpoint",
            &profile(true),
            None,
            Some(&sandboxed),
            None,
        )
        .expect("the mounted session wires");
        let socket = wiring
            .shell_env
            .get(rhema_bash::runtime::VAR_CAP_SOCKET)
            .expect("the cap socket");
        assert!(socket.ends_with("cap.sock"), "{socket}");
        assert!(
            wiring
                .shell_env
                .get(rhema_bash::runtime::VAR_CAP_TOKEN)
                .is_some_and(|token| token.len() == 64)
        );
        assert!(
            wiring
                .shell_env
                .values()
                .all(|value| !value.contains("literal-key"))
        );
    }
}

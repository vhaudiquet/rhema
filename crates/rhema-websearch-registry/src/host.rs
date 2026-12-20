//! The `search` macro's host operation: parsing and execution.
//!
//! The agent's shell calls the session's `search` function, which posts
//! the argv to a host endpoint. The host parses it,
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

/// The usage text the host endpoint returns on stderr, and the model reads, on
/// a query it cannot serve as typed.
const USAGE: &str = "search: web search through this session's providers

    search \"query text\"          general index
    search -n 5 \"query\"          cap the results (default 8, max 20)
    search --news \"query\"        the news index

    exit 0: results printed      exit 1: every provider failed
    exit 2: bad usage            exit 4: not wired in this shell";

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

type Outcome = rhema_bash::cap::Reply;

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

/// Builds the endpoint handler for a resolved provider chain.
pub fn handler(chain: Arc<rhema_websearch::Chain>) -> rhema_bash::cap::Handler {
    Arc::new(move |call| execute_argv(&call.argv, &chain))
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

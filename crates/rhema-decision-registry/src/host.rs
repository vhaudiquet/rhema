//! The `decide` macro's host operation: parsing and execution.
//!
//! The agent's shell calls the session's `decide` function, which posts
//! the argv and any stdin to a host endpoint. The
//! host parses it, resolves the profile's decision instance, and
//! returns the answers through the one renderer.
//!
//! A profile naming no decision provider wires nothing, no function
//! and no prompt section (`specs/rhema-decision.md` §10). The host
//! resolves the profile's instance once, at session setup, and keeps
//! it in this process. The shell sees the session socket and its
//! token, never the key.

#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::sync::Arc;

use rhema_config::DecisionInstance;
use rhema_decision::{DecisionError, DecisionProvider, DecisionRequest, Question};

/// The usage text the host endpoint returns on stderr, and the model reads, on
/// an invocation it cannot serve as typed.
const USAGE: &str = "decide: ask a decision model (Jev, Clef, or one OpenRouter routes to) typed questions about a state

    decide noul \"state\" \"yes/no question\"
    decide choice \"state\" \"what to decide\" id[=description]...
    decide score \"state\" \"what to rate\" \"level 0\" \"level 1\" ...
    decide < request.json         the System One request on stdin
    decide -f request.json        the same, from a file

    --json                        print the response, pretty, instead of the lines
    exit 0: answered              exit 1: the provider failed
    exit 2: bad usage             exit 3: the request was refused
    exit 4: not wired in this shell";

/// One parsed invocation: the request, and whether to print the raw
/// response instead of the lines. `parse` is the whole argv contract,
/// so it is testable without a process or a secret store.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Invocation {
    /// The request the call runs.
    pub request: DecisionRequest,
    /// `--json`: the response, pretty, instead of the lines.
    pub json: bool,
}

/// What the argv asked for: a shorthand question, or a JSON request.
/// The shell resolves `-f` by reading the file into stdin, so `File`
/// is a usage error at the endpoint; only a local caller could fill it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Shape {
    /// A `noul`, `choice`, or `score` verb with its words.
    Shorthand(Invocation),
    /// The System One request on stdin.
    Stdin {
        /// `--json`.
        json: bool,
    },
    /// The System One request in a file `-f` named.
    File {
        /// The path `-f` named.
        path: OsString,
        /// `--json`.
        json: bool,
    },
}

/// Parses the request's argv. Flags come
/// before the verb: `--json` and `-f FILE`. A usage error is
/// [`rhema_bash::decision::EXIT_USAGE`]; the caller prints [`USAGE`].
pub(crate) fn parse(args: &[OsString]) -> Result<Shape, ()> {
    let mut json = false;
    let mut file: Option<OsString> = None;
    let mut words: Vec<String> = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let text = arg.to_string_lossy();
        match &*text {
            "--json" if words.is_empty() => json = true,
            "-f" | "--file" if words.is_empty() && file.is_none() => {
                let Some(value) = iter.next() else {
                    return Err(());
                };
                file = Some(value.clone());
            }
            // Anything else dash-led is an unknown flag; a lone `-`
            // is a word (a state may be one).
            _ if text.starts_with('-') && text.len() > 1 => return Err(()),
            _ => words.push(text.into_owned()),
        }
    }
    if let Some(path) = file {
        // A file names the whole request; words beside it are a
        // confusion, not a question.
        if !words.is_empty() {
            return Err(());
        }
        return Ok(Shape::File { path, json });
    }
    if words.is_empty() {
        return Ok(Shape::Stdin { json });
    }
    shorthand(&words).map(|request| Shape::Shorthand(Invocation { request, json }))
}

/// The three verbs: `noul STATE INSTRUCTIONS`, `choice STATE
/// INSTRUCTIONS ID[=DESCRIPTION]...`, `score STATE INSTRUCTIONS
/// LEVEL...`. The question's name is the verb's.
fn shorthand(words: &[String]) -> Result<DecisionRequest, ()> {
    let (verb, rest) = words.split_first().ok_or(())?;
    let (state, instructions, criteria) = match rest {
        [state, instructions, criteria @ ..] => (state, instructions, criteria),
        _ => return Err(()),
    };
    let question = match verb.as_str() {
        "noul" if criteria.is_empty() => Question::noul(instructions.as_str()),
        "choice" => {
            let options = criteria
                .iter()
                .map(|word| match word.split_once('=') {
                    Some((id, description)) => (id.to_owned(), description.into()),
                    // A bare id describes itself: the name is the
                    // option, as the model wrote it.
                    None => (word.clone(), word.clone().into()),
                })
                .collect::<Vec<_>>();
            Question::choice(instructions.as_str(), options)
        }
        "score" => Question::score(instructions.as_str(), criteria.iter().map(String::as_str)),
        _ => return Err(()),
    };
    Ok(DecisionRequest::new(state.as_str()).with_question(verb, question))
}

/// Parses a JSON request, the seam's shape with a vendor's `model`
/// key forgiven. The message names the problem.
pub(crate) fn request_from_json(text: &str) -> Result<DecisionRequest, String> {
    // Parse only: a request that parses but does not hold together is
    // refused by the call ([`run`], exit 3), the same as a shorthand
    // that does not, not a usage error.
    DecisionRequest::from_json(text).map_err(|err| format!("not a request: {err}"))
}

type Outcome = rhema_bash::cap::Reply;

/// Runs one invocation against a caller-supplied provider. The future
/// runs on its own thread: the binary's `main` is `#[tokio::main]`, so
/// this sync path can be entered from inside a runtime, and a runtime
/// built or blocked on right here would panic with the nested-runtime
/// error. The host endpoint's seam.
pub(crate) fn run_outcome(invocation: &Invocation, provider: Arc<dyn DecisionProvider>) -> Outcome {
    let invocation = invocation.clone();
    let provider_thread = provider.clone();
    let outcome = std::thread::scope(|scope| {
        scope
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a current-thread runtime cannot fail to build");
                runtime.block_on(rhema_decision::decide(
                    provider_thread.as_ref(),
                    &invocation.request,
                ))
            })
            .join()
            .expect("the decision thread carries no panic of its own")
    });
    match outcome {
        Ok(response) => {
            let text = if invocation.json {
                rhema_decision::render_json(&response)
            } else {
                rhema_decision::render(&response, provider.kind())
            };
            Outcome {
                code: 0,
                stdout: format!("{text}\n"),
                stderr: String::new(),
            }
        }
        Err(DecisionError::Invalid(problem)) => Outcome {
            code: rhema_bash::decision::EXIT_INVALID,
            stdout: String::new(),
            stderr: format!("decide: invalid request: {problem}\n"),
        },
        Err(err) => Outcome {
            code: 1,
            stdout: String::new(),
            stderr: format!("decide: {}: {err}\n", provider.kind()),
        },
    }
}

/// Parses and runs one host endpoint request: the argv the shell
/// sent, plus its stdin, against the instance the host resolved at
/// wiring time.
pub(crate) fn execute_argv(
    argv: &[String],
    stdin: &str,
    instance: &DecisionInstance,
    key: Option<&str>,
) -> Outcome {
    let args: Vec<OsString> = argv.iter().map(OsString::from).collect();
    let shape = match parse(&args) {
        Ok(shape) => shape,
        Err(()) => {
            return Outcome {
                code: rhema_bash::decision::EXIT_USAGE,
                stdout: String::new(),
                stderr: format!("{USAGE}\n"),
            };
        }
    };
    let invocation = match shape {
        Shape::Shorthand(invocation) => invocation,
        Shape::Stdin { json } => match request_from_json(stdin) {
            Ok(request) => Invocation { json, request },
            Err(problem) => {
                return Outcome {
                    code: rhema_bash::decision::EXIT_USAGE,
                    stdout: String::new(),
                    stderr: format!("decide: {problem}\n"),
                };
            }
        },
        // The shell resolves `-f` by reading the file into stdin; a
        // file path cannot cross to the host's filesystem.
        Shape::File { .. } => {
            return Outcome {
                code: rhema_bash::decision::EXIT_USAGE,
                stdout: String::new(),
                stderr: format!("{USAGE}\n"),
            };
        }
    };
    let provider = match crate::build(instance, key.unwrap_or_default().to_owned()) {
        Ok(provider) => provider,
        Err(err) => {
            return Outcome {
                code: 1,
                stdout: String::new(),
                stderr: format!("decide: {err}\n"),
            };
        }
    };
    run_outcome(&invocation, provider)
}

/// Builds the endpoint handler for a resolved decision instance.
pub fn handler(instance: DecisionInstance, key: Option<String>) -> rhema_bash::cap::Handler {
    Arc::new(move |call| execute_argv(&call.argv, &call.stdin, &instance, key.as_deref()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhema_decision::mock::MockDecisionProvider;
    use rhema_decision::{Answer, DecisionError};
    use serde_json::json;
    use std::collections::BTreeMap;

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    fn answers() -> BTreeMap<String, Answer> {
        BTreeMap::from([("noul".to_owned(), Answer::Noul { noul: 0.9 })])
    }

    #[test]
    fn a_noul_is_two_words_after_the_verb() {
        let Shape::Shorthand(invocation) =
            parse(&os(&["noul", "the order never came", "Wants a person?"])).unwrap()
        else {
            panic!("expected a shorthand");
        };
        assert_eq!(invocation.request.state, json!("the order never came"));
        assert_eq!(
            invocation.request.questions["noul"],
            Question::noul("Wants a person?")
        );
        assert!(!invocation.json);
        assert!(parse(&os(&["noul", "state"])).is_err());
        assert!(parse(&os(&["noul", "state", "q", "extra"])).is_err());
    }

    #[test]
    fn a_choice_takes_ids_with_optional_descriptions() {
        let Shape::Shorthand(invocation) = parse(&os(&[
            "choice",
            "state",
            "Which team",
            "billing=Payments and refunds",
            "technical",
        ]))
        .unwrap() else {
            panic!("expected a shorthand");
        };
        assert_eq!(
            invocation.request.questions["choice"],
            Question::choice(
                "Which team",
                [
                    ("billing", json!("Payments and refunds")),
                    ("technical", json!("technical"))
                ]
            )
        );
        assert!(invocation.request.validate().is_ok());
        // One option is not a choice.
        let Shape::Shorthand(one) = parse(&os(&["choice", "s", "q", "a"])).unwrap() else {
            panic!("expected a shorthand");
        };
        assert!(one.request.validate().is_err());
    }

    #[test]
    fn a_score_takes_its_levels_in_order() {
        let Shape::Shorthand(invocation) = parse(&os(&[
            "score",
            "state",
            "Impact",
            "None",
            "One order",
            "All orders",
        ]))
        .unwrap() else {
            panic!("expected a shorthand");
        };
        assert_eq!(
            invocation.request.questions["score"],
            Question::score("Impact", ["None", "One order", "All orders"])
        );
    }

    #[test]
    fn no_words_is_stdin_and_a_file_names_the_request() {
        assert_eq!(parse(&os(&[])), Ok(Shape::Stdin { json: false }));
        assert_eq!(parse(&os(&["--json"])), Ok(Shape::Stdin { json: true }));
        assert_eq!(
            parse(&os(&["-f", "req.json", "--json"])),
            Ok(Shape::File {
                path: OsString::from("req.json"),
                json: true
            })
        );
        // A flag naming another instance is not the model's to give:
        // the profile picks, and the flag is usage.
        assert!(parse(&os(&["--instance", "jev", "noul", "s", "q?"])).is_err());
        // A file and a verb together is a confusion.
        assert!(parse(&os(&["-f", "req.json", "noul", "s", "q"])).is_err());
        assert!(parse(&os(&["-f"])).is_err(), "a file flag with no path");
    }

    #[test]
    fn flags_after_the_verb_are_words_and_unknown_flags_are_usage() {
        // `--json` after the verb is the state's first word, so the
        // verb must come first; an unknown flag before is usage.
        assert!(parse(&os(&["--deep", "noul", "s", "q"])).is_err());
        assert!(parse(&os(&["-x", "noul", "s", "q"])).is_err());
        assert!(parse(&os(&["shrug", "s", "q"])).is_err(), "no such verb");
    }

    #[test]
    fn json_requests_parse_and_forgive_a_model_key() {
        let request = request_from_json(
            r#"{"model": "jev-latest", "state": "s",
                "questions": {"q": {"type": "noul", "instructions": "x"}}}"#,
        )
        .unwrap();
        assert_eq!(request.questions.len(), 1);
        assert!(request.validate().is_ok());
        let err = request_from_json("not json").unwrap_err();
        assert!(err.contains("not a request"), "{err}");
        // Parses, and does not hold together: the call refuses it.
        let request = request_from_json(r#"{"state": "s", "questions": {}}"#).unwrap();
        assert!(
            request
                .validate()
                .unwrap_err()
                .contains("at least one question")
        );
        let request = request_from_json(
            r#"{"state": "s", "questions": {"q": {"type": "choice", "instructions": "x", "criteria": {"a": "A"}}}}"#,
        )
        .unwrap();
        assert!(request.validate().unwrap_err().contains("question \"q\""));
    }

    #[test]
    fn the_outcome_carries_the_lines_the_json_and_the_codes() {
        let winner = MockDecisionProvider::new("jev").shared();
        // Two scripted answers: the lines run and the json run.
        winner.push_ok(rhema_decision::DecisionResponse::new(
            "jev-1.13.0",
            answers(),
        ));
        winner.push_ok(rhema_decision::DecisionResponse::new(
            "jev-1.13.0",
            answers(),
        ));
        let winner: Arc<dyn DecisionProvider> = winner;
        let Shape::Shorthand(invocation) = parse(&os(&["noul", "state", "q"])).unwrap() else {
            panic!("expected a shorthand");
        };
        assert_eq!(run_outcome(&invocation, winner.clone()).code, 0);
        let Shape::Shorthand(verbatim) = parse(&os(&["--json", "noul", "state", "q"])).unwrap()
        else {
            panic!("expected a shorthand");
        };
        assert!(verbatim.json);
        assert_eq!(run_outcome(&verbatim, winner).code, 0);

        let loser = MockDecisionProvider::new("clef").shared();
        loser.push_err(DecisionError::Auth);
        let loser: Arc<dyn DecisionProvider> = loser;
        assert_eq!(run_outcome(&invocation, loser).code, 1);

        // A request refused as invalid is the request's fault, its
        // own exit code, and never reaches the vendor: a shorthand
        // and a JSON request that parses alike.
        let untouched = MockDecisionProvider::new("jev").shared();
        let provider: Arc<dyn DecisionProvider> = untouched.clone();
        let Shape::Shorthand(one_option) = parse(&os(&["choice", "s", "q", "a"])).unwrap() else {
            panic!("expected a shorthand");
        };
        assert_eq!(
            run_outcome(&one_option, provider.clone()).code,
            rhema_bash::decision::EXIT_INVALID
        );
        let request = request_from_json(r#"{"state": "s", "questions": {}}"#).unwrap();
        assert_eq!(
            run_outcome(
                &Invocation {
                    json: false,
                    request
                },
                provider
            )
            .code,
            rhema_bash::decision::EXIT_INVALID
        );
        assert_eq!(untouched.calls(), 0);
    }

    #[tokio::test]
    async fn a_run_inside_a_runtime_does_not_panic() {
        // The binary's main is #[tokio::main], and the host endpoint
        // can be asked from inside that runtime; the worker-thread
        // escape survives the same context.
        let winner = MockDecisionProvider::new("jev").shared();
        winner.push_ok(rhema_decision::DecisionResponse::new(
            "jev-1.13.0",
            answers(),
        ));
        let winner: Arc<dyn DecisionProvider> = winner;
        let Shape::Shorthand(invocation) = parse(&os(&["noul", "state", "q"])).unwrap() else {
            panic!("expected a shorthand");
        };
        let outcome = tokio::task::spawn_blocking(move || run_outcome(&invocation, winner))
            .await
            .unwrap();
        assert_eq!(outcome.code, 0);
    }
}

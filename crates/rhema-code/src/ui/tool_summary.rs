//! Bash command summaries for the transcript: the effects a shell
//! command names, including Rhema's shell macros and git actions,
//! grouped into one row per action kind.

use std::collections::HashSet;
use std::sync::OnceLock;

use crate::icons::Icons;
use std::collections::HashMap;

use bash_intent_filter::ast::{Redirect, RedirectOp};
use bash_intent_filter::graph::CommandNode;
use bash_intent_filter::{
    CodeIntent, CustomIntent, DirIntent, EdgeKind, EnvIntent, FileIntent, FlagSpec, GitIntent,
    Intent, IntentKind, NetworkIntent, ProcessIntent, ProgramCall, Registry, Span, Target, Word,
    parse_args,
};

/// A summary row's muted target text. Single targets continue the
/// label with a space (`Read src/lib.rs`); grouped targets follow the
/// count after a middle dot (`Read 12 files · src/lib.rs, …`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Detail {
    /// The target text, such as `src/lib.rs` or `src/lib.rs, src/main.rs`.
    pub(crate) text: String,
    /// `true` for one target, `false` for a grouped list.
    pub(crate) inline: bool,
}

impl Detail {
    /// The separator between the label and the detail.
    pub(crate) fn separator(&self) -> &'static str {
        if self.inline { " " } else { " · " }
    }
}

/// One summary row: the action glyph, its label, and the trailing
/// detail (the target for a single item, the file list for a group).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Summary {
    /// The action icon from the active icon flavor.
    pub(crate) icon: &'static str,
    /// The label, such as `Read 12 files` or `Read`.
    pub(crate) label: String,
    /// The target text, such as `src/lib.rs` or `src/lib.rs, src/main.rs`.
    pub(crate) detail: Option<Detail>,
    /// The command ran under `sudo` or `doas`. Rare enough to earn a
    /// warning glyph and a bold label; the renderer adds a muted
    /// `· elevated` word so the row stays self-describing.
    pub(crate) elevated: bool,
}

/// Summarizes a shell command into one row per action kind, in the
/// order each kind first appears. Inline Python run through the shell is
/// expanded by `bash-intent-python` first. Returns `None` when the
/// command fails to parse, names no modeled effects, or only names
/// unrecognized subcommands: the caller keeps the raw command row.
pub(crate) fn summarize(command: &str, icons: &'static Icons) -> Option<Vec<Summary>> {
    let report = bash_intent_python::analyze_bash_with(command, registry()).ok()?;
    if report.intents.is_empty() {
        return None;
    }
    let (saved_files, pairs) = download_pairs(&report.intents);
    let claimed: HashSet<usize> = pairs.keys().copied().collect();
    // a fetch whose body went into a file fed no pipe, so the view and
    // script merges must not claim it
    let (stdin_views, fed) = stdin_view_merges(&report.intents, &report.graph.edges, &claimed);
    let (remote_runs, scripts) = remote_scripts(&report.intents, &report.graph.edges, &claimed);
    let muted_greps = opaque_greps(&report.intents, &report.graph.edges);
    let unread_scripts = stdin_scripts(&report.intents, &report.graph.nodes);
    let unread_reads: HashSet<usize> = report
        .intents
        .iter()
        .enumerate()
        .filter(|(_, intent)| {
            matches!(intent.kind, IntentKind::File(FileIntent::Read { .. }))
                && unread_scripts.contains_key(&intent.node)
        })
        .map(|(idx, _)| idx)
        .collect();
    let mut entries: Vec<Entry> = Vec::new();
    let mut has_modeled = false;
    let mut unread_rows = 0usize;
    for (idx, intent) in report.intents.iter().enumerate() {
        if stdin_views.contains(&idx)
            || muted_greps.contains(&idx)
            || remote_runs.contains(&idx)
            || saved_files.contains(&idx)
            || unread_reads.contains(&idx)
        {
            continue;
        }
        if let Some(text) = pairs.get(&idx) {
            has_modeled = true;
            entries.push(Entry::Fixed {
                badge: Badge::Network,
                label: "Downloaded".to_owned(),
                detail: Some(Detail {
                    text: text.clone(),
                    inline: true,
                }),
                elevated: intent.elevated,
            });
            continue;
        }
        if let Some(url) = scripts.get(&idx) {
            has_modeled = true;
            entries.push(Entry::Fixed {
                badge: Badge::Script,
                label: "Ran a script from".to_owned(),
                detail: Some(Detail {
                    text: url.clone(),
                    inline: true,
                }),
                elevated: intent.elevated,
            });
            continue;
        }
        if let Some(view) = fed.get(&idx) {
            has_modeled = true;
            match view {
                FedView::Fetched(label, url) => entries.push(Entry::Fixed {
                    badge: Badge::Network,
                    label: (*label).to_owned(),
                    detail: Some(Detail {
                        text: url.clone(),
                        inline: true,
                    }),
                    elevated: intent.elevated,
                }),
                FedView::Shown(file) => {
                    push_grouped(Kind::See, file.clone(), intent.elevated, &mut entries)
                }
            }
            continue;
        }
        if let Some(source) = unread_scripts.get(&intent.node) {
            has_modeled = true;
            unread_rows += 1;
            entries.push(Entry::Fixed {
                badge: Badge::Script,
                label: "Ran a script from".to_owned(),
                detail: Some(Detail {
                    text: source.clone(),
                    inline: true,
                }),
                elevated: intent.elevated,
            });
            continue;
        }
        push_entry(intent, &mut entries, &mut has_modeled)?;
    }
    // Unknown-only commands still get the raw one-line fallback —
    // unless a grep over their output was dropped: then the head run
    // row alone is the story and deserves the work-log look.
    if !has_modeled && muted_greps.is_empty() {
        return None;
    }
    // A command whose only story is an unread stdin script falls back
    // too. The raw row carries the script itself, which is the story.
    // A fetched script (`curl url | bash`) keeps its row.
    if muted_greps.is_empty() && entries.len() == unread_rows {
        return None;
    }
    Some(
        entries
            .into_iter()
            .map(|entry| {
                let (badge, label, detail, elevated) = match entry {
                    Entry::Group {
                        kind,
                        items,
                        elevated,
                    } => {
                        let (label, detail) = kind.sentence(&items);
                        (kind.badge(), label, detail, elevated)
                    }
                    Entry::Fixed {
                        badge,
                        label,
                        detail,
                        elevated,
                    } => (badge, label, detail, elevated),
                };
                Summary {
                    icon: badge.glyph(icons),
                    label: crate::transcript::one_row(&label),
                    detail: detail.map(|detail| Detail {
                        text: crate::transcript::one_row(&detail.text),
                        inline: detail.inline,
                    }),
                    elevated,
                }
            })
            .collect(),
    )
}

/// A stdin view fed by exactly one fetch (`curl -sL url | see`) is one
/// act: fetch and display. Returns the view rows to drop and the fetch
/// rows they absorb, keyed by intent index, so the two render as one
/// fetched-and-viewed row (`Downloaded and viewed image url`). Anything
/// else keeps its rows.
enum FedView {
    /// The view was fed by a fetch: the row keeps the verb and the URL.
    Fetched(&'static str, String),
    /// The view was fed by a file read: pure transport, the row is the
    /// view alone (`cat shot.png | see` is `Viewed shot.png`).
    Shown(String),
}

/// A grep fed by a pipe from a command the filter doesn't model is a
/// filter over opaque output: the run row already tells the story, so
/// the grep row drops. Fed by a modeled command (a listing, a fetch)
/// the pattern narrows real effects and stays.
fn opaque_greps(intents: &[Intent], edges: &[(u32, u32, EdgeKind)]) -> HashSet<usize> {
    let mut modeled: HashSet<u32> = HashSet::new();
    let mut unknown_only: HashSet<u32> = HashSet::new();
    for intent in intents {
        if matches!(intent.kind, IntentKind::Unknown(_)) {
            unknown_only.insert(intent.node);
        } else {
            modeled.insert(intent.node);
        }
    }
    let mut drop = HashSet::new();
    for (idx, intent) in intents.iter().enumerate() {
        let IntentKind::Search(_) = intent.kind else {
            continue;
        };
        let Some(&(from, _, EdgeKind::Pipe)) = edges
            .iter()
            .find(|(_, to, kind)| *kind == EdgeKind::Pipe && *to == intent.node)
        else {
            continue;
        };
        // unknown on the node: the pipe's output is opaque
        if !modeled.contains(&from) && unknown_only.contains(&from) {
            drop.insert(idx);
        }
    }
    drop
}

fn stdin_view_merges(
    intents: &[Intent],
    edges: &[(u32, u32, EdgeKind)],
    claimed: &HashSet<usize>,
) -> (HashSet<usize>, HashMap<usize, FedView>) {
    let mut views = HashSet::new();
    let mut fed = HashMap::new();
    for (idx, intent) in intents.iter().enumerate() {
        let IntentKind::Custom(custom) = &intent.kind else {
            continue;
        };
        if custom.action != "see_stdin" {
            continue;
        }
        let Some(&(from, _, EdgeKind::Pipe)) = edges
            .iter()
            .find(|(_, to, kind)| *kind == EdgeKind::Pipe && *to == intent.node)
        else {
            continue;
        };
        // the feed must be a single modeled effect, so the merge cannot
        // swallow a second row's meaning
        let mut sources = intents[..idx]
            .iter()
            .enumerate()
            .filter(|(_, it)| it.node == from);
        let (Some((src, it)), None) = (sources.next(), sources.next()) else {
            continue;
        };
        if claimed.contains(&src) {
            continue;
        }
        let view = match &it.kind {
            IntentKind::Network(NetworkIntent::Download { url }) => {
                FedView::Fetched("Downloaded and viewed image", url.text.clone())
            }
            IntentKind::Network(NetworkIntent::Browse { url }) => {
                FedView::Fetched("Browsed and viewed image", url.text.clone())
            }
            IntentKind::File(FileIntent::Read { target }) => FedView::Shown(target.text.clone()),
            _ => continue,
        };
        views.insert(idx);
        fed.insert(src, view);
    }
    (views, fed)
}

/// Programs that read their program from stdin when given no file
/// arguments: a heredoc, herestring, or `< file` feeds them code, not
/// data. Anything else (jq, grep, head) merely processes the fed bytes.
const INTERPRETERS: [&str; 15] = [
    "bash", "sh", "ash", "dash", "zsh", "ksh", "fish", "python", "python3", "perl", "ruby", "node",
    "nodejs", "deno", "lua",
];

/// A fetch piped into an interpreter (`curl url | bash`, `wget -qO- url
/// | sh`) is one act: running code from the web, not a read plus a run.
/// Returns the rows to drop and the URL each dropped fetch turns into,
/// keyed by the fetch's index, so the pair renders as one script row.
fn remote_scripts(
    intents: &[Intent],
    edges: &[(u32, u32, EdgeKind)],
    claimed: &HashSet<usize>,
) -> (HashSet<usize>, HashMap<usize, String>) {
    let mut drop = HashSet::new();
    let mut scripts = HashMap::new();
    for (idx, intent) in intents.iter().enumerate() {
        let IntentKind::Unknown(unknown) = &intent.kind else {
            continue;
        };
        if !INTERPRETERS.contains(&unknown.program.as_str()) {
            continue;
        }
        let Some(&(from, _, EdgeKind::Pipe)) = edges
            .iter()
            .find(|(_, to, kind)| *kind == EdgeKind::Pipe && *to == intent.node)
        else {
            continue;
        };
        // the feed must be a single fetch, so the merge cannot swallow
        // a second row's meaning
        let mut sources = intents[..idx]
            .iter()
            .enumerate()
            .filter(|(_, it)| it.node == from);
        let (Some((src, it)), None) = (sources.next(), sources.next()) else {
            continue;
        };
        if claimed.contains(&src) {
            continue;
        }
        let IntentKind::Network(NetworkIntent::Download { url } | NetworkIntent::Browse { url }) =
            &it.kind
        else {
            continue;
        };
        // only the interpreter's row is dropped; the merged row
        // renders in the fetch's slot, via `scripts`
        drop.insert(idx);
        scripts.insert(src, url.text.clone());
    }
    (drop, scripts)
}

/// An unknown interpreter fed its program over stdin (`python3 - <<
/// EOF`, `python3 < script.py`) ran a script the analyzer could not
/// read. No command-line arguments name the script, so the row read
/// just `Ran python3`. Returns the script's source text per node
/// (`stdin`, or the fed file), so the run renders as one script row
/// and a same-node read of the fed file drops as pure transport.
fn stdin_scripts(intents: &[Intent], nodes: &[CommandNode]) -> HashMap<u32, String> {
    // The node runs an interpreter with no file argument, so its
    // program, if any, came over stdin.
    let fed_over_stdin = |node_id: u32| -> bool {
        intents.iter().any(|intent| {
            intent.node == node_id
                && match &intent.kind {
                    IntentKind::Unknown(unknown) => {
                        // no arguments, or just the stdin placeholder
                        unknown.args.iter().all(|arg| arg == "-")
                            && INTERPRETERS.contains(&unknown.program.as_str())
                    }
                    _ => false,
                }
        })
    };
    let mut scripts = HashMap::new();
    for node in nodes {
        if !fed_over_stdin(node.id) {
            continue;
        }
        if let Some(source) = script_source(&node.redirects) {
            scripts.insert(node.id, source);
        }
    }
    // A heredoc trailing a command list is pinned on the list's first
    // command by this parser version, not on the interpreter it
    // feeds. The words ending right before the operator name the fed
    // command. A parser that binds it to the fed command leaves this
    // pass with the row already mapped, so it adds nothing.
    for node in nodes {
        for redirect in &node.redirects {
            let feed = match redirect.op {
                RedirectOp::Heredoc | RedirectOp::Herestring => Some("stdin".to_owned()),
                RedirectOp::In => redirect.target.as_ref().map(|word| word.text.clone()),
                _ => continue,
            };
            let Some(source) = feed else { continue };
            let Some(fed) = nodes
                .iter()
                .filter(|other| other.span.end <= redirect.span.start)
                .max_by_key(|other| other.span.end)
            else {
                continue;
            };
            if scripts.contains_key(&fed.id) || !fed_over_stdin(fed.id) {
                continue;
            }
            scripts.insert(fed.id, source);
        }
    }
    scripts
}

/// Where a command's program came from when stdin carried it. A
/// heredoc or herestring is the text itself, `< file` names the file.
/// Input redirects only. An output or fd-dup never feeds it.
fn script_source(redirects: &[Redirect]) -> Option<String> {
    redirects
        .iter()
        .filter(|redirect| redirect.fd.is_none_or(|fd| fd == 0))
        .find_map(|redirect| match redirect.op {
            RedirectOp::Heredoc | RedirectOp::Herestring => Some("stdin".to_owned()),
            RedirectOp::In => redirect.target.as_ref().map(|word| word.text.clone()),
            _ => None,
        })
}

/// A fetch whose body lands in a named file of the same command
/// (`curl -o page.html url`, `curl url > page.html`) is one act: the
/// download names its destination. Returns the write rows to drop and
/// the `url to file` text each fetch renders instead, keyed by the
/// fetch's index. Only an unambiguous one-to-one node pairs; anything
/// else keeps its rows.
fn download_pairs(intents: &[Intent]) -> (HashSet<usize>, HashMap<usize, String>) {
    let mut fetches: HashMap<u32, Vec<usize>> = HashMap::new();
    let mut writes: HashMap<u32, Vec<usize>> = HashMap::new();
    for (idx, intent) in intents.iter().enumerate() {
        match &intent.kind {
            IntentKind::Network(NetworkIntent::Download { .. } | NetworkIntent::Browse { .. }) => {
                fetches.entry(intent.node).or_default().push(idx);
            }
            IntentKind::File(FileIntent::Write { .. }) => {
                writes.entry(intent.node).or_default().push(idx);
            }
            _ => {}
        }
    }
    let mut drop = HashSet::new();
    let mut pairs = HashMap::new();
    for (node, fetch_ids) in fetches {
        let write_ids = writes.get(&node).map(Vec::as_slice).unwrap_or(&[]);
        // curl pairs `-o` files with URLs in order, so equal counts
        // zip positionally; any mismatch (a body left on stdout, a
        // write fed by another source) keeps its rows
        if fetch_ids.len() != write_ids.len() {
            continue;
        }
        for (&fetch_idx, &write_idx) in fetch_ids.iter().zip(write_ids) {
            let IntentKind::Network(
                NetworkIntent::Download { url } | NetworkIntent::Browse { url },
            ) = &intents[fetch_idx].kind
            else {
                unreachable!("fetches holds only fetch kinds");
            };
            let IntentKind::File(FileIntent::Write { target }) = &intents[write_idx].kind else {
                unreachable!("writes holds only write kinds");
            };
            drop.insert(write_idx);
            pairs.insert(fetch_idx, format!("{} to {}", url.text, target.text));
        }
    }
    (drop, pairs)
}

/// Adds one item to a kind's group, creating the row on first sight.
fn push_grouped(kind: Kind, item: String, elevated: bool, entries: &mut Vec<Entry>) {
    if let Some(Entry::Group {
        items,
        elevated: seen,
        ..
    }) = entries
        .iter_mut()
        .find(|entry| matches!(entry, Entry::Group { kind: seen, .. } if *seen == kind))
    {
        if !items.contains(&item) {
            items.push(item);
        }
        *seen |= elevated;
    } else {
        entries.push(Entry::Group {
            kind,
            items: vec![item],
            elevated,
        });
    }
}

/// Adds one intent to the summary entries, skipping directory changes
/// that only scope the rest of the command. An unknown subcommand in a
/// composed command keeps its own generic row beside the known effects.
fn push_entry(intent: &Intent, entries: &mut Vec<Entry>, has_modeled: &mut bool) -> Option<()> {
    let kind = &intent.kind;
    if matches!(kind, IntentKind::Dir(DirIntent::ChangeInto { .. })) {
        return Some(());
    }
    match classify(kind) {
        Some(Classified::Grouped(kind, item)) => {
            *has_modeled = true;
            push_grouped(kind, item, intent.elevated, entries);
        }
        Some(Classified::Fixed {
            badge,
            label,
            detail,
        }) => {
            *has_modeled = true;
            entries.push(Entry::Fixed {
                badge,
                label,
                detail,
                elevated: intent.elevated,
            });
        }
        None if matches!(kind, IntentKind::Unknown(_)) => {
            entries.push(unknown_entry(kind, intent.elevated));
        }
        None => return None,
    }
    Some(())
}

/// The generic row an unmodeled subcommand gets inside a composed
/// command. It keeps the raw fallback row's shape, a `Ran` verb with
/// the command in the muted detail, so a command reads the same
/// whatever ran beside it.
fn unknown_entry(kind: &IntentKind, elevated: bool) -> Entry {
    let IntentKind::Unknown(unknown) = kind else {
        unreachable!("only unknown intents reach the generic row");
    };
    let mut command = unknown.program.clone();
    for arg in &unknown.args {
        command.push(' ');
        command.push_str(arg);
    }
    Entry::Fixed {
        badge: Badge::Run,
        label: "Ran".to_owned(),
        detail: Some(Detail {
            text: command,
            inline: true,
        }),
        elevated,
    }
}

/// Summarizes a native tool call that lives in the transcript beside
/// the shell rows: `zoom` reads as a zoom into older messages, `subagent`
/// as delegation, follow-up, or a report fetch. The detail carries the
/// address or the job's model and id instead of the raw arguments, so
/// the row keeps the same one-line work-log shape as a shell summary.
pub(crate) fn native_summary(
    name: &str,
    args: &str,
    result_id: Option<&str>,
    icons: &'static Icons,
) -> Option<Summary> {
    let parsed: serde_json::Value = serde_json::from_str(args).unwrap_or(serde_json::Value::Null);
    let text_arg = |key: &str| parsed.get(key).and_then(|value| value.as_str());
    let number_arg = |key: &str| parsed.get(key).and_then(|value| value.as_u64());
    match name {
        "zoom" => {
            let detail = number_arg("id").map(|id| {
                let n = number_arg("n").unwrap_or(1).max(1);
                let mut text = if n == 1 {
                    format!("message {id}")
                } else {
                    format!("messages {id}–{} ({n})", id.saturating_add(n - 1))
                };
                if let Some(at) = number_arg("at")
                    && at > 0
                {
                    text.push_str(&format!(" · at {at}"));
                }
                Detail {
                    text,
                    inline: false,
                }
            });
            Some(Summary {
                icon: icons.zoom,
                label: "Zoomed".to_owned(),
                detail,
                elevated: false,
            })
        }
        "subagent" => {
            let id_arg = text_arg("id");
            let prompt = text_arg("prompt");
            let label = match (id_arg, prompt) {
                (Some(_), Some(_)) => "Sent a follow-up to a subagent",
                (Some(_), None) => "Fetched a subagent report",
                (None, Some(_)) => "Started a subagent",
                (None, None) => "Subagent",
            };
            let mut parts = Vec::new();
            if let Some(id) = id_arg.or(result_id) {
                parts.push(id.to_owned());
            }
            if let Some(model) = text_arg("model") {
                parts.push(model.to_owned());
            }
            Some(Summary {
                icon: icons.subagent,
                label: label.to_owned(),
                detail: (!parts.is_empty()).then(|| Detail {
                    text: parts.join(" · "),
                    inline: false,
                }),
                elevated: false,
            })
        }
        _ => None,
    }
}

/// The filter registry for Rhema's shell macros. `search`, `see`, `job`,
/// and `decide` are functions written into the session's shell, so the
/// built-in rules cannot know them. The registry is built once and reused
/// by every summary.
fn registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let mut registry = Registry::new();
        registry.register(rhema_bash::websearch::NAME, search_intents);
        registry.register("lightpanda", lightpanda_intents);
        registry.register("chromium", chromium_intents);
        registry.register(rhema_bash::vision::NAME, see_intents);
        registry.register(rhema_bash::jobs::NAME, job_intents);
        registry.register(rhema_bash::decision::NAME, decide_intents);
        registry
    })
}

/// Joins shell words into one target, keeping the outer span and whether
/// any word is a glob or a runtime expansion.
fn joined_target(words: &[Word]) -> Target {
    let first = &words[0];
    let span = words
        .iter()
        .fold(first.span, |span, word| Span::join(span, word.span));
    Target::new(
        words
            .iter()
            .map(|word| word.text.as_str())
            .collect::<Vec<_>>()
            .join(" "),
        span,
        words.iter().any(|word| word.glob),
        words.iter().any(|word| word.dynamic),
    )
}

/// One custom intent with its action badge and any targets behind it.
fn custom(action: &str, text: String, targets: Vec<Target>) -> IntentKind {
    IntentKind::Custom(CustomIntent::new(action, text).with_targets(targets))
}

/// The `search` macro: `search [-n N] [--news] QUERY...`.
fn search_intents(call: &ProgramCall<'_>) -> Vec<IntentKind> {
    let args = parse_args(
        call.args,
        FlagSpec {
            short_values: &['n'],
            ..FlagSpec::default()
        },
    );
    if args.operands.is_empty() {
        return Vec::new();
    }
    let query = joined_target(&args.operands);
    let text = format!("Searched the web for {}", query.text);
    vec![custom("search", text, vec![query])]
}

/// The `lightpanda` browser: `lightpanda fetch <url> [flags...]` is a
/// page read, the same intent as curl's no-save form, so the browse
/// row and every body-consumer merge come free. Rhema-side rather than
/// upstream: lightpanda ships in rhema's environment, not in the
/// filter's registry. Other subcommands (`serve`, `browser`) stay
/// unknown.
fn lightpanda_intents(call: &ProgramCall<'_>) -> Vec<IntentKind> {
    let Some(first) = call.args.first() else {
        return Vec::new();
    };
    if first.text != "fetch" {
        return Vec::new();
    }
    let args = parse_args(
        &call.args[1..],
        FlagSpec {
            long_values: &[
                "dump",
                "dump-max-bytes",
                "dump-dir",
                "wait-selector",
                "header",
                "user-agent",
                "proxy",
                "timeout",
                "output",
            ],
            ..FlagSpec::default()
        },
    );
    let Some(url) = args.operands.first() else {
        return Vec::new();
    };
    vec![IntentKind::Network(NetworkIntent::Browse {
        url: url.as_target(),
    })]
}

/// The `chromium` browser: `chromium --headless --screenshot=path url`
/// captures the page, `--dump-dom url` reads it. Rhema-side like
/// lightpanda: the browser ships in rhema's environment, not in the
/// filter's registry. `--screenshot` is read in its attached form only
/// (`=path`, chromium's documented shape); a run that names one url and
/// one capture path is a screenshot, anything else stays raw. Other
/// flags are attached-form or boolean and cannot pollute the operands.
fn chromium_intents(call: &ProgramCall<'_>) -> Vec<IntentKind> {
    let args = parse_args(call.args, FlagSpec::default());
    let shots = args.values(&[], &["screenshot"]);
    let shot = match shots.as_slice() {
        [path] => Some(path.text.clone()),
        // chromium's bare form writes to its default path
        [] if args.has_flag(&[], &["screenshot"]) => Some("screenshot.png".to_owned()),
        _ => None,
    };
    if let (Some(path), [url]) = (shot, args.operands.as_slice()) {
        return vec![custom(
            "screenshot",
            format!("Took a screenshot of {} to {}", url.text, path),
            Vec::new(),
        )];
    }
    if args.has_flag(&[], &["dump-dom"]) {
        let Some(url) = args.operands.first() else {
            return Vec::new();
        };
        return vec![IntentKind::Network(NetworkIntent::Browse {
            url: url.as_target(),
        })];
    }
    Vec::new()
}

/// The `see` macro: paths to stage, or stdin when called with no path.
fn see_intents(call: &ProgramCall<'_>) -> Vec<IntentKind> {
    if call.args.is_empty() {
        return vec![custom(
            "see_stdin",
            "Viewed image from stdin".to_owned(),
            Vec::new(),
        )];
    }
    call.args
        .iter()
        .map(|word| {
            custom(
                "see",
                format!("Viewed image {}", word.text),
                vec![word.as_target()],
            )
        })
        .collect()
}

/// The `job` macro: `run`, `ls`, `logs`, `stop`, `wait`, `rm`, and
/// `shutdown`.
fn job_intents(call: &ProgramCall<'_>) -> Vec<IntentKind> {
    let Some((verb, rest)) = call.args.split_first() else {
        return Vec::new();
    };
    match verb.text.as_str() {
        "run" => {
            if rest.is_empty() {
                return Vec::new();
            }
            let command = joined_target(rest);
            vec![custom(
                "job_run",
                format!("Started job {}", command.text),
                vec![command],
            )]
        }
        "ls" | "list" => {
            let scope = rest.iter().find_map(|word| match word.text.as_str() {
                "--all" | "-a" => Some("all jobs"),
                "--dir" => Some("directory jobs"),
                _ => None,
            });
            let text = match scope {
                Some(scope) => format!("Listed {scope}"),
                None => "Listed jobs".to_owned(),
            };
            vec![custom("job_list", text, Vec::new())]
        }
        "logs" => {
            let ids: Vec<&Word> = rest
                .iter()
                .filter(|word| !word.text.starts_with('-'))
                .collect();
            if ids.is_empty() {
                return vec![custom(
                    "job_logs_all",
                    "Viewed job logs".to_owned(),
                    Vec::new(),
                )];
            }
            ids.into_iter()
                .map(|id| {
                    custom(
                        "job_logs",
                        format!("Viewed job logs for {}", id.text),
                        vec![id.as_target()],
                    )
                })
                .collect()
        }
        "stop" | "wait" | "rm" | "remove" => {
            let (action, prefix) = match verb.text.as_str() {
                "stop" => ("job_stop", "Stopped job "),
                "wait" => ("job_wait", "Waited for job "),
                _ => ("job_remove", "Removed job "),
            };
            let ids: Vec<&Word> = rest
                .iter()
                .filter(|word| !word.text.starts_with('-'))
                .collect();
            ids.into_iter()
                .map(|id| custom(action, format!("{prefix}{}", id.text), vec![id.as_target()]))
                .collect()
        }
        "shutdown" => vec![custom(
            "job_shutdown",
            "Stopped all jobs".to_owned(),
            Vec::new(),
        )],
        "help" | "--help" | "-h" => Vec::new(),
        _ => Vec::new(),
    }
}

/// The `decide` macro: a shorthand kind (`noul`, `choice`, `score`), a
/// file argument, or JSON on stdin.
fn decide_intents(call: &ProgramCall<'_>) -> Vec<IntentKind> {
    let args = parse_args(
        call.args,
        FlagSpec {
            short_values: &['f'],
            long_values: &["file"],
            ..FlagSpec::default()
        },
    );
    if args.has_flag(&['h'], &["help"]) {
        return Vec::new();
    }
    let (text, targets) = if let Some(file) = args.value(&['f'], &["file"]) {
        (
            format!("Asked a decision model from {}", file.text),
            vec![file.as_target()],
        )
    } else {
        let mode = args
            .operands
            .first()
            .map(|word| word.text.as_str())
            .filter(|word| matches!(*word, "noul" | "choice" | "score"));
        let text = match mode {
            Some(mode) => format!("Asked a decision model ({mode})"),
            None => "Asked a decision model".to_owned(),
        };
        (text, Vec::new())
    };
    vec![custom("decide", text, targets)]
}

/// One ordered summary entry: a grouped action kind, or a fixed row whose
/// label the filter already phrased.
enum Entry {
    Group {
        kind: Kind,
        items: Vec<String>,
        elevated: bool,
    },
    Fixed {
        badge: Badge,
        label: String,
        detail: Option<Detail>,
        elevated: bool,
    },
}

/// One intent's place in the summary.
enum Classified {
    Grouped(Kind, String),
    Fixed {
        badge: Badge,
        label: String,
        detail: Option<Detail>,
    },
}

/// The icon slot a row draws from the active flavor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Badge {
    Read,
    Write,
    Edit,
    Remove,
    Transfer,
    Network,
    Browse,
    Script,
    Screenshot,
    Run,
    Git,
    Search,
    Grep,
    Vision,
    Directory,
    Jobs,
    Thinking,
}

impl Badge {
    fn glyph(self, icons: &'static Icons) -> &'static str {
        match self {
            Self::Read => icons.read,
            Self::Write => icons.write,
            Self::Edit => icons.edit,
            Self::Remove => icons.remove,
            Self::Transfer => icons.transfer,
            Self::Network => icons.network,
            Self::Browse => icons.browse,
            Self::Script => icons.script,
            Self::Screenshot => icons.screenshot,
            Self::Run => icons.run,
            Self::Git => icons.git,
            Self::Search => icons.search,
            Self::Grep => icons.grep,
            Self::Vision => icons.vision,
            Self::Directory => icons.directory,
            Self::Jobs => icons.jobs,
            Self::Thinking => icons.thinking,
        }
    }
}

/// The action kinds the summary groups by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Read,
    Write,
    Append,
    Edit,
    Remove,
    Copy,
    Move,
    Link,
    Extract,
    SetMode,
    SetOwner,
    MakeDir,
    RemoveDir,
    Download,
    Browse,
    Upload,
    Listen,
    Connect,
    Signal,
    EnvSet,
    EnvUnset,
    Eval,
    Exec,
    Source,
    Search,
    See,
    ListFiles,
    JobRun,
    JobLogs,
    JobStop,
    JobWait,
    JobRemove,
    GitStage,
    GitUnstage,
    GitUntrack,
    GitRestore,
    GitBlame,
}

impl Kind {
    /// The icon this kind prefixes in both flavors.
    fn badge(self) -> Badge {
        match self {
            Self::Read | Self::Extract | Self::Source => Badge::Read,
            Self::Write | Self::Append | Self::MakeDir => Badge::Write,
            Self::Edit | Self::SetMode | Self::SetOwner => Badge::Edit,
            Self::Remove | Self::RemoveDir => Badge::Remove,
            Self::Copy | Self::Move | Self::Link => Badge::Transfer,
            Self::Download | Self::Upload | Self::Listen | Self::Connect => Badge::Network,
            Self::Browse => Badge::Browse,
            Self::Signal | Self::EnvSet | Self::EnvUnset | Self::Eval | Self::Exec => Badge::Run,
            Self::Search => Badge::Search,
            Self::See => Badge::Vision,
            Self::ListFiles => Badge::Directory,
            Self::JobRun | Self::JobLogs | Self::JobStop | Self::JobWait | Self::JobRemove => {
                Badge::Jobs
            }
            Self::GitStage
            | Self::GitUnstage
            | Self::GitUntrack
            | Self::GitRestore
            | Self::GitBlame => Badge::Git,
        }
    }

    /// The row label and its trailing detail for a group's distinct
    /// items. One item reads as a T3-style phrase (`Read src/lib.rs`)
    /// with the target in the muted detail; several read as a count
    /// with the names after a middle dot.
    fn sentence(self, items: &[String]) -> (String, Option<Detail>) {
        let listed = list_items(items);
        // a listing names a location, not files: "in" carries the
        // directory, greps and listings share the same grammar
        if self == Self::ListFiles {
            return match items.len() {
                1 => (
                    "Listed files in".to_owned(),
                    Some(Detail {
                        text: listed,
                        inline: true,
                    }),
                ),
                n => (
                    format!("Listed files in {n} directories"),
                    Some(Detail {
                        text: listed,
                        inline: false,
                    }),
                ),
            };
        }
        let (verb, singular, plural, single_noun) = match self {
            Self::Read => ("Read", "file", "files", false),
            Self::Write => ("Wrote", "file", "files", false),
            Self::Append => ("Appended to", "file", "files", false),
            Self::Edit => ("Edited", "file", "files", false),
            Self::Remove => ("Removed", "file", "files", false),
            Self::Copy => ("Copied", "file", "files", false),
            Self::Move => ("Moved", "file", "files", false),
            Self::Link => ("Linked", "file", "files", false),
            Self::Extract => ("Extracted", "archive", "archives", false),
            Self::SetMode => ("Changed permissions of", "file", "files", false),
            Self::SetOwner => ("Changed owner of", "file", "files", false),
            Self::MakeDir => ("Created", "directory", "directories", true),
            Self::RemoveDir => ("Removed", "directory", "directories", true),
            Self::Download => ("Downloaded", "URL", "URLs", false),
            Self::Browse => ("Browsed", "the page", "pages", true),
            Self::Upload => ("Uploaded to", "URL", "URLs", false),
            Self::Listen => ("Listening on", "address", "addresses", false),
            Self::Connect => ("Connected to", "host", "hosts", false),
            Self::Signal => ("Signalled", "process", "processes", false),
            Self::EnvSet => ("Set", "variable", "variables", false),
            Self::EnvUnset => ("Unset", "variable", "variables", false),
            Self::Eval => ("Evaluated code", "", "", false),
            Self::Exec => ("Replaced shell with", "", "", false),
            Self::Source => ("Sourced", "file", "files", false),
            Self::Search => ("Searched the web for", "query", "queries", false),
            Self::See => ("Viewed", "image", "images", false),
            Self::ListFiles => ("Listed files", "directory", "directories", false),
            Self::JobRun => ("Started", "job", "jobs", true),
            Self::JobLogs => ("Viewed job logs for", "job", "jobs", false),
            Self::JobStop => ("Stopped", "job", "jobs", true),
            Self::JobWait => ("Waited for", "job", "jobs", true),
            Self::JobRemove => ("Removed", "job", "jobs", true),
            Self::GitStage => ("Staged", "file", "files", false),
            Self::GitUnstage => ("Unstaged", "file", "files", false),
            Self::GitUntrack => ("Stopped tracking", "file", "files", false),
            Self::GitRestore => ("Restored", "file", "files", false),
            Self::GitBlame => ("Viewed blame for", "file", "files", false),
        };
        if singular.is_empty() {
            return (
                verb.to_owned(),
                Some(Detail {
                    text: listed,
                    inline: true,
                }),
            );
        }
        if items.len() == 1 {
            let label = if single_noun {
                format!("{verb} {singular}")
            } else {
                verb.to_owned()
            };
            return (
                label,
                Some(Detail {
                    text: items[0].clone(),
                    inline: true,
                }),
            );
        }
        (
            format!("{verb} {} {plural}", items.len()),
            Some(Detail {
                text: listed,
                inline: false,
            }),
        )
    }
}

/// Maps one intent to its group and the item string it contributes, or
/// to a fixed row the filter already phrased.
fn classify(kind: &IntentKind) -> Option<Classified> {
    let pair = match kind {
        IntentKind::File(FileIntent::Read { target }) => {
            Classified::Grouped(Kind::Read, target.text.clone())
        }
        IntentKind::File(FileIntent::Write { target }) => {
            Classified::Grouped(Kind::Write, target.text.clone())
        }
        IntentKind::File(FileIntent::Append { target }) => {
            Classified::Grouped(Kind::Append, target.text.clone())
        }
        IntentKind::File(FileIntent::Edit { target }) => {
            Classified::Grouped(Kind::Edit, target.text.clone())
        }
        IntentKind::File(FileIntent::Remove { target, .. }) => {
            Classified::Grouped(Kind::Remove, target.text.clone())
        }
        IntentKind::File(FileIntent::Copy { from, to }) => {
            Classified::Grouped(Kind::Copy, format!("{} -> {}", from.text, to.text))
        }
        IntentKind::File(FileIntent::Move { from, to }) => {
            Classified::Grouped(Kind::Move, format!("{} -> {}", from.text, to.text))
        }
        IntentKind::File(FileIntent::Link {
            target, link_name, ..
        }) => Classified::Grouped(Kind::Link, format!("{} -> {}", link_name.text, target.text)),
        IntentKind::File(FileIntent::Extract { archive }) => {
            Classified::Grouped(Kind::Extract, archive.text.clone())
        }
        IntentKind::File(FileIntent::SetMode { target, .. }) => {
            Classified::Grouped(Kind::SetMode, target.text.clone())
        }
        IntentKind::File(FileIntent::SetOwner { target, .. }) => {
            Classified::Grouped(Kind::SetOwner, target.text.clone())
        }
        IntentKind::Dir(DirIntent::Create { target }) => {
            Classified::Grouped(Kind::MakeDir, target.text.clone())
        }
        IntentKind::Dir(DirIntent::Remove { target }) => {
            Classified::Grouped(Kind::RemoveDir, target.text.clone())
        }
        IntentKind::Dir(DirIntent::ListFiles { target }) => {
            Classified::Grouped(Kind::ListFiles, target.text.clone())
        }
        IntentKind::Network(NetworkIntent::Download { url }) => {
            Classified::Grouped(Kind::Download, url.text.clone())
        }
        IntentKind::Network(NetworkIntent::Browse { url }) => {
            Classified::Grouped(Kind::Browse, url.text.clone())
        }
        IntentKind::Network(NetworkIntent::Upload { url }) => {
            Classified::Grouped(Kind::Upload, url.text.clone())
        }
        IntentKind::Network(NetworkIntent::Listen { port }) => {
            Classified::Grouped(Kind::Listen, port.text.clone())
        }
        IntentKind::Network(NetworkIntent::Connect { host }) => {
            Classified::Grouped(Kind::Connect, host.text.clone())
        }
        IntentKind::Process(ProcessIntent::Signal { target, .. }) => {
            Classified::Grouped(Kind::Signal, target.text.clone())
        }
        IntentKind::Env(EnvIntent::Set { name, value }) => Classified::Grouped(
            Kind::EnvSet,
            if value.is_empty() {
                name.clone()
            } else {
                format!("{name}={value}")
            },
        ),
        IntentKind::Env(EnvIntent::Unset { name }) => {
            Classified::Grouped(Kind::EnvUnset, name.clone())
        }
        IntentKind::Code(CodeIntent::Eval { code }) => {
            Classified::Grouped(Kind::Eval, code.text.clone())
        }
        IntentKind::Code(CodeIntent::ExecReplace { command }) => {
            Classified::Grouped(Kind::Exec, command.clone())
        }
        IntentKind::Code(CodeIntent::Source { file }) => {
            Classified::Grouped(Kind::Source, file.text.clone())
        }
        // one grep act: the query is the row, the paths are muted;
        // "grepped" keeps it apart from web searches
        // (`Uploaded to` carries the preposition in the label the same
        // way)
        IntentKind::Search(search) => {
            let (label, detail) = match search.paths.as_slice() {
                [] => (format!("Grepped '{}'", search.query), None),
                [one] => (
                    format!("Grepped '{}' in", search.query),
                    Some(Detail {
                        text: one.text.clone(),
                        inline: true,
                    }),
                ),
                many => (
                    format!("Grepped '{}' in {} paths", search.query, many.len()),
                    Some(Detail {
                        text: many
                            .iter()
                            .map(|path| path.text.clone())
                            .collect::<Vec<_>>()
                            .join(", "),
                        inline: false,
                    }),
                ),
            };
            Classified::Fixed {
                badge: Badge::Grep,
                label,
                detail,
            }
        }
        IntentKind::Git(git) => return Some(classify_git(git, kind)),
        IntentKind::Custom(custom) => return Some(classify_custom(custom)),
        _ => return None,
    };
    Some(pair)
}

/// Git intents already carry their sentence; the file-list actions group
/// their targets so a multi-path add or restore reads as one row.
fn classify_git(git: &GitIntent, kind: &IntentKind) -> Classified {
    match git {
        GitIntent::Stage { target } => Classified::Grouped(Kind::GitStage, target.text.clone()),
        GitIntent::Unstage {
            target: Some(target),
        } => Classified::Grouped(Kind::GitUnstage, target.text.clone()),
        GitIntent::Untrack { target } => Classified::Grouped(Kind::GitUntrack, target.text.clone()),
        GitIntent::Restore { target } => Classified::Grouped(Kind::GitRestore, target.text.clone()),
        GitIntent::Blame { target } => Classified::Grouped(Kind::GitBlame, target.text.clone()),
        GitIntent::Commit {
            message,
            amend,
            all,
        } => {
            // Only the subject renders: a multi-line `-m` read straight
            // through `one_row` and merged the body into its tail.
            let base = if *amend {
                "Amended last commit"
            } else if *all {
                "Committed all changes"
            } else {
                "Committed changes"
            };
            let subject = message
                .as_deref()
                .and_then(|message| message.lines().map(str::trim).find(|line| !line.is_empty()));
            let label = match subject {
                Some(subject) => format!("{base}: {subject}"),
                None => base.to_owned(),
            };
            Classified::Fixed {
                badge: Badge::Git,
                label,
                detail: None,
            }
        }
        _ => Classified::Fixed {
            badge: Badge::Git,
            label: kind.describe(),
            detail: None,
        },
    }
}

/// Custom intents from Rhema's shell macros use the action name the
/// handler assigned and carry their detail in the first target.
fn classify_custom(custom: &CustomIntent) -> Classified {
    let item = || {
        custom
            .targets
            .first()
            .map(|target| target.text.clone())
            .unwrap_or_else(|| custom.text.clone())
    };
    match custom.action.as_str() {
        "search" => Classified::Grouped(Kind::Search, item()),
        "see" => Classified::Grouped(Kind::See, item()),
        "see_stdin" => Classified::Fixed {
            badge: Badge::Vision,
            label: custom.text.clone(),
            detail: None,
        },
        "job_run" => Classified::Grouped(Kind::JobRun, item()),
        "job_logs" => Classified::Grouped(Kind::JobLogs, item()),
        "job_stop" => Classified::Grouped(Kind::JobStop, item()),
        "job_wait" => Classified::Grouped(Kind::JobWait, item()),
        "job_remove" => Classified::Grouped(Kind::JobRemove, item()),
        "job_list" | "job_logs_all" | "job_shutdown" => Classified::Fixed {
            badge: Badge::Jobs,
            label: custom.text.clone(),
            detail: None,
        },
        "screenshot" => Classified::Fixed {
            badge: Badge::Screenshot,
            label: custom.text.clone(),
            detail: None,
        },
        "decide" => Classified::Fixed {
            badge: Badge::Thinking,
            label: custom.text.clone(),
            detail: None,
        },
        _ => Classified::Fixed {
            badge: Badge::Run,
            label: custom.text.clone(),
            detail: None,
        },
    }
}

/// Items shown in the trailing detail before the list ellipsizes.
const MAX_LISTED: usize = 4;

/// The item list, cut to [`MAX_LISTED`] names with an
/// ellipsis when more follow.
fn list_items(items: &[String]) -> String {
    if items.len() <= MAX_LISTED {
        items.join(", ")
    } else {
        format!("{}, \u{2026}", items[..MAX_LISTED].join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::icons::{NERD, UNICODE};

    fn texts(command: &str) -> Vec<String> {
        summarize(command, &UNICODE)
            .unwrap_or_default()
            .into_iter()
            .map(|row| match row.detail {
                Some(detail) => format!("{}{}{}", row.label, detail.separator(), detail.text),
                None => row.label,
            })
            .collect()
    }

    #[test]
    fn an_unread_stdin_script_says_where_it_came_from() {
        // The heredoc's Python has a syntax error, so its effects stay
        // unknown. Beside other effects the row still says a script
        // ran, not a bare program name.
        assert_eq!(
            texts("python3 - <<'EOF'\nx = (1,\nEOF && ls"),
            vec!["Ran a script from stdin", "Listed files in ."]
        );
        // A file-fed interpreter names the file. The read of the fed
        // file is transport and drops.
        assert_eq!(
            texts("python3 < broken.py && ls"),
            vec!["Ran a script from broken.py", "Listed files in ."]
        );
        // The parser pins the trailing heredoc on the list's first
        // command. The fed interpreter still finds it.
        assert_eq!(
            texts("cd /tmp && python3 - <<'EOF'\nx = (1,\nEOF && ls"),
            vec!["Ran a script from stdin", "Listed files in ."]
        );
        // A data tool fed by a heredoc reads data, not code, so the
        // run row keeps the program name.
        assert_eq!(
            texts("opaque-filter <<'EOF'\nrows\nEOF && ls"),
            vec!["Ran opaque-filter", "Listed files in ."]
        );
        // A grep over the unread script's output is a filter over
        // opaque bytes. It drops, and the script row is the story.
        assert_eq!(
            texts("python3 - <<'EOF'\nx = (1,\nEOF 2>&1 | grep -i err"),
            vec!["Ran a script from stdin"]
        );
        // Alone, the script keeps the raw row. The script itself is
        // the story.
        assert!(summarize("python3 - <<'EOF'\nx = (1,\nEOF", &UNICODE).is_none());
        assert!(summarize("python3 < broken.py", &UNICODE).is_none());
    }

    #[test]
    fn an_unknown_run_matches_the_raw_row_shape() {
        // The verb is the label and the command rides the muted
        // detail, exactly like the raw fallback row. A command's
        // emphasis never changes with the company it ran in.
        let rows = summarize("cat a.rs && cargo test -p rhema-code", &UNICODE).unwrap();
        assert_eq!(rows[1].label, "Ran");
        let detail = rows[1].detail.as_ref().unwrap();
        assert!(detail.inline);
        assert_eq!(detail.text, "cargo test -p rhema-code");
    }

    #[test]
    fn reads_group_into_one_sentence() {
        assert_eq!(
            texts("cat a.rs b.rs src/main.rs"),
            vec!["Read 3 files · a.rs, b.rs, src/main.rs"]
        );
        assert_eq!(texts("cat a.rs"), vec!["Read a.rs"]);
        // One path read twice counts once.
        assert_eq!(texts("cat a.rs a.rs"), vec!["Read a.rs"]);
    }

    #[test]
    fn long_file_lists_cut_to_four_names_and_an_ellipsis() {
        let files = "cat a b c d e f";
        assert_eq!(texts(files), vec!["Read 6 files · a, b, c, d, \u{2026}"]);
    }

    #[test]
    fn each_action_kind_gets_its_own_row_in_first_order() {
        assert_eq!(
            texts("cat a.rs && sed -i 's/a/b/' a.rs && touch new.rs && rm old.rs"),
            vec!["Read a.rs", "Edited a.rs", "Wrote new.rs", "Removed old.rs",]
        );
    }

    #[test]
    fn unrecognized_and_empty_commands_fall_back() {
        // Unknown programs keep the raw shell fallback.
        assert!(summarize("cargo test", &UNICODE).is_none());
        // In a mixed command, unknown programs keep their own generic row
        // while the modeled effects still render.
        assert_eq!(
            texts("cat a.rs && cargo test"),
            vec!["Read a.rs", "Ran cargo test"]
        );
        assert_eq!(
            texts("cd && cargo build && cat && ls"),
            vec!["Ran cargo build", "Listed files in ."]
        );
        assert_eq!(
            texts("somecmd hi && cat a.rs"),
            vec!["Ran somecmd hi", "Read a.rs"]
        );
        // An unknown-only command still keeps the raw fallback.
        assert!(summarize("cargo test && cargo build", &UNICODE).is_none());
        // A pipe into `head` is identity: upstream intents pass through,
        // including when tree-sitter regroups the list under a redirect.
        assert_eq!(
            texts("ls && cat package.json 2>/dev/null | head -50"),
            vec!["Listed files in .", "Read package.json"]
        );
        // An empty quoted word names no path, so it is no target.
        assert_eq!(
            texts(r#"ls "" web/claw/app"#),
            vec!["Listed files in web/claw/app"]
        );
        // A stdin view fed by one fetch renders as a single act.
        assert_eq!(
            texts("curl -sL http://localhost:3000 | see"),
            vec!["Browsed and viewed image http://localhost:3000"]
        );
        // A bare curl reads the page: the browse row, no download.
        assert_eq!(
            texts("curl http://localhost:3100/"),
            vec!["Browsed the page http://localhost:3100/"]
        );
        // `-o` pairs the fetch with its destination: one row, the
        // write absorbed.
        assert_eq!(
            texts("curl -o shot.png http://localhost:3100/shot.png"),
            vec!["Downloaded http://localhost:3100/shot.png to shot.png"]
        );
        // the redirect form pairs the same way
        assert_eq!(
            texts("curl http://localhost:3100/shot.png > shot.png"),
            vec!["Downloaded http://localhost:3100/shot.png to shot.png"]
        );
        // lightpanda fetch is a page read, flags and all
        assert_eq!(
            texts("lightpanda fetch https://example.com --dump markdown --dump-max-bytes 40000"),
            vec!["Browsed the page https://example.com"]
        );
        // a value flag before the url must not eat it
        assert_eq!(
            texts("lightpanda fetch --wait-selector .content https://example.com"),
            vec!["Browsed the page https://example.com"]
        );
        // other subcommands stay unknown: the raw row survives
        assert_eq!(texts("lightpanda serve --port 9222"), Vec::<String>::new());
        // the session's chromium shape, flags and all
        assert_eq!(
            texts(
                "chromium --headless --no-sandbox --user-data-dir=.rhema/chrome-profile \
                 --window-size=1280,800 --virtual-time-budget=5000 \
                 --screenshot=.rhema/webshot.png http://localhost:3000"
            ),
            vec!["Took a screenshot of http://localhost:3000 to .rhema/webshot.png"]
        );
        // bare --screenshot keeps chromium's default path
        assert_eq!(
            texts("chromium --headless --screenshot https://example.com"),
            vec!["Took a screenshot of https://example.com to screenshot.png"]
        );
        // --dump-dom is a page read
        assert_eq!(
            texts("chromium --headless --dump-dom https://example.com"),
            vec!["Browsed the page https://example.com"]
        );
        // a windowed run with no capture stays raw
        assert_eq!(
            texts("chromium --headless --no-sandbox https://example.com"),
            Vec::<String>::new()
        );
        // elevation lands on the row that owns the effect, and merges
        // keep it because they render in the fetch's slot
        assert!(
            summarize("sudo rm -rf /tmp/x", &UNICODE).is_some_and(|rows| {
                rows.len() == 1
                    && rows[0].elevated
                    && rows[0].detail.as_ref().is_some_and(|d| d.text == "/tmp/x")
            })
        );
        assert!(
            summarize("sudo curl -fsSL https://x.sh | bash", &UNICODE).is_some_and(|rows| rows
                .len()
                == 1
                && rows[0].label == "Ran a script from"
                && rows[0].elevated)
        );
        assert!(
            summarize("sudo cp a b && cat c", &UNICODE)
                .is_some_and(|rows| { rows.len() == 2 && rows[0].elevated && !rows[1].elevated })
        );
        assert!(!summarize("cp a b", &UNICODE).is_some_and(|rows| rows.iter().any(|r| r.elevated)));
        // a fetch saved to a file fed no pipe: the interpreter keeps
        // its own row
        assert_eq!(
            texts("curl -o shot.png http://localhost:3100/shot.png | bash"),
            vec![
                "Downloaded http://localhost:3100/shot.png to shot.png",
                "Ran bash",
            ]
        );
        // two `-o` flags stay unpaired: two fetched bodies, two files
        assert_eq!(
            texts("curl http://localhost:3100/a -o shot.png http://localhost:3100/b -o take.png"),
            vec![
                "Downloaded http://localhost:3100/a to shot.png",
                "Downloaded http://localhost:3100/b to take.png",
            ]
        );
        // `-O` saves under the remote name: a download, no write row.
        assert_eq!(
            texts("curl -O http://localhost:3100/shot.png"),
            vec!["Downloaded http://localhost:3100/shot.png"]
        );
        // A health check discards the body: browsed, no write row, and
        // the view has no pipe to merge with here, so nothing else
        // appears.
        assert_eq!(
            texts("curl -s -o /dev/null -w '%{http_code}' http://localhost:3100/"),
            vec!["Browsed the page http://localhost:3100/"]
        );
        // A fetch piped into an interpreter is one act: web code, run.
        assert_eq!(
            texts("curl -fsSL https://x.sh | bash"),
            vec!["Ran a script from https://x.sh"]
        );
        assert_eq!(
            texts("wget -qO- https://x.sh | sh"),
            vec!["Ran a script from https://x.sh"]
        );
        assert_eq!(
            texts("curl https://x.sh | python3"),
            vec!["Ran a script from https://x.sh"]
        );
        // A view fed by a file read is the view alone: the read is
        // pure transport.
        assert_eq!(texts("cat shot.png | see"), vec!["Viewed shot.png"]);
        assert_eq!(
            texts("cat shot.png | see && ls"),
            vec!["Viewed shot.png", "Listed files in ."]
        );
        // A command with no modeled effects falls back too.
        assert!(summarize("echo hi", &UNICODE).is_none());
        // A syntax error falls back rather than entering the transcript.
        assert!(summarize("if", &UNICODE).is_none());
        // A macro with no modeled effect falls back too.
        assert!(summarize("job --help", &UNICODE).is_none());
        // A directory change alone leaves the raw command row.
        assert!(summarize("cd /tmp", &UNICODE).is_none());
        // Alongside other effects it contributes no row of its own.
        assert_eq!(texts("cd /tmp && cat a.rs"), vec!["Read a.rs"]);
    }

    #[test]
    fn rhema_macros_get_their_own_rows() {
        assert_eq!(
            texts("search -n 5 --news 'rust 1.90 release'"),
            vec!["Searched the web for rust 1.90 release"]
        );
        assert_eq!(
            texts("see a.png b.png"),
            vec!["Viewed 2 images · a.png, b.png"]
        );
        assert_eq!(texts("see"), vec!["Viewed image from stdin"]);
        // searching names the query, never a read of the searched path
        assert_eq!(texts("rg -n 'foo' ."), vec!["Grepped 'foo' in ."]);
        assert_eq!(
            texts("rg -n TODO crates/rhema-code/src/ui"),
            vec!["Grepped 'TODO' in crates/rhema-code/src/ui"]
        );
        assert_eq!(
            texts("grep -rn foo src tests"),
            vec!["Grepped 'foo' in 2 paths · src, tests"]
        );
        // stdin searches carry no location
        // a grep over opaque piped output adds nothing the run row
        // doesn't say: it drops
        assert_eq!(
            texts("cargo build 2>&1 | grep -i warn"),
            vec!["Ran cargo build"]
        );
        assert_eq!(
            texts("cargo test 2>&1 | rg 'test result: ok'"),
            vec!["Ran cargo test"]
        );
        // fed by a modeled command the pattern narrows real effects
        assert_eq!(
            texts("rg --files | grep -i test"),
            vec!["Listed files in .", "Grepped 'test'"]
        );
        // fetching to display is one act
        assert_eq!(
            texts("curl -sL https://example.com/photo.png | see"),
            vec!["Browsed and viewed image https://example.com/photo.png"]
        );
        assert_eq!(
            texts("job run 'npm run dev'"),
            vec!["Started job npm run dev"]
        );
        assert_eq!(
            texts("job logs a b && job stop a b"),
            vec!["Viewed job logs for 2 jobs · a, b", "Stopped 2 jobs · a, b",]
        );
        assert_eq!(
            texts("decide choice 'state' 'Which team' billing=Payments"),
            vec!["Asked a decision model (choice)"]
        );
    }

    #[test]
    fn git_intents_get_their_own_rows() {
        assert_eq!(texts("git status"), vec!["Checked git status"]);
        assert_eq!(
            texts("git add a.rs b.rs"),
            vec!["Staged 2 files · a.rs, b.rs"]
        );
        assert_eq!(
            texts("git commit -m 'fix parser'"),
            vec!["Committed changes: fix parser"]
        );
        assert_eq!(
            texts(
                "git commit -m 'mark elevated commands

sudo and doas effects carry their flag'"
            ),
            vec!["Committed changes: mark elevated commands"]
        );
        // upstream joins repeated -m with " / "; that is one line, keep it
        assert_eq!(
            texts("git commit -m 'subject line' -m 'body here'"),
            vec!["Committed changes: subject line / body here"]
        );
        assert_eq!(
            texts("git commit --amend -m 'reworded subject'"),
            vec!["Amended last commit: reworded subject"]
        );
        assert_eq!(texts("git commit"), vec!["Committed changes"]);
        assert_eq!(
            texts("git diff --staged -- src/lib.rs"),
            vec!["Compared staged changes in src/lib.rs"]
        );
    }

    #[test]
    fn python_scripts_get_the_same_summary_rows() {
        assert_eq!(
            texts(
                "python3 - <<'PY'\n\
                 from pathlib import Path\n\
                 Path(\"a.txt\").write_text(\"hi\")\n\
                 print(Path(\"b.txt\").read_text())\n\
                 PY"
            ),
            vec!["Wrote a.txt", "Read b.txt"]
        );
        assert_eq!(
            texts("python3 -c 'from pathlib import Path; Path(\"c.txt\").read_text()'"),
            vec!["Read c.txt"]
        );
        assert_eq!(
            texts(
                "python3 - <<-EOF\n\
                 \tfrom pathlib import Path\n\
                 \tPath(\"d.txt\").write_text(\"x\")\n\
                 \tEOF"
            ),
            vec!["Wrote d.txt"]
        );
        assert_eq!(
            texts("cd src && python3 -c 'from pathlib import Path; Path(\"e.txt\").read_text()'"),
            vec!["Read e.txt"]
        );
        assert_eq!(
            texts("python3 -u -c 'from pathlib import Path; Path(\"f.txt\").read_text()'"),
            vec!["Read f.txt"]
        );
        assert_eq!(
            texts("python3 - <<< 'from pathlib import Path; Path(\"g.txt\").write_text(\"x\")'"),
            vec!["Wrote g.txt"]
        );
        let rows = summarize(
            "python3 -c 'from pathlib import Path; Path(\"a.txt\").write_text(\"hi\")'",
            &NERD,
        )
        .unwrap();
        assert_eq!(rows[0].icon, NERD.write);
        // A script file has no inline source to analyze: keep the raw row
        // alone, or the generic subcommand row in a composed command.
        assert!(summarize("python3 script.py", &UNICODE).is_none());
        assert_eq!(
            texts("cat a.rs && python3 script.py"),
            vec!["Read a.rs", "Ran python3 script.py"]
        );
    }

    #[test]
    fn file_listings_get_the_directory_row() {
        assert_eq!(texts("ls"), vec!["Listed files in ."]);
        assert_eq!(
            texts("ls -la src tests"),
            vec!["Listed files in 2 directories · src, tests"]
        );
        let rows = summarize("ls src", &NERD).unwrap();
        assert_eq!(rows[0].icon, NERD.directory);
        assert_eq!(rows[0].label, "Listed files in");
        assert_eq!(
            rows[0].detail.as_ref().map(|detail| detail.text.as_str()),
            Some("src")
        );
    }

    #[test]
    fn each_kind_carries_its_icon() {
        let rows = summarize("cat a.rs && touch b.rs && rm c.rs", &UNICODE).unwrap();
        assert_eq!(rows[0].icon, UNICODE.read);
        assert_eq!(rows[1].icon, UNICODE.write);
        assert_eq!(rows[2].icon, UNICODE.remove);
        let rows = summarize("cat a.rs", &NERD).unwrap();
        assert_eq!(rows[0].icon, NERD.read);
        let rows = summarize("git status", &UNICODE).unwrap();
        assert_eq!(rows[0].icon, UNICODE.git);
        let rows = summarize(
            "search rust && see a.png && job ls && decide noul x y",
            &UNICODE,
        )
        .unwrap();
        assert_eq!(rows[0].icon, UNICODE.search);
        assert_eq!(rows[1].icon, UNICODE.vision);
        assert_eq!(rows[2].icon, UNICODE.jobs);
        assert_eq!(rows[3].icon, UNICODE.thinking);
    }
    #[test]
    fn zz_debug_nodes() {
        for cmd in [
            "curl -sL https://x.io/g.json -o /tmp/g.json",
            "curl -sL https://x.io/g.json > /tmp/g.json",
            "curl https://x.io/a -o /tmp/a https://x.io/b -o /tmp/b",
        ] {
            let report = bash_intent_python::analyze_bash_with(cmd, registry()).unwrap();
            eprintln!("cmd: {cmd}");
            for (i, it) in report.intents.iter().enumerate() {
                eprintln!("  intent[{i}] node={} kind={:?}", it.node, it.kind);
            }
        }
    }
}

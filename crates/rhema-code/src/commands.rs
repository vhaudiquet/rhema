//! The slash-command table: the single source of truth for what commands
//! exist, what they say, and what they do.
//!
//! ARCHITECTURE: every command is one row of [`COMMANDS`], name,
//! description, argument kind, and handler function, in one place. The
//! palette, the parser, and the dispatcher all read this table,
//! so a command cannot exist outside it: a handler without a row is dead
//! code (fails the `-D warnings` build), and a row without a handler does
//! not compile. Adding a command means adding exactly one row.

use crate::app::{App, Effect};

/// How the text after a command's name is interpreted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Argument {
    /// No argument; one present is an error.
    None,
    /// An optional free-form word (e.g. a profile name).
    Optional,
    /// One of a fixed set of words; the palette completes them.
    Choice(&'static [Choice]),
    /// One of a set the running model decides, read fresh from the
    /// session's catalog card: the reasoning levels the model
    /// advertises. The palette completes them; a value outside them
    /// still runs, the provider clamps.
    Levels,
}

/// One word an [`Argument::Choice`] argument takes: the value the
/// command runs on and the line the palette shows beside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Choice {
    /// The word as typed and run.
    pub name: &'static str,
    /// What the palette says about the word.
    pub description: &'static str,
}

/// What `/thinking` says beside a level: each named level's tradeoff,
/// the extremes included. The list is the same whatever the model
/// advertises, only which rows show changes.
pub fn thinking_description(effort: rhema_core::request::ThinkingEffort) -> &'static str {
    use rhema_core::request::ThinkingEffort;
    match effort {
        ThinkingEffort::Default => "the provider decides",
        ThinkingEffort::Minimal => "the least effort, the fastest answers",
        ThinkingEffort::Low => "less effort, faster answers, smaller problems",
        ThinkingEffort::Medium => "the default effort, adapted for most",
        ThinkingEffort::High => "the most effort, slower answers, bigger problems",
        ThinkingEffort::Max => "the most effort a model offers, slowest answers",
    }
}

/// The two states `/search` and `/decide` take.
const ON_OFF: &[Choice] = &[
    Choice {
        name: "on",
        description: "wire it for this profile",
    },
    Choice {
        name: "off",
        description: "leave it out; the providers stay stored",
    },
];

/// One row of the command table.
#[derive(Debug, Clone, Copy)]
pub struct CommandSpec {
    /// The name as typed, with the slash.
    pub name: &'static str,
    /// What it does, shown in the palette.
    pub description: &'static str,
    /// How the argument after the name is handled.
    pub argument: Argument,
    /// The implementation.
    pub handler: fn(&mut App, Option<&str>) -> Vec<Effect>,
}

/// Every command, in palette order. Aliases are separate rows sharing a
/// handler (`/exit`, `/quit`).
pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        name: "/model",
        description: "pick the model (type for suggestions)",
        argument: Argument::Optional,
        handler: model,
    },
    CommandSpec {
        name: "/switch",
        description: "switch model for this session only (not saved)",
        argument: Argument::Optional,
        handler: switch,
    },
    CommandSpec {
        name: "/profile",
        description: "switch profile (work, personal)",
        argument: Argument::Optional,
        handler: profile,
    },
    CommandSpec {
        name: "/sandbox",
        description: "where bash runs (an instance or a kind)",
        argument: Argument::Optional,
        handler: sandbox,
    },
    CommandSpec {
        name: "/thinking",
        description: "reasoning effort (type for suggestions)",
        argument: Argument::Levels,
        handler: thinking,
    },
    CommandSpec {
        name: "/search",
        description: "web search on or off",
        argument: Argument::Choice(ON_OFF),
        handler: search,
    },
    CommandSpec {
        name: "/decide",
        description: "decision models on or off",
        argument: Argument::Choice(ON_OFF),
        handler: decide,
    },
    CommandSpec {
        name: "/login",
        description: "re-login: provider, key, or server",
        argument: Argument::None,
        handler: login,
    },
    CommandSpec {
        name: "/settings",
        description: "providers, sandboxes, colors, skills, subagents, mcp, usage, about",
        argument: Argument::None,
        handler: settings,
    },
    CommandSpec {
        name: "/update",
        description: "install the newest rhema",
        argument: Argument::None,
        handler: update,
    },
    CommandSpec {
        name: "/clear",
        description: "fresh session",
        argument: Argument::None,
        handler: clear,
    },
    CommandSpec {
        name: "/new",
        description: "fresh session",
        argument: Argument::None,
        handler: clear,
    },
    CommandSpec {
        name: "/retry",
        description: "re-send the failed turn",
        argument: Argument::None,
        handler: retry,
    },
    CommandSpec {
        name: "/resume",
        description: "continue a saved session",
        argument: Argument::None,
        handler: resume,
    },
    CommandSpec {
        name: "/r",
        description: "continue a saved session",
        argument: Argument::None,
        handler: resume,
    },
    CommandSpec {
        name: "/skills",
        description: "skills on and off (the Skills page)",
        argument: Argument::None,
        handler: skills,
    },
    CommandSpec {
        name: "/subagents",
        description: "configure subagent limits and default model",
        argument: Argument::None,
        handler: subagents,
    },
    CommandSpec {
        name: "/mcp",
        description: "this session's MCP servers (add, mute, remove)",
        argument: Argument::None,
        handler: mcp,
    },
    CommandSpec {
        name: "/system",
        description: "the system prompt in use",
        argument: Argument::None,
        handler: system,
    },
    CommandSpec {
        name: "/exit",
        description: "quit",
        argument: Argument::None,
        handler: exit,
    },
    CommandSpec {
        name: "/quit",
        description: "quit",
        argument: Argument::None,
        handler: exit,
    },
];

/// The outcome of parsing one chat input. Deliberately not `Eq`: the
/// command variant carries the row, and function pointers compare by
/// identity, not meaning.
#[derive(Debug, Clone)]
pub enum Parsed {
    /// Not a slash input, a prompt for the model.
    Prompt(String),
    /// A table command, with its argument when one was typed.
    Command {
        /// The row this input resolved to.
        spec: &'static CommandSpec,
        /// The argument after the name, when present.
        argument: Option<String>,
    },
    /// A slash input no row matches; the caller declines it in-band.
    Unknown(String),
}

/// Splits a slash input into the command name and the argument after it.
fn split(input: &str) -> (&str, Option<&str>) {
    let body = &input[1..];
    match body.split_once(' ') {
        Some((name, argument)) => (name, Some(argument.trim())),
        None => (body, None),
    }
}

/// Parses one chat input through the table.
pub fn parse(input: &str) -> Parsed {
    // A command is one line: a multi-line prompt that happens to start
    // with a slash is prose, not a command.
    if !input.starts_with('/') || input.contains('\n') {
        return Parsed::Prompt(input.to_owned());
    }
    let (name, argument) = split(input);
    match COMMANDS.iter().find(|spec| &spec.name[1..] == name) {
        Some(spec) => match (spec.argument, argument) {
            (Argument::None, Some(_)) => Parsed::Unknown(input.to_owned()),
            (Argument::Optional, argument)
            | (Argument::Choice(_), argument)
            | (Argument::Levels, argument) => Parsed::Command {
                spec,
                argument: argument.map(|a| a.to_owned()).filter(|a| !a.is_empty()),
            },
            (Argument::None, None) => Parsed::Command {
                spec,
                argument: None,
            },
        },
        None => Parsed::Unknown(input.to_owned()),
    }
}

/// The palette's candidates for an input: the table rows whose name starts
/// with the typed token. An exact name leads, so `/r` opens resume instead
/// of stopping on `/retry`, the earlier row its prefix also matches.
pub fn candidates(input: &str) -> Vec<&'static CommandSpec> {
    if !input.starts_with('/') || input.contains('\n') {
        return Vec::new();
    }
    let needle = input.to_lowercase();
    let mut rows: Vec<&'static CommandSpec> = COMMANDS
        .iter()
        .filter(|spec| spec.name.starts_with(&needle))
        .collect();
    rows.sort_by_key(|spec| spec.name != needle);
    // A lone exact no-argument name is already the whole command, so
    // there is nothing left to complete and the palette closes. A
    // prefix that also names siblings keeps its rows (`/r` still lists
    // `/retry` and `/resume`), and an argument command keeps its row so
    // tab can open the argument list.
    if rows.len() == 1
        && rows[0].name == needle.as_str()
        && matches!(rows[0].argument, Argument::None)
    {
        rows.clear();
    }
    rows
}

/// Runs the parsed command through its row's handler. Unknown inputs are
/// declined in-band; prompts never reach here (the chat submit path keeps
/// them).
pub fn dispatch(app: &mut App, input: &str) -> Vec<Effect> {
    match parse(input) {
        Parsed::Command { spec, argument } => (spec.handler)(app, argument.as_deref()),
        Parsed::Unknown(name) => {
            app.unknown_command(&name);
            Vec::new()
        }
        Parsed::Prompt(_) => Vec::new(),
    }
}

// --- Handlers ---
// Private on purpose: an unregistered handler is dead code and fails the
// `-D warnings` build, which is what keeps the table complete.

fn model(app: &mut App, argument: Option<&str>) -> Vec<Effect> {
    if app.turn.running {
        app.push_notice("a turn is running; /model waits for it to finish");
        return Vec::new();
    }
    match argument {
        None => app.open_model_settings(),
        Some(needle) => app.choose_model_by_id(needle),
    }
}

/// `/switch` opens the full-screen picker in its session mode: the pick
/// re-resolves the backend and rebuilds the agent, and the profile keeps
/// its stored model. `/model` persists, so it lives on the settings'
/// Models page instead.
fn switch(app: &mut App, argument: Option<&str>) -> Vec<Effect> {
    if app.turn.running {
        app.push_notice("a turn is running; /switch waits for it to finish");
        return Vec::new();
    }
    match argument {
        Some(needle) => app.choose_session_model_by_id(needle),
        None => app.open_picker(),
    }
}

fn retry(app: &mut App, _argument: Option<&str>) -> Vec<Effect> {
    if app.turn.running {
        app.push_notice("a turn is running; /retry waits for it to finish");
        return Vec::new();
    }
    if app.assembling.is_some() {
        app.push_notice("a sandbox is being stood up; /retry waits for it");
        return Vec::new();
    }
    // The subagent half first: jobs the network killed re-run under
    // their own ids, whether or not the parent turn has an offer up,
    // a job can die to an outage the parent turn survived. The restart
    // runs before the turn so the retried turn's start-of-turn drain
    // never announces the stale failures the restart just retired.
    let restarted: Vec<String> = app
        .subagents
        .as_ref()
        .map(|handle| {
            handle
                .restart_failed_jobs()
                .into_iter()
                .map(|job| format!("{} ({})", job.name, job.id))
                .collect()
        })
        .unwrap_or_default();
    if !restarted.is_empty() {
        let count = if restarted.len() == 1 {
            "1 subagent".to_owned()
        } else {
            format!("{} subagents", restarted.len())
        };
        app.push_notice(&format!(
            "restarted {count} after network failures: {}",
            restarted.join(", ")
        ));
    }
    if !app.retryable {
        if restarted.is_empty() {
            app.push_notice("no failed turn to retry");
        }
        return Vec::new();
    }
    // The offer survives a model or instance switch on purpose; a
    // keyless landing cannot run anything. The wording mirrors the
    // submit path's.
    if app.agent.is_none() {
        if app.provider.is_none() {
            app.push_notice("this profile has no API key; /login to add one");
        } else {
            app.push_notice("no model on this profile; /model to pick one");
        }
        return Vec::new();
    }
    // The retry rides no input: the history already holds the failed
    // turn's prompt and everything committed before the failure. The
    // notice is the record that a fresh block of output belongs to the
    // retry, not the failed attempt.
    app.transcript.push_notice("retrying");
    app.turn.running = true;
    app.turn.started_at = Some(std::time::Instant::now());
    app.error = None;
    app.retryable = false;
    app.turn.decline_all = false;
    vec![Effect::RetryTurn]
}

fn resume(app: &mut App, _argument: Option<&str>) -> Vec<Effect> {
    if app.turn.running {
        app.push_notice("a turn is running; /resume waits for it to finish");
        return Vec::new();
    }
    app.open_resume()
}

fn skills(app: &mut App, _argument: Option<&str>) -> Vec<Effect> {
    // The interactive page, not a transcript listing: skills are
    // toggled, not read.
    app.open_settings_at(crate::screens::SettingsSection::Skills);
    Vec::new()
}

fn mcp(app: &mut App, _argument: Option<&str>) -> Vec<Effect> {
    // The settings page, not a listing: adding, muting, and removing
    // all live there.
    app.open_settings_at(crate::screens::SettingsSection::Mcp);
    Vec::new()
}

fn system(app: &mut App, _argument: Option<&str>) -> Vec<Effect> {
    // The owned copy ends the borrow before the transcript grows.
    let prompt: Option<String> = app
        .agent
        .as_ref()
        .and_then(|agent| agent.system().map(str::to_owned));
    match prompt {
        Some(prompt) => app.show_system_prompt(&prompt),
        None => app.push_notice("no agent yet; /system shows the prompt once one exists"),
    }
    Vec::new()
}

fn profile(app: &mut App, argument: Option<&str>) -> Vec<Effect> {
    match argument {
        Some(name) => {
            app.switch_profile(name);
            Vec::new()
        }
        None => app.open_profile_picker(),
    }
}

fn sandbox(app: &mut App, argument: Option<&str>) -> Vec<Effect> {
    match argument {
        Some(kind) => app.choose_sandbox_by_name(kind),
        None => {
            // The settings Sandbox page, not a picker of its own:
            // choosing and adding an instance both live there.
            app.open_settings_at(crate::screens::SettingsSection::Sandbox);
            Vec::new()
        }
    }
}

fn thinking(app: &mut App, argument: Option<&str>) -> Vec<Effect> {
    use rhema_core::request::ThinkingEffort;

    let Some(text) = argument else {
        app.push_notice(&format!(
            "usage: /thinking {}",
            app.thinking_levels()
                .iter()
                .map(|level| level.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
        return Vec::new();
    };
    match ThinkingEffort::parse(text) {
        Some(effort) => {
            app.set_thinking(effort);
            Vec::new()
        }
        None => {
            app.push_notice(&format!("unknown effort {text:?}"));
            Vec::new()
        }
    }
}

fn search(app: &mut App, argument: Option<&str>) -> Vec<Effect> {
    match argument {
        Some("on") => app.set_websearch_enabled(true),
        Some("off") => app.set_websearch_enabled(false),
        Some(other) => app.push_notice(&format!(
            "unknown state {other:?}; use /search on or /search off"
        )),
        None => app.open_settings_at(crate::screens::SettingsSection::WebSearch),
    }
    Vec::new()
}

fn decide(app: &mut App, argument: Option<&str>) -> Vec<Effect> {
    match argument {
        Some("on") => app.set_decision_enabled(true),
        Some("off") => app.set_decision_enabled(false),
        Some(other) => app.push_notice(&format!(
            "unknown state {other:?}; use /decide on or /decide off"
        )),
        None => app.open_settings_at(crate::screens::SettingsSection::Decision),
    }
    Vec::new()
}

fn login(app: &mut App, _argument: Option<&str>) -> Vec<Effect> {
    // The login flow lives on the settings' Providers page now.
    app.open_settings_at(crate::screens::SettingsSection::Providers);
    vec![Effect::FetchProviderUsage]
}

fn settings(app: &mut App, _argument: Option<&str>) -> Vec<Effect> {
    app.open_settings_at(crate::screens::SettingsSection::Providers);
    vec![Effect::FetchProviderUsage]
}

/// `/update` runs the flow the settings' Update page runs: the check
/// when this session has no answer yet, then the install of the newer
/// release it finds. `rhema update` is the same flow outside the TUI.
fn update(app: &mut App, _argument: Option<&str>) -> Vec<Effect> {
    app.start_update()
}

fn subagents(app: &mut App, _argument: Option<&str>) -> Vec<Effect> {
    app.open_settings_at(crate::screens::SettingsSection::Subagents);
    Vec::new()
}

fn clear(app: &mut App, _argument: Option<&str>) -> Vec<Effect> {
    app.clear_session();
    Vec::new()
}

fn exit(app: &mut App, _argument: Option<&str>) -> Vec<Effect> {
    app.should_quit = true;
    Vec::new()
}

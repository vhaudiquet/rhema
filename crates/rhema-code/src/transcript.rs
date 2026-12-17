//! The chat transcript: UI-side lines built from the session history and
//! the engine's streaming events.
//!
//! The transcript is a projection, not state: `HostAgent::session` stays
//! the single source of truth, and rebuilding from history after a resume
//! or a model switch must render the same lines the live stream produced
//! (within the summary/truncation rules).

use crate::paste::PasteSpan;
use rhema_core::{Content, Image, Message, Role};
// The one truncation rule, shared with the session store's picker rows.
use rhema_session_store::truncate_chars;

use crate::events::OwnedEvent;

/// Width at which a tool-call argument echo is cut.
/// Lines of pretty-printed JSON shown in the approval modal before cutting.
pub const ARGS_MAX_LINES: usize = 12;
/// Characters of pretty-printed JSON shown in the approval modal before
/// cutting.
pub const ARGS_MAX_CHARS: usize = 400;

/// One renderable line of the chat transcript.
#[derive(Debug, Clone, PartialEq)]
pub enum Line {
    /// A user prompt: its plain text (paste payloads in place), the
    /// chips the frontend recorded for it, and the images that rode
    /// beside it.
    User {
        /// The prompt's text, payloads in place.
        text: String,
        /// The images the prompt carried, in submission order.
        images: Vec<Image>,
        /// The paste spans the message's `rhema-code` annotation
        /// records, in prompt order; the transcript draws each as a
        /// chip instead of the payload.
        pastes: Vec<PasteSpan>,
    },
    /// Assistant text; streamed deltas merge into these lines.
    Assistant(String),
    /// A tool invocation and, once it resolved, its outcome, one line.
    ToolCall {
        /// The call's correlation id, matching the result event.
        id: String,
        /// The tool's name.
        name: String,
        /// The accumulated raw JSON argument text; described at render
        /// time.
        args: String,
        /// `None` while the call runs, then the outcome.
        ok: Option<bool>,
        /// The process exit code of command tools; `None` otherwise.
        code: Option<i32>,
        /// The job id a background `subagent` start result named.
        job_id: Option<String>,
    },
    /// A session notification: a background job or a subagent finish,
    /// delivered to the model and recorded as its own card, not user
    /// input, and dropped by a rebuild like a notice.
    Notification(String),
    /// A UI notice (model switched, turn declined, ...).
    Notice(String),
    /// A system-generated markdown block: rendered as markdown, but not
    /// part of the session history, a rebuild drops it, like a notice.
    Markdown(String),
}

/// The transcript: lines in stream order.
#[derive(Debug, Clone)]
pub struct Transcript {
    lines: Vec<Line>,
    /// The smallest index of any line whose content changed after the
    /// line was created, a streamed tail extending it, an argument
    /// fragment landing on it, a result marking it. Appends do not
    /// count. `usize::MAX` for a transcript grown only by appends, where
    /// every existing line is untouchable; `0` after a wholesale
    /// rebuild, where no line is trusted. The transcript render caches
    /// wrapped rows per block, and this is what decides a block still
    /// holds.
    dirty_from: usize,
}

impl Default for Transcript {
    fn default() -> Self {
        Self {
            lines: Vec::new(),
            dirty_from: usize::MAX,
        }
    }
}

impl Transcript {
    /// An empty transcript.
    pub fn new() -> Self {
        Self::default()
    }

    /// The smallest index of any line mutated in place since creation
    /// (`usize::MAX` when none was): the render cache's validity bound.
    pub fn dirty_from(&self) -> usize {
        self.dirty_from
    }

    /// Records that the line at `index` changed in place.
    fn mutated(&mut self, index: usize) {
        self.dirty_from = self.dirty_from.min(index);
    }

    /// Lifts the dirty watermark. The transcript render calls this
    /// once its pass has re-drawn every block from the watermark on:
    /// the cache now matches the lines as they stand, and only a later
    /// in-place mutation reopens the range. Without the lift, the
    /// watermark of one streamed token pinned the session's whole tail
    /// to a re-parse on every frame, turns after it ended included.
    pub fn clear_dirty(&mut self) {
        self.dirty_from = usize::MAX;
    }

    /// Rebuilds the transcript from a session history, the resume /
    /// model-switch path. Must produce the same lines the live stream
    /// would have.
    pub fn from_history(history: &[Message]) -> Self {
        let mut transcript = Self::default();
        for message in history {
            match message.role {
                Role::User => {
                    let text = message
                        .content
                        .iter()
                        .filter_map(|content| match content {
                            Content::Text(text) => Some(text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    let images = message
                        .content
                        .iter()
                        .filter_map(|content| match content {
                            Content::Image(image) => Some(image.clone()),
                            _ => None,
                        })
                        .collect();
                    transcript.push_user_with(&text, images, crate::paste::spans(message));
                }
                Role::Assistant => {
                    for content in &message.content {
                        match content {
                            Content::Text(text) => transcript.append_assistant(text),
                            Content::ToolCall(call) => {
                                transcript.lines.push(Line::ToolCall {
                                    id: call.id.clone(),
                                    name: call.name.clone(),
                                    args: call.args.to_string(),
                                    ok: None,
                                    code: None,
                                    job_id: None,
                                });
                            }
                            // Results live in Tool-role messages, never in
                            // assistant content.
                            Content::ToolResult(_) => {}
                            // Assistant turns carry no image blocks.
                            Content::Image(_) => {}
                            // Nor a kind this build does not render.
                            _ => {}
                        }
                    }
                }
                Role::Tool => {
                    for content in &message.content {
                        if let Content::ToolResult(result) = content
                            && let Some(Line::ToolCall {
                                name,
                                ok,
                                code,
                                job_id,
                                ..
                            }) = transcript.lines.iter_mut().rev().find(|line| {
                                matches!(line, Line::ToolCall {
                                    id: line_id, ok: None, ..
                                } if *line_id == result.id)
                            })
                        {
                            let named = (name == "subagent" && !result.is_error)
                                .then(|| result_job_id(&result.content))
                                .flatten();
                            *ok = Some(!result.is_error);
                            *code = result.code;
                            *job_id = named;
                        }
                    }
                }
                Role::System => {}
            }
        }
        // A rebuilt transcript's lines were created just now and have
        // mutated nowhere since, so the watermark starts clean and
        // appends keep it clean; in-place edits move it from here on.
        // The stale cache a rebuild leaves behind is retired by the
        // render's generation check, not by a distrust of these lines.
        transcript.dirty_from = usize::MAX;
        transcript
    }

    /// The lines, in stream order.
    pub fn lines(&self) -> &[Line] {
        &self.lines
    }

    /// Whether nothing has been said yet.
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// Adds the line for a submitted user prompt with no chips.
    pub fn push_user(&mut self, text: &str, images: Vec<Image>) {
        self.push_user_with(text, images, Vec::new());
    }

    /// Adds the line for a submitted user prompt: its plain text, the
    /// images beside it, and the paste spans its chips stand for.
    pub fn push_user_with(&mut self, text: &str, images: Vec<Image>, pastes: Vec<PasteSpan>) {
        self.lines.push(Line::User {
            text: text.to_owned(),
            images,
            pastes,
        });
    }

    /// Adds a UI notice line.
    pub fn push_notice(&mut self, text: &str) {
        self.lines.push(Line::Notice(text.to_owned()));
    }

    /// Adds a session notification line: the card a job or subagent
    /// finish renders as.
    pub fn push_notification(&mut self, text: &str) {
        self.lines.push(Line::Notification(text.to_owned()));
    }

    /// Adds a system-generated markdown block.
    pub fn push_markdown(&mut self, text: String) {
        self.lines.push(Line::Markdown(text));
    }

    /// Folds one streaming event into the lines.
    pub fn apply(&mut self, event: &OwnedEvent) {
        match event {
            OwnedEvent::StepStart { .. } => {}
            // Reasoning is ephemeral: it renders live in the status strip
            // and never lands in the transcript or the session history.
            OwnedEvent::ThinkingDelta(_) => {}
            // A running command's output is ephemeral the same way: the
            // strip previews it, and the whole text lands with the
            // result.
            OwnedEvent::ToolOutputDelta { .. } => {}
            // A streaming tool's status feeds the live line, not the
            // transcript.
            OwnedEvent::ToolStatus { .. } => {}
            // The running usage tally feeds the footer gauge, not the
            // transcript; the step's final usage rides `StepEnd`.
            OwnedEvent::Usage(_) => {}
            // A retry wait is the status strip's countdown, not a
            // transcript line; a recovery or the final error tells the
            // story worth keeping.
            OwnedEvent::RetryWait { .. } => {}
            OwnedEvent::TextDelta(delta) => self.append_assistant(delta),
            OwnedEvent::ToolCallStart { id, name } => {
                self.lines.push(Line::ToolCall {
                    id: id.clone(),
                    name: name.clone(),
                    args: String::new(),
                    ok: None,
                    code: None,
                    job_id: None,
                });
            }
            OwnedEvent::ToolCallArgsDelta { id, delta } => {
                // The id picks the line: providers may interleave the
                // fragments of parallel calls, so the last line is only
                // the fast path, never the answer.
                let last_is_target = matches!(
                    self.lines.last(),
                    Some(Line::ToolCall { id: line_id, .. }) if *line_id == *id
                );
                let target = if last_is_target {
                    Some(self.lines.len() - 1)
                } else {
                    self.lines.iter().rposition(|line| {
                        matches!(line, Line::ToolCall {
                            id: line_id, ok: None, ..
                        } if *line_id == *id)
                    })
                };
                if let Some(index) = target
                    && let Some(Line::ToolCall { args, .. }) = self.lines.get_mut(index)
                {
                    args.push_str(delta);
                    self.mutated(index);
                }
            }
            OwnedEvent::ToolResult {
                id,
                content,
                is_error,
                code,
            } => {
                // Calls resolve sequentially, but match by id so a late
                // result cannot mark the wrong line; without a match, the
                // newest unresolved call takes it.
                let has_call = self.lines.iter().rev().any(|line| {
                    matches!(
                        line,
                        Line::ToolCall { id: line_id, ok: None, .. }
                            if *line_id == *id
                    )
                });
                let target = if has_call {
                    self.lines.iter().rposition(|line| {
                        matches!(
                            line,
                            Line::ToolCall { id: line_id, ok: None, .. }
                                if *line_id == *id
                        )
                    })
                } else {
                    self.lines
                        .iter()
                        .rposition(|line| matches!(line, Line::ToolCall { ok: None, .. }))
                };
                if let Some(index) = target
                    && let Some(Line::ToolCall {
                        name,
                        ok,
                        code: line_code,
                        job_id,
                        ..
                    }) = self.lines.get_mut(index)
                {
                    let named = (name == "subagent" && !*is_error)
                        .then(|| result_job_id(content))
                        .flatten();
                    *ok = Some(!*is_error);
                    *line_code = *code;
                    *job_id = named;
                    self.mutated(index);
                }
            }
            OwnedEvent::StepEnd { .. } => {}
        }
    }

    /// Appends streamed text: deltas continue the last assistant line,
    /// newlines open a new one. Text after a tool-call line opens a fresh
    /// assistant line.
    fn append_assistant(&mut self, delta: &str) {
        for (i, segment) in delta.split('\n').enumerate() {
            if i > 0 {
                self.lines.push(Line::Assistant(String::new()));
            }
            if segment.is_empty() {
                continue;
            }
            if let Some(Line::Assistant(text)) = self.lines.last_mut() {
                text.push_str(segment);
                self.mutated(self.lines.len() - 1);
            } else {
                self.lines.push(Line::Assistant(segment.to_owned()));
            }
        }
    }
}

/// A text as one display row: every control character becomes a space.
/// A terminal drops control glyphs when it draws, so a newline left in
/// a span joins the words around it; the spaces keep the width math
/// honest and the words apart.
pub(crate) fn one_row(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// The job id a background `subagent` start result names: the tool
/// answers `started a subagent as job-3 in the background...`, and the
/// row shows that id beside the model. Any other result names none.
fn result_job_id(content: &str) -> Option<String> {
    let rest = content.strip_prefix("started a subagent as ")?;
    rest.split_whitespace().next().map(str::to_owned)
}

/// The shell command of a bash call with its newlines intact, so the
/// intent filter sees statement boundaries instead of operands. Display
/// code flattens the command separately through [`one_row`].
pub(crate) fn bash_command(args: &str) -> Option<String> {
    let parsed: serde_json::Value = serde_json::from_str(args).ok()?;
    parsed
        .get("command")
        .and_then(|value| value.as_str())
        .map(str::to_owned)
}

/// A human description of a tool call for its transcript line: the built-in
/// tools map to intent plus the argument that matters; unknown tools fall
/// back to their name. Called at render time, so a streaming call's
/// description fills in as its arguments arrive.
pub fn describe(name: &str, args: &str) -> String {
    let parsed: serde_json::Value = serde_json::from_str(args).unwrap_or(serde_json::Value::Null);
    let arg = |key: &str| parsed.get(key).and_then(|value| value.as_str());
    match name {
        // The shell command renders bare and in full: the transcript
        // cuts it at the terminal's width, not at an arbitrary count.
        // [`one_row`] keeps a heredoc's newlines from joining words.
        "bash" | "run_command" => match arg("command") {
            Some(command) => one_row(command),
            None => "(no command)".to_owned(),
        },
        // A subagent call reads as delegation: the task's first line,
        // a whole prompt would drown the row.
        "subagent" => match arg("prompt").and_then(|p| p.lines().next()) {
            Some(head) => one_row(head),
            None => "(no prompt)".to_owned(),
        },
        // A zoom call opens an address in the log: the id and n it
        // asks for, then the byte offset when it pages. Without an id
        // the arguments are still streaming, so the name stands alone.
        "zoom" => {
            let number = |key: &str| parsed.get(key).and_then(|value| value.as_u64());
            match number("id") {
                Some(id) => {
                    let mut out = match number("n") {
                        Some(n) => format!("zoom({id}, {n})"),
                        None => format!("zoom({id})"),
                    };
                    if let Some(at) = number("at") {
                        out.push_str(&format!(" at {at}"));
                    }
                    out
                }
                None => "zoom".to_owned(),
            }
        }
        other => other.to_owned(),
    }
}

/// Cuts `text` to at most `max` terminal cells, appending `…` when cut;
/// counts display width, so a wide glyph never overflows the budget.
pub fn truncate_width(text: &str, max: usize) -> String {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    if max == 0 {
        return String::new();
    }
    if text.width() <= max {
        return text.to_owned();
    }
    let budget = max - 1; // the ellipsis takes the last cell
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = c.width().unwrap_or(0);
        if used + w > budget {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('\u{2026}');
    out
}

/// Args as pretty JSON for the approval modal, cut to `max_lines` lines and
/// `max_chars` characters with a marker appended when anything was cut.
pub fn pretty_args(args: &serde_json::Value) -> String {
    let pretty = serde_json::to_string_pretty(args).unwrap_or_else(|_| args.to_string());
    let mut joined: String = pretty
        .lines()
        .take(ARGS_MAX_LINES)
        .collect::<Vec<_>>()
        .join("\n");
    if joined.chars().count() > ARGS_MAX_CHARS {
        joined = truncate_chars(&joined, ARGS_MAX_CHARS);
        joined.push_str("\n\u{2026}[truncated]");
    } else if pretty.lines().count() > ARGS_MAX_LINES {
        joined.push_str("\n\u{2026}[truncated]");
    }
    joined
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::OwnedEvent;
    use rhema_core::{Role, StopReason, Usage};
    use serde_json::json;

    fn call(id: &str, name: &str) -> rhema_core::ToolCall {
        rhema_core::ToolCall {
            id: id.into(),
            name: name.into(),
            args: json!({ "command": "cat notes.txt" }),
            provider_data: serde_json::Value::Null,
        }
    }

    #[test]
    fn text_deltas_merge_into_one_assistant_line() {
        let mut transcript = Transcript::new();
        transcript.apply(&OwnedEvent::TextDelta("Hel".into()));
        transcript.apply(&OwnedEvent::TextDelta("lo".into()));
        assert_eq!(transcript.lines(), &[Line::Assistant("Hello".into())]);
    }

    #[test]
    fn newlines_open_new_assistant_lines() {
        let mut transcript = Transcript::new();
        transcript.apply(&OwnedEvent::TextDelta("a\nbb".into()));
        transcript.apply(&OwnedEvent::TextDelta("\n".into()));
        transcript.apply(&OwnedEvent::TextDelta("c".into()));
        assert_eq!(
            transcript.lines(),
            &[
                Line::Assistant("a".into()),
                Line::Assistant("bb".into()),
                Line::Assistant("c".into()),
            ]
        );
    }

    #[test]
    fn tool_call_lines_accumulate_args_and_results_follow() {
        let mut transcript = Transcript::new();
        transcript.apply(&OwnedEvent::ToolCallStart {
            id: "c1".into(),
            name: "bash".into(),
        });
        transcript.apply(&OwnedEvent::ToolCallArgsDelta {
            id: "c1".into(),
            delta: "{\"comm".into(),
        });
        transcript.apply(&OwnedEvent::ToolCallArgsDelta {
            id: "c1".into(),
            delta: "and".into(),
        });
        transcript.apply(&OwnedEvent::ToolResult {
            id: "c1".into(),
            content: "wrote notes.txt (3 bytes)\nsecond line".into(),
            is_error: false,
            code: Some(0),
        });
        assert_eq!(
            transcript.lines(),
            &[Line::ToolCall {
                id: "c1".into(),
                name: "bash".into(),
                args: "{\"command".into(),
                ok: Some(true),
                code: Some(0),
                job_id: None,
            }]
        );
    }

    #[test]
    fn interleaved_args_land_on_their_own_call() {
        // The wire formats let a server interleave the fragments of
        // parallel calls; the id, not the line order, decides.
        let mut transcript = Transcript::new();
        transcript.apply(&OwnedEvent::ToolCallStart {
            id: "c1".into(),
            name: "bash".into(),
        });
        transcript.apply(&OwnedEvent::ToolCallStart {
            id: "c2".into(),
            name: "bash".into(),
        });
        transcript.apply(&OwnedEvent::ToolCallArgsDelta {
            id: "c2".into(),
            delta: "{\"command\":\"second\"".into(),
        });
        transcript.apply(&OwnedEvent::ToolCallArgsDelta {
            id: "c1".into(),
            delta: "{\"command\":\"first\"}".into(),
        });
        assert_eq!(
            transcript.lines(),
            &[
                Line::ToolCall {
                    id: "c1".into(),
                    name: "bash".into(),
                    args: "{\"command\":\"first\"}".into(),
                    ok: None,
                    code: None,
                    job_id: None,
                },
                Line::ToolCall {
                    id: "c2".into(),
                    name: "bash".into(),
                    args: "{\"command\":\"second\"".into(),
                    ok: None,
                    code: None,
                    job_id: None,
                },
            ]
        );
    }

    #[test]
    fn text_after_a_tool_call_opens_a_fresh_assistant_line() {
        let mut transcript = Transcript::new();
        transcript.apply(&OwnedEvent::TextDelta("before".into()));
        transcript.apply(&OwnedEvent::ToolCallStart {
            id: "c1".into(),
            name: "bash".into(),
        });
        transcript.apply(&OwnedEvent::ToolResult {
            id: "c1".into(),
            content: "src".into(),
            is_error: false,
            code: Some(0),
        });
        transcript.apply(&OwnedEvent::TextDelta("after".into()));
        assert_eq!(
            transcript.lines(),
            &[
                Line::Assistant("before".into()),
                Line::ToolCall {
                    id: "c1".into(),
                    name: "bash".into(),
                    args: String::new(),
                    ok: Some(true),
                    code: Some(0),
                    job_id: None,
                },
                Line::Assistant("after".into()),
            ]
        );
    }

    #[test]
    fn thinking_deltas_never_land_in_the_transcript() {
        let mut transcript = Transcript::new();
        transcript.apply(&OwnedEvent::ThinkingDelta("hmm".into()));
        transcript.apply(&OwnedEvent::TextDelta("answer".into()));
        assert_eq!(transcript.lines(), &[Line::Assistant("answer".into())]);
    }

    #[test]
    fn step_events_are_invisible_but_harmless() {
        let mut transcript = Transcript::new();
        transcript.apply(&OwnedEvent::StepStart { iteration: 0 });
        transcript.apply(&OwnedEvent::StepEnd {
            usage: Usage {
                cost_usd: None,
                input_tokens: 3,
                output_tokens: 2,
                cached_input_tokens: 1,
            },
            stop_reason: StopReason::EndTurn,
        });
        assert!(transcript.is_empty());
    }

    #[test]
    fn from_history_rebuilds_what_the_stream_produced() {
        let mut streamed = Transcript::new();
        streamed.push_user("fix it", Vec::new());
        streamed.apply(&OwnedEvent::TextDelta("on it".into()));
        streamed.apply(&OwnedEvent::ToolCallStart {
            id: "c1".into(),
            name: "bash".into(),
        });
        streamed.apply(&OwnedEvent::ToolCallArgsDelta {
            id: "c1".into(),
            delta: "{\"command\":\"cat notes.txt\"}".into(),
        });
        streamed.apply(&OwnedEvent::ToolResult {
            id: "c1".into(),
            content: "file body".into(),
            is_error: false,
            code: Some(0),
        });

        let history = vec![
            Message::text(Role::User, "fix it"),
            Message {
                annotations: Default::default(),
                role: Role::Assistant,
                content: vec![
                    Content::Text("on it".into()),
                    Content::ToolCall(call("c1", "bash")),
                ],
            },
            Message {
                annotations: Default::default(),
                role: Role::Tool,
                content: vec![Content::ToolResult(
                    rhema_core::ToolResult::success("c1", "file body").with_code(0),
                )],
            },
        ];
        let rebuilt = Transcript::from_history(&history);
        assert_eq!(rebuilt.lines(), streamed.lines());
    }

    /// A background subagent start result names the job it minted, and
    /// both the live stream and a history rebuild put that id on the
    /// call's own line.
    #[test]
    fn a_subagent_start_result_names_its_job_in_the_line() {
        let mut streamed = Transcript::new();
        streamed.apply(&OwnedEvent::ToolCallStart {
            id: "c1".into(),
            name: "subagent".into(),
        });
        streamed.apply(&OwnedEvent::ToolCallArgsDelta {
            id: "c1".into(),
            delta: r#"{"prompt":"explore","model":"m"}"#.into(),
        });
        let result = "started a subagent as job-1 in the background. When its report is announced";
        streamed.apply(&OwnedEvent::ToolResult {
            id: "c1".into(),
            content: result.into(),
            is_error: false,
            code: None,
        });
        assert_eq!(
            streamed.lines(),
            &[Line::ToolCall {
                id: "c1".into(),
                name: "subagent".into(),
                args: r#"{"prompt":"explore","model":"m"}"#.into(),
                ok: Some(true),
                code: None,
                job_id: Some("job-1".into()),
            }]
        );

        let history = vec![
            Message {
                annotations: Default::default(),
                role: Role::Assistant,
                content: vec![Content::ToolCall(rhema_core::ToolCall {
                    id: "c1".into(),
                    name: "subagent".into(),
                    args: json!({ "prompt": "explore", "model": "m" }),
                    provider_data: serde_json::Value::Null,
                })],
            },
            Message {
                annotations: Default::default(),
                role: Role::Tool,
                content: vec![Content::ToolResult(rhema_core::ToolResult::success(
                    "c1", result,
                ))],
            },
        ];
        let rebuilt = Transcript::from_history(&history);
        assert_eq!(rebuilt.lines(), streamed.lines());
    }

    /// A submitted paste travels as plain text plus a span annotation; a
    /// resume rebuild reads the same line the live stream pushed, so the
    /// chip survives across sessions.
    #[test]
    fn a_paste_with_spans_rebuilds_identically() {
        let payload = "l1\nl2\nl3\nl4";
        let text = format!("look at {payload}");
        let spans = vec![PasteSpan {
            start: "look at ".len(),
            end: "look at ".len() + payload.len(),
            lines: 4,
        }];
        let mut streamed = Transcript::new();
        streamed.push_user_with(&text, Vec::new(), spans.clone());
        let mut message = Message::text(Role::User, text.clone());
        crate::paste::annotate(&mut message, &spans);
        let rebuilt = Transcript::from_history(&[message]);
        assert_eq!(rebuilt.lines(), streamed.lines());
    }

    /// A session written before spans existed still rebuilds its chips:
    /// the loader migrates the embedded form into a span annotation.
    #[test]
    fn a_legacy_embedded_paste_rebuilds_as_a_chip() {
        let payload = "l1\nl2\nl3\nl4";
        let embedded = crate::paste::embed(
            &format!("look at {}", crate::paste::MARK),
            &[payload.to_owned()],
        );
        let mut message = Message::text(Role::User, embedded);
        crate::paste::migrate(std::slice::from_mut(&mut message));
        let text = format!("look at {payload}");
        assert_eq!(message.content, Message::text(Role::User, text).content);
        let rebuilt = Transcript::from_history(&[message]);
        match &rebuilt.lines()[0] {
            Line::User { pastes, .. } => assert_eq!(pastes.len(), 1),
            other => panic!("expected a user line, got {other:?}"),
        }
    }

    /// An image submitted beside the prompt rebuilds with its chip: a
    /// resume shows what was sent, not only what was typed.
    #[test]
    fn an_image_beside_the_prompt_rebuilds_identically() {
        let image = rhema_core::Image::new(rhema_core::ImageMediaType::Png, "aGVsbG8=");
        let mut streamed = Transcript::new();
        streamed.push_user("what is this?", vec![image.clone()]);
        let rebuilt = Transcript::from_history(&[Message::text_with_images(
            Role::User,
            "what is this?",
            vec![image],
        )]);
        assert_eq!(rebuilt.lines(), streamed.lines());
    }

    /// A prompt of images alone, an empty text beside them, rebuilds
    /// the same line the submit pushed.
    #[test]
    fn an_images_only_prompt_rebuilds_identically() {
        let image = rhema_core::Image::new(rhema_core::ImageMediaType::Jpeg, "d29ybGQ=");
        let mut streamed = Transcript::new();
        streamed.push_user("", vec![image.clone()]);
        let rebuilt =
            Transcript::from_history(&[Message::text_with_images(Role::User, "", vec![image])]);
        assert_eq!(rebuilt.lines(), streamed.lines());
    }

    #[test]
    fn a_failed_result_carries_the_error_mark() {
        let mut transcript = Transcript::new();
        transcript.apply(&OwnedEvent::ToolCallStart {
            id: "c1".into(),
            name: "bash".into(),
        });
        transcript.apply(&OwnedEvent::ToolResult {
            id: "c1".into(),
            content: "exit code 1".into(),
            is_error: true,
            code: Some(1),
        });
        assert_eq!(
            transcript.lines()[0],
            Line::ToolCall {
                id: "c1".into(),
                name: "bash".into(),
                args: String::new(),
                ok: Some(false),
                code: Some(1),
                job_id: None,
            }
        );
    }

    #[test]
    fn describe_shows_the_bash_command_bare() {
        assert_eq!(
            describe("bash", r#"{"command": "git status"}"#),
            "git status"
        );
        assert_eq!(describe("bash", "{}"), "(no command)");
        assert_eq!(describe("bash", "not json"), "(no command)");
        let long = "x".repeat(60);
        assert_eq!(
            describe("bash", &format!(r#"{{"command": "{long}"}}"#)),
            long,
            "the command passes through uncut; the row cuts it"
        );
    }

    #[test]
    fn describe_flattens_a_multiline_command_to_one_row() {
        assert_eq!(
            describe("bash", r#"{"command": "python3 - <<'EOF'\nprint(1)\nEOF"}"#),
            "python3 - <<'EOF' print(1) EOF",
            "newlines become the spaces ratatui would leave blank"
        );
    }

    #[test]
    fn truncate_width_counts_cells_not_chars() {
        use unicode_width::UnicodeWidthStr;
        assert_eq!(truncate_width("abcdef", 4), "abc\u{2026}");
        assert_eq!(truncate_width("abc", 10), "abc", "short text passes whole");
        assert_eq!(truncate_width("abc", 0), "");
        let cut = truncate_width("\u{65e5}\u{672c}\u{8a9e}\u{8a9e}\u{8a9e}", 5);
        assert_eq!(cut.width(), 5, "wide glyphs stay inside the budget: {cut}");
    }

    #[test]
    fn describe_falls_back_for_unknown_tools() {
        assert_eq!(describe("mystery", "{}"), "mystery");
    }

    #[test]
    fn a_zoom_call_reads_as_its_address() {
        assert_eq!(describe("zoom", r#"{"id": 3, "n": 2}"#), "zoom(3, 2)");
        assert_eq!(
            describe("zoom", r#"{"id": 3}"#),
            "zoom(3)",
            "an omitted n stays unshown"
        );
        assert_eq!(
            describe("zoom", r#"{"id": 3, "n": 1, "at": 4096}"#),
            "zoom(3, 1) at 4096",
            "a paging call carries its byte offset"
        );
        assert_eq!(
            describe("zoom", "{}"),
            "zoom",
            "no id yet: the arguments are still streaming"
        );
        assert_eq!(describe("zoom", "not json"), "zoom");
    }

    #[test]
    fn a_subagent_call_reads_as_delegation() {
        assert_eq!(
            describe(
                "subagent",
                r#"{"prompt": "fix the flaky test\nthen run the suite"}"#
            ),
            "fix the flaky test",
            "the prompt rides as its first line only"
        );
        assert_eq!(
            describe("subagent", r#"{"id": "job-1"}"#),
            "(no prompt)",
            "no prompt yet reads as the placeholder"
        );
        assert_eq!(describe("subagent", "{}"), "(no prompt)");
    }

    #[test]
    fn truncation_stays_on_a_char_boundary() {
        assert_eq!(truncate_chars("héllo wörld", 4), "hé\u{2026}");
    }

    #[test]
    fn truncation_with_a_zero_budget_cuts_to_nothing() {
        assert_eq!(truncate_chars("hello", 0), "");
        assert_eq!(truncate_chars("", 0), "");
    }

    #[test]
    fn pretty_args_cuts_by_lines_and_chars() {
        let args = json!({ "command": "echo hi" });
        assert_eq!(pretty_args(&args), "{\n  \"command\": \"echo hi\"\n}");

        let tall = json!({ "content": value_array() });
        let out = pretty_args(&tall);
        assert!(out.lines().count() <= ARGS_MAX_LINES + 1);
        assert!(out.ends_with("[truncated]"));

        let wide = json!({ "content": "héllo".repeat(300) });
        let out = pretty_args(&wide);
        assert!(out.ends_with("[truncated]"));
        assert!(out.contains("héllo"));
    }

    fn value_array() -> serde_json::Value {
        serde_json::Value::Array((0..100).map(|i| json!(i)).collect())
    }
}

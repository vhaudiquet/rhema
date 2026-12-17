//! Rendering only: maps the app state onto ratatui widgets. No logic,
//! every decision lives in [`crate::app`] and [`crate::screens`].

use crate::palette::Theme;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Padding, Paragraph};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::{App, Screen, SettingsHit};
use crate::screens::{Chip, ProviderCategory, SettingsSection, format_tokens};
use crate::transcript::pretty_args;
use rhema_core::Image;
use std::path::Path;

use dialogs::{
    render_approval_modal, render_confirm_quit, render_profile_picker, render_provider_followup,
    render_resume_picker,
};
use footer::render_footer;
use input::{input_rows, render_input};
use model_picker::render_picker;
use onboarding::render_onboarding;
use overlay::render_command_palette;
use pane::render_transcript;
use settings::render_settings;
use status::{job_lines, render_status, spinner_char, subagent_lines, thinking_rows};

pub(crate) mod chrome;

mod dialogs;
pub(crate) mod footer;
mod input;
mod model_picker;
mod onboarding;
mod overlay;
mod pane;
mod settings;
mod status;
#[cfg(test)]
mod tests;
mod tool_summary;

/// One piece of a prompt card: the sprite that draws there and the
/// cell rect it covers. The transcript render re-states them every
/// frame; the runner diffs them against the graphics layer's
/// placements, the way it diffs the logo's rect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BubblePiece {
    /// The sprite the piece draws: a corner arc or one of the
    /// half-cell-padded edge strips ([`crate::term_image::Edge`]).
    pub(crate) sprite: u32,
    /// The piece's screen column (zero-based).
    pub(crate) col: u16,
    /// The piece's screen row (zero-based).
    pub(crate) row: u16,
    /// The piece's width in cells.
    pub(crate) cols: u16,
    /// The piece's height in cells.
    pub(crate) rows: u16,
    /// The placement's stable id: a piece keeps its slot across
    /// frames, and the runner moves a placement by restating it,
    /// the protocol replaces a placement that reuses the image and
    /// placement ids, so a scrolled card never deletes anything.
    pub(crate) slot: u16,
}

/// The transcript render's cache: the wrapped rows of whole blocks. A
/// cached block still holds while its line range and first line are
/// unchanged and no line inside mutated since it was drawn; the prefix
/// of blocks that holds reuses its rows instead of re-parsing markdown
/// and re-wrapping every frame.
#[derive(Debug, Default)]
pub(crate) struct WrapCache {
    /// The width the rows were wrapped at.
    width: usize,
    /// The theme the rows were styled with; the whole cache dies on a
    /// change, including a generated palette switching seeds.
    theme: Option<Theme>,
    /// The icon flavor the rows were drawn with; a flip redraws.
    icons: Option<crate::icons::Flavor>,
    /// The transcript generation the blocks were filled under. A
    /// rebuilt transcript retires every cached block once, then
    /// refills; appends change no generation and keep the cache.
    epoch: u64,
    /// One entry per cached block, in order.
    blocks: Vec<CachedBlock>,
}

impl WrapCache {
    /// An empty cache: the first frame renders and fills it.
    pub(crate) fn new() -> Self {
        Self::default()
    }
}

/// One cached block: its line range, its first line (the wholesale-
/// rebuild check, a new transcript can repeat a shape but not a
/// conversation), its wrapped rows, and the graphical bubbles' geometry
/// beside the rows they describe.
#[derive(Debug)]
struct CachedBlock {
    start: usize,
    end: usize,
    first: crate::transcript::Line,
    bubbles: Vec<crate::ui::pane::BubbleGeom>,
    rows: Vec<Line<'static>>,
    /// Link labels in the block's row coordinates, so a cached block
    /// stays clickable.
    links: Vec<crate::markdown::LinkSpan>,
}

/// Renders one frame.
pub fn render(app: &mut App, frame: &mut Frame) {
    // A copy, not a borrow: the render calls below need `&mut app` and
    // generated palettes hand out owned tokens.
    let theme = app.theme;
    let icons = app.icons;
    // The canvas: one background everywhere, the model output's. Nothing
    // in the chat screen sits on a different panel.
    frame.render_widget(
        Block::default().style(Style::default().bg(theme.sunken).fg(theme.text)),
        frame.area(),
    );
    let mut hits = Vec::new();
    // The logo rect is re-stated every frame: the wizard's rail sets it,
    // every other screen clears it, and the runner diffs it against
    // what the terminal graphics layer holds.
    app.logo_rect = None;
    // The bubble arcs and the input's cursor anchor re-state every
    // frame the same way: a screen without either leaves nothing for
    // the runner's graphics pass to hold.
    app.bubble_pieces = Vec::new();
    app.cursor_anchor = None;
    // The transcript's selection geometry is re-stated by its render
    // too: a screen without the transcript leaves no stale cells for a
    // mouse selection to map onto.
    app.transcript_view = Default::default();
    let mut onboarding_hits = Vec::new();
    match &app.screen {
        Screen::Onboarding(wizard) => render_onboarding(
            frame,
            wizard,
            icons,
            &theme,
            &mut app.logo_rect,
            &mut onboarding_hits,
        ),
        Screen::Picker(picker) => render_picker(frame, picker, icons, &theme),
        Screen::Profile(profile) => render_profile_picker(frame, profile, &theme),
        Screen::Resume(resume) => render_resume_picker(frame, resume, &theme, app.home.as_deref()),
        Screen::Settings(settings) => {
            let drawn = render_settings(frame, settings, &theme, icons, &mut hits, app.graphics);
            app.logo_rect = drawn.logo;
            app.bubble_pieces = drawn.card;
        }
        Screen::Chat => {
            // An error wraps, so its strip grows to the wrapped height
            // (plus the /retry hint's own row when one can run). Either
            // strip, error or spinner, carries a blank row above it,
            // so it never sits flush against the transcript's tail;
            // idle, the strip is just that single row of air between
            // transcript and input.
            let status_rows = match &app.error {
                // Mirror what `render_status` draws for an error: the
                // text wrapped one cell short (its indent cannot push a
                // wrap), the blank row above, the /retry hint, and every
                // live subagent line, jobs outlive turns, so they ride
                // under an error too.
                Some(error) => {
                    wrap_line(
                        &Line::from(error.clone()),
                        frame.area().width.saturating_sub(1) as usize,
                    )
                    .len() as u16
                        + 1
                        + u16::from(app.retryable)
                        + subagent_lines(app, &theme).len() as u16
                        + job_lines(app, &theme).len() as u16
                }
                None if app.turn.running => {
                    2 + subagent_lines(app, &theme).len() as u16
                        + job_lines(app, &theme).len() as u16
                        + thinking_rows(app, frame.area().width as usize)
                }
                // A job outliving its turn keeps its line: jobs are
                // bound to the agent's lifetime, not the turn's.
                None => {
                    1 + subagent_lines(app, &theme).len() as u16
                        + job_lines(app, &theme).len() as u16
                }
            };
            let input_rows =
                input_rows(&app.chat.input, &app.chat.chips, frame.area().width, &theme);
            let [transcript_area, status_area, input_area, footer_area] = Layout::vertical([
                Constraint::Min(0),
                Constraint::Length(status_rows),
                Constraint::Length(input_rows),
                Constraint::Length(1),
            ])
            .areas(frame.area());
            // The popups paint over transcript cells, and the arc
            // sprites composite above every cell, so the transcript
            // render keeps its corners out of the popup rects, and a
            // bubble under a modal runs square for the duration.
            let mut occlusions: Vec<Rect> = Vec::new();
            if app.turn.pending_approval.is_some() {
                occlusions.push(centered(64, 12, frame.area()));
            }
            if app.confirm_quit {
                occlusions.push(centered(34, 3, frame.area()));
            }
            if app.provider_followup.is_some() {
                occlusions.push(centered(68, 5, frame.area()));
            }
            let profiles = app.palette_profiles();
            let sandboxes = app.palette_sandboxes();
            let levels = app.thinking_levels();
            let palette_rows = crate::screens::palette_rows_cached(
                &mut app.chat,
                &app.models,
                &profiles,
                &sandboxes,
                &levels,
                app.icons,
            );
            if !palette_rows.is_empty() {
                occlusions.push(overlay::palette_area(palette_rows.len(), input_area));
            }
            render_transcript(frame, app, transcript_area, &theme, &occlusions);
            render_status(frame, app, status_area, &theme);
            app.cursor_anchor = Some(render_input(frame, app, input_area, &theme));
            render_command_palette(frame, app, input_area, &theme);
            render_footer(frame, app, footer_area, &theme);
            if let Some(call) = &app.turn.pending_approval {
                render_approval_modal(frame, call, &theme);
            } else if app.confirm_quit {
                render_confirm_quit(frame, &theme);
            } else if let Some(followup) = &app.provider_followup {
                render_provider_followup(frame, followup, &theme);
            }
        }
    }
    // The hit rects land after the match: `settings` borrows the screen.
    app.settings_hits = hits;
    app.onboarding_hits = onboarding_hits;
}

/// A centered box clipped to `area`.
fn centered(width: u16, height: u16, area: Rect) -> Rect {
    Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width: width.min(area.width),
        height: height.min(area.height),
    }
}

/// The flow's open button, rendered with an accent fill and the key
/// that presses it. The label is the hit rect's width.
pub(crate) const FLOW_OPEN_BUTTON: &str = "[ enter open in browser ]";
/// The flow's copy button, an outline beside the open button.
pub(crate) const FLOW_COPY_BUTTON: &str = "[ c copy link ]";
/// The cells between the two buttons.
pub(crate) const FLOW_BUTTON_GAP: u16 = 2;

/// The flow stage's body: the wrapped instruction, its code, the open
/// and copy buttons, the link's host, the latest progress note, and the
/// user's last button outcome.
pub(crate) struct FlowLines {
    pub(crate) lines: Vec<Line<'static>>,
    /// The body row the buttons start on, when the flow has a URL. The
    /// caller registers the two click rects from it.
    pub(crate) buttons_row: Option<usize>,
}

/// The flow stage's lines: the wrapped instruction, a device-grant
/// instruction and its code exceed the box's width, and a cut-off code
/// cannot be typed, then the code, the open and copy buttons, the
/// link's host, and the latest progress note. The full URL is never
/// rendered: it wraps past the box and cannot be selected, so the
/// buttons carry it instead.
pub(crate) fn dialog_flow_lines(
    dialog: &crate::screens::AddInstanceDialog,
    theme: &Theme,
    width: usize,
) -> FlowLines {
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut buttons_row = None;
    if let Some(instruction) = &dialog.flow_instruction {
        lines.extend(
            wrap_line(&Line::from(instruction.text.clone()), width)
                .into_iter()
                .map(|mut line| {
                    line.spans
                        .iter_mut()
                        .for_each(|span| span.style = span.style.fg(theme.text2));
                    line
                }),
        );
        if let Some(code) = &instruction.code {
            lines.push(Line::from(vec![
                Span::raw("code: ").fg(theme.text3),
                Span::raw(code.clone()).fg(theme.accent_text).bold(),
            ]));
        }
        if let Some(url) = &instruction.url {
            buttons_row = Some(lines.len());
            lines.push(Line::from(vec![
                Span::styled(
                    FLOW_OPEN_BUTTON,
                    Style::default()
                        .fg(theme.on_accent)
                        .bg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(" ".repeat(FLOW_BUTTON_GAP as usize)),
                Span::styled(
                    FLOW_COPY_BUTTON,
                    Style::default()
                        .fg(theme.accent_text)
                        .add_modifier(Modifier::BOLD),
                ),
            ]));
            if let Some(host) = display_host(url) {
                lines.push(Line::from(vec![
                    Span::raw("link: ").fg(theme.text3),
                    Span::raw(host.to_owned()).fg(theme.text2),
                ]));
            }
        }
    }
    if let Some(waiting) = &dialog.flow_waiting {
        lines.extend(
            wrap_line(&Line::from(waiting.clone()), width)
                .into_iter()
                .map(|mut line| {
                    line.spans
                        .iter_mut()
                        .for_each(|span| span.style = span.style.fg(theme.text3));
                    line
                }),
        );
    } else if dialog.flow_instruction.is_none() {
        // The flow is off and its first update has not landed: the
        // provider round-trip (Copilot's device-code registration,
        // ChatGPT's listener setup) is in flight. A spinner over a dim
        // note covers the silence; the frame animates off the stage's
        // clock, the redraw loop keeps it stepping.
        let elapsed = dialog
            .flow_started
            .map(|started| started.elapsed())
            .unwrap_or_default();
        lines.push(Line::from(vec![
            Span::raw(spinner_char(elapsed).to_string()).fg(theme.accent_text),
            Span::raw(" loading…").fg(theme.text3),
        ]));
    }
    if let Some(notice) = &dialog.flow_notice {
        lines.push(Line::from(notice.clone()).fg(theme.info));
    }
    FlowLines { lines, buttons_row }
}

/// The one-line label for a link: the scheme stripped, everything from
/// the first path, query, or fragment on cut. The full URL stays in the
/// button's clipboard entry.
fn display_host(url: &str) -> Option<&str> {
    let rest = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    (!host.is_empty()).then_some(host)
}

/// Greedy word wrap over styled spans. A word wider than `width` is
/// hard-split at the display-width boundary, so the returned row count is
/// exact for the given width, the transcript scroll math depends on it.
fn wrap_line(line: &Line<'_>, width: usize) -> Vec<Line<'static>> {
    wrap_line_with_links(line, width, &[]).0
}

/// [`wrap_line`], carrying link cells through the breaks: an input
/// [`crate::markdown::LinkSpan`]'s columns are tagged onto the run they
/// cover, and each output row keeps the sub-ranges that landed on it.
/// The row fields of the input links are ignored, every link is taken as
/// belonging to `line`.
pub(crate) fn wrap_line_with_links(
    line: &Line<'_>,
    width: usize,
    links: &[crate::markdown::LinkSpan],
) -> (Vec<Line<'static>>, Vec<crate::markdown::LinkSpan>) {
    let passthrough = |line: &Line<'_>| {
        let owned: Vec<Span<'static>> = line
            .spans
            .iter()
            .map(|span| Span::styled(span.content.to_string(), span.style))
            .collect();
        let links = links
            .iter()
            .map(|link| crate::markdown::LinkSpan {
                row: 0,
                ..link.clone()
            })
            .collect();
        (vec![Line::from(owned)], links)
    };
    // A line that already fits passes through verbatim: re-tokenizing
    // would collapse the whitespace runs that table padding and indents
    // depend on. The fit measures display cells, the unit of the
    // wrap itself: a wide character renders two cells however many
    // characters it is, and a pass-through measured in characters
    // would hand the terminal a row it clips.
    let total: usize = line.spans.iter().map(|span| span.content.width()).sum();
    if total <= width && width > 0 {
        return passthrough(line);
    }
    if width == 0 {
        return passthrough(line);
    }
    // Flatten the spans to styled runs, each tagged with the link whose
    // cells cover it. Markdown emits a link label as its own spans, so a
    // span lies inside or outside a link whole.
    let mut runs: Vec<(Style, String, Option<&str>)> = Vec::new();
    let mut column = 0usize;
    for span in &line.spans {
        let span_width = span.content.width();
        let url = links
            .iter()
            .find(|link| column >= link.start && column + span_width <= link.end)
            .map(|link| link.url.as_str());
        let mut current = String::new();
        let mut current_space = None;
        for ch in span.content.chars() {
            let space = ch.is_whitespace();
            if Some(space) != current_space && !current.is_empty() {
                runs.push((span.style, std::mem::take(&mut current), url));
            }
            current_space = Some(space);
            current.push(ch);
        }
        if !current.is_empty() {
            runs.push((span.style, current, url));
        }
        column += span_width;
    }

    let mut rows: Vec<Vec<Span<'static>>> = vec![Vec::new()];
    // The link cells of each row, in the same order as `rows`.
    let mut row_links: Vec<Vec<(usize, usize, &str)>> = vec![Vec::new()];
    let mut row_width = 0usize;
    for (style, run, url) in runs {
        if run.chars().all(char::is_whitespace) {
            if row_width == 0 {
                continue; // no leading whitespace on a row
            }
            let run_width = run.width();
            if row_width + run_width <= width {
                note_link_cells(row_links.last_mut().unwrap(), row_width, run_width, url);
                row_width += run_width;
                rows.last_mut().unwrap().push(Span::styled(run, style));
            } else {
                // Overflowing whitespace is dropped; the next word breaks.
                row_width = width;
            }
            continue;
        }
        // Hard-split a word into display-width pieces.
        let mut pieces: Vec<(String, usize)> = Vec::new();
        let mut piece = String::new();
        let mut piece_width = 0usize;
        for ch in run.chars() {
            let char_width = ch.width().unwrap_or(0);
            if piece_width + char_width > width && !piece.is_empty() {
                pieces.push((std::mem::take(&mut piece), piece_width));
                piece_width = 0;
            }
            piece.push(ch);
            piece_width += char_width;
        }
        pieces.push((piece, piece_width));
        for (index, (piece, piece_width)) in pieces.into_iter().enumerate() {
            if index > 0 || row_width + piece_width > width {
                rows.push(Vec::new());
                row_links.push(Vec::new());
                row_width = 0;
            }
            note_link_cells(row_links.last_mut().unwrap(), row_width, piece_width, url);
            rows.last_mut().unwrap().push(Span::styled(piece, style));
            row_width += piece_width;
        }
    }
    let lines: Vec<Line<'static>> = rows.into_iter().map(Line::from).collect();
    let links = row_links
        .into_iter()
        .enumerate()
        .flat_map(|(row, cells)| {
            cells
                .into_iter()
                .map(move |(start, end, url)| crate::markdown::LinkSpan {
                    row,
                    start,
                    end,
                    url: url.to_owned(),
                })
        })
        .collect();
    (lines, links)
}

/// Extends the row's last link cell run when the new cells continue it,
/// else starts a run. A word split by the wrap and the whitespace after
/// it stay one run.
fn note_link_cells<'a>(
    cells: &mut Vec<(usize, usize, &'a str)>,
    start: usize,
    width: usize,
    url: Option<&'a str>,
) {
    let Some(url) = url else {
        return;
    };
    if width == 0 {
        return;
    }
    let end = start + width;
    if let Some(last) = cells.last_mut()
        && last.2 == url
        && last.1 == start
    {
        last.1 = end;
        return;
    }
    cells.push((start, end, url));
}

/// [`wrap_line`] capped: at most `max_lines` rows of `width` columns,
/// each indented `pad` spaces, the indent kept on every row, unlike
/// `wrap_line`'s continuation rows, so a wrapped paragraph reads as one
/// block. Overflow drops the tail and ends the last row with an
/// ellipsis. The text collapses to one paragraph first: a multiline
/// description renders as prose, not as the frontmatter's line breaks.
fn wrap_clamped(
    text: &str,
    width: usize,
    pad: usize,
    max_lines: usize,
    style: Style,
) -> Vec<Line<'static>> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let inner = width.saturating_sub(pad);
    if inner == 0 {
        // No room to indent into: the paragraph as-is, one row.
        return vec![Line::from(Span::styled(text, style))];
    }
    let mut rows = wrap_line(&Line::from(Span::styled(text, style)), inner);
    if rows.len() > max_lines {
        rows.truncate(max_lines);
        // The ellipsis takes the last column: trim the row back one
        // char, then append.
        let last = &mut rows[max_lines - 1];
        let mut content = String::new();
        for span in &last.spans {
            content.push_str(&span.content);
        }
        // Break at the last whole word when one fits: an ellipsis
        // after a half word reads broken, not capped.
        let raw = content
            .chars()
            .take(inner.saturating_sub(2))
            .collect::<String>()
            .trim_end()
            .to_owned();
        // `rfind` answers a byte offset and the halfway test is in
        // chars: comparing the two broke at the first whitespace once
        // any multibyte character pushed the byte count past half.
        let cut = match raw.rfind(char::is_whitespace) {
            Some(pos) if raw[..pos].chars().count() >= raw.chars().count() / 2 => {
                raw[..pos].trim_end().to_owned()
            }
            _ => raw,
        };
        *last = Line::from(Span::styled(format!("{cut}…"), style));
    }
    let pad_span = Span::raw(" ".repeat(pad));
    rows.into_iter()
        .map(|row| {
            let mut spans = Vec::with_capacity(row.spans.len() + 1);
            spans.push(pad_span.clone());
            spans.extend(row.spans);
            Line::from(spans)
        })
        .collect()
}

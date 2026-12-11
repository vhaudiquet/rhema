//! The settings screen: the section sidebar and the page forms, with the
//! usage table and its k/M abbreviations.

use super::dialogs::{
    render_add_decision_dialog, render_add_dialog, render_add_mcp_dialog,
    render_add_profile_dialog, render_add_sandbox_dialog, render_add_websearch_dialog,
    render_deletion_confirm, render_mcp_confirm, render_sandbox_confirm,
};
use super::*;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// The page's air: cells of padding on each side of its text, and rows
/// above its title, so a page reads as a page and not as a wall of text
/// against the frame. A short terminal gives the top row back: the
/// sidebar's sections must all fit before the air matters.
const PAGE_PAD: u16 = 3;
const PAGE_TOP: u16 = 2;
/// The height under which the top margin shrinks to one row.
const PAGE_TOP_MIN_HEIGHT: u16 = 22;

/// The About page's tallest logo, in cell rows; the width doubles it
/// because cells are roughly twice as tall as wide, so the square art
/// stays square. A short page shrinks the image rather than clip the
/// fields under it, and drops it below [`ABOUT_LOGO_MIN_ROWS`].
const ABOUT_LOGO_ROWS: u16 = 8;
/// The shortest logo that still reads as the mark.
const ABOUT_LOGO_MIN_ROWS: u16 = 4;
/// Lines every page carries above its body: one header line, the
/// section's title, rule, and state together, and one row of air.
const PAGE_HEADER_ROWS: u16 = 2;

/// How far the body sits in under the header line: the title anchors
/// the page, the rows read as its content.
const PAGE_BODY_INDENT: usize = 2;

/// The widest text column a page draws. Past it, a field's value and
/// its label drift apart on a wide terminal, and prose wraps into
/// lines too long to track back.
const PAGE_MAX_WIDTH: usize = 100;

/// The settings page's boxes: the sidebar's column, the page's content
/// and footer, and the rows of air above the content.
pub(super) struct PageAreas {
    /// The sidebar's column; `None` on a screen too narrow to spare
    /// it, where the page takes the whole width.
    pub(super) sidebar: Option<Rect>,
    pub(super) content: Rect,
    pub(super) footer: Rect,
    pub(super) top: u16,
}

/// The sidebar's column width: its longest label, "Decision models",
/// with two cells of air inside its edge and one against the page.
const SIDEBAR_WIDTH: u16 = 20;

/// The width under which the sidebar folds away. At 60 the page keeps a
/// 34-cell text column beside it, the width a wrapped description needs
/// to stay readable; under it the section list costs more than it
/// gives, and the page title still names the section.
const SIDEBAR_MIN_WIDTH: u16 = 60;

/// Lays the settings screen out. The page keeps its hints off the
/// bottom edge, one row of air above the border.
pub(super) fn page_areas(area: Rect) -> PageAreas {
    let inner = Block::default().borders(Borders::ALL).inner(area);
    let top = if inner.height >= PAGE_TOP_MIN_HEIGHT {
        PAGE_TOP
    } else {
        1
    };
    let (sidebar, page_area) = if inner.width >= SIDEBAR_MIN_WIDTH {
        let [sidebar, page_area] =
            Layout::horizontal([Constraint::Length(SIDEBAR_WIDTH), Constraint::Min(24)])
                .areas(inner);
        (Some(sidebar), page_area)
    } else {
        (None, inner)
    };
    let [content, footer] =
        Layout::vertical([Constraint::Min(0), Constraint::Length(2)]).areas(page_area);
    PageAreas {
        sidebar,
        content,
        footer,
        top,
    }
}

/// The About page's logo rect: the image sits directly below the
/// "About" heading, above the fields. `body_rows` is the field body's
/// wrapped line count at this width, so the image only ever takes
/// rows the page can spare; `None` when this is another page, the
/// page is too short or too narrow, or the mark would be too small
/// to read.
pub(super) fn about_logo_in(
    areas: &PageAreas,
    section: SettingsSection,
    body_rows: u16,
) -> Option<Rect> {
    if section != SettingsSection::About {
        return None;
    }
    // Below the heading (title, rule, one row of air), the image and
    // one blank row, then the body. Nothing renders past the footer.
    let reserved = areas.top + PAGE_HEADER_ROWS + body_rows;
    let spare = areas.content.height.saturating_sub(reserved);
    let rows = ABOUT_LOGO_ROWS.min(spare.saturating_sub(1));
    if rows < ABOUT_LOGO_MIN_ROWS {
        return None;
    }
    let text_width = areas.content.width.saturating_sub(PAGE_PAD * 2);
    let cols = rows * 2;
    if cols > text_width {
        return None;
    }
    Some(Rect {
        x: areas.content.x + PAGE_PAD + PAGE_BODY_INDENT as u16,
        y: areas.content.y + areas.top + PAGE_HEADER_ROWS,
        width: cols,
        height: rows,
    })
}

/// What `render_settings` reports beside the drawn frame: the logo
/// rect, and the preview card's pieces for the runner's graphics pass.
#[derive(Debug, Default)]
pub(crate) struct SettingsFrame {
    pub(crate) logo: Option<Rect>,
    /// The pieces are empty unless the terminal draws the card.
    pub(crate) card: Vec<BubblePiece>,
}

/// One settings page as the renderer consumes it: the rows, the
/// footer's key hints, the clickable rows by line, and the preview
/// cards by line (the Appearance strip's bubble).
pub(crate) type Page = (
    Vec<Line<'static>>,
    Vec<Span<'static>>,
    Vec<(usize, SettingsHit)>,
    Vec<(usize, super::pane::BubbleGeom)>,
);

/// The settings screen: the sidebar of sections on the left, the
/// selected section's page, titled, ruled, padded, on the right, its
/// key hints pinned to the bottom row, and the add-instance dialog
/// popped over it all. Sidebar rows and interactive page rows register
/// click targets, the rects are what a click is matched against, so
/// only what was drawn is clickable.
pub(crate) fn render_settings(
    frame: &mut Frame,
    settings: &crate::screens::SettingsScreen,
    theme: &Theme,
    icons: &crate::icons::Icons,
    hits: &mut Vec<(Rect, SettingsHit)>,
    graphics: bool,
) -> SettingsFrame {
    let area = frame.area();
    let block = super::chrome::panel(None, theme);
    frame.render_widget(block, area);
    // A dialog dims the page and draws over it: the card's image sits
    // under the text layer, so a piece left under a dialog would stay
    // bright through the dim. No card while one is open.
    let modal = settings.dialog.is_some()
        || settings.add_profile.is_some()
        || settings.sandbox_dialog.is_some()
        || settings.sandbox_confirm.is_some()
        || settings.mcp_dialog.is_some()
        || settings.mcp_confirm.is_some()
        || settings.websearch_confirm.is_some()
        || settings.decision_confirm.is_some()
        || settings.instance_confirm.is_some()
        || settings.profile_confirm.is_some();
    let areas = page_areas(area);
    let content_area = areas.content;
    let footer_area = areas.footer;
    let top = areas.top;
    // The content pane wraps at its true text width, and the page sits
    // two rows under the border, three cells in from the sidebar.
    // The text column stops at PAGE_MAX_WIDTH: the pane may be wider,
    // the page reads best at a bounded measure.
    let text_width = (content_area.width.saturating_sub(PAGE_PAD * 2) as usize).min(PAGE_MAX_WIDTH);

    // The sidebar: the gear heading and a rule stay pinned, then each
    // group's heading and its sections. The selected section is bold,
    // the page's row is the only cursor on the screen. Every section
    // row is a click target; the list scrolls to keep the selection in
    // view on a short terminal.
    if let Some(sidebar_area) = areas.sidebar {
        let header = [
            Line::from(vec![
                Span::raw(icons.settings).fg(theme.accent_text),
                Span::raw(" Settings").bold(),
            ]),
            // The heading keeps the page header's air row: no rule of
            // its own, and the sections start level with the page body.
            Line::default(),
        ];
        let entries = sidebar_entries(settings, theme);
        let viewport = sidebar_area
            .height
            .saturating_sub(top)
            .saturating_sub(header.len() as u16) as usize;
        let selected = entries
            .iter()
            .position(|(_, hit)| *hit == Some(settings.section))
            .unwrap_or(0);
        let mut scroll = (selected + 1).saturating_sub(viewport);
        // Keep the selected section's group heading in view when the
        // viewport holds it: a section alone at the top edge loses the
        // group it belongs to.
        if let Some(heading) = entries
            .get(..=selected)
            .and_then(|rows| rows.iter().rposition(|(_, hit)| hit.is_none()))
            && selected - heading < viewport
        {
            scroll = scroll.min(heading);
        }
        let scroll = scroll.min(entries.len().saturating_sub(viewport));
        for (index, (_, hit)) in entries.iter().enumerate() {
            let Some(section) = hit else { continue };
            let Some(visible) = index.checked_sub(scroll) else {
                continue;
            };
            if visible >= viewport {
                continue;
            }
            hits.push((
                Rect {
                    x: sidebar_area.x + 2,
                    y: sidebar_area.y + top + header.len() as u16 + visible as u16,
                    width: sidebar_area.width.saturating_sub(3),
                    height: 1,
                },
                SettingsHit::Sidebar(*section),
            ));
        }
        let lines = header
            .into_iter()
            .chain(
                entries
                    .into_iter()
                    .skip(scroll)
                    .take(viewport)
                    .map(|(line, _)| line),
            )
            .collect::<Vec<_>>();
        frame.render_widget(
            Paragraph::new(lines).block(Block::default().padding(Padding::new(2, 1, top, 0))),
            sidebar_area,
        );
    }

    let about_logo = (settings.section == SettingsSection::About && crate::term_image::supported())
        .then(|| {
            let (measured, ..) = settings_page(settings, theme, text_width, None);
            let body_rows = u16::try_from(measured.len().saturating_sub(PAGE_HEADER_ROWS as usize))
                .unwrap_or(u16::MAX);
            about_logo_in(&areas, settings.section, body_rows)
        })
        .flatten();
    let (page, footer, row_hits, cards) = settings_page(
        settings,
        theme,
        text_width,
        about_logo.map(|rect| rect.height),
    );
    // The Models page's rows are the shared picker's, drawn under the
    // page's heading: one cursor, the page's, over one list.
    let models_page = settings.section == SettingsSection::Models;
    // The page scrolls to its selected row: a short terminal keeps the
    // selection in view rather than clipping it.
    let viewport = content_area.height.saturating_sub(1);
    let scroll = if models_page {
        0
    } else {
        row_hits
            .iter()
            .find(|(_, hit)| *hit == SettingsHit::PageRow(settings.row))
            .map(|(line, _)| {
                u16::try_from(*line)
                    .unwrap_or(u16::MAX)
                    .saturating_add(1)
                    .saturating_sub(viewport)
            })
            .unwrap_or(0)
    };
    frame.render_widget(
        Paragraph::new(page)
            .scroll((scroll, 0))
            .block(Block::default().padding(Padding::new(PAGE_PAD, PAGE_PAD, top, 0))),
        content_area,
    );
    // The interactive rows sit at their rendered line indices, every
    // line the page builder produced is already wrapped to the pane's
    // text width, and the top padding offsets them one row down. Rows
    // the scroll pushed out of the pane take no clicks.
    for (line_index, hit) in row_hits {
        let line = u16::try_from(line_index).unwrap_or(u16::MAX);
        let Some(visible) = line.checked_sub(scroll) else {
            continue;
        };
        let y = content_area.y.saturating_add(top).saturating_add(visible);
        if y >= content_area.y.saturating_add(content_area.height) {
            continue;
        }
        let indented = line_index >= PAGE_HEADER_ROWS as usize;
        hits.push((
            Rect {
                x: content_area.x + PAGE_PAD + if indented { PAGE_BODY_INDENT as u16 } else { 0 },
                y,
                width: text_width.saturating_sub(if indented { PAGE_BODY_INDENT } else { 0 })
                    as u16,
                height: 1,
            },
            hit,
        ));
    }
    // The Appearance strip's card: the bubble's fill is an image, so
    // the cells it covers go to the runner's graphics pass, the same
    // nine-slice the transcript's cards place under the text.
    let mut bubbles = Vec::new();
    if graphics && !modal {
        let rows = content_area.height.saturating_sub(top) as usize;
        for (line, geometry) in &cards {
            let first_row = *line as isize - scroll as isize;
            // The page indents its body after the strip is built, so
            // the card sits that far right of the strip's own column.
            let left = content_area.x + PAGE_PAD + PAGE_BODY_INDENT as u16 + geometry.left as u16;
            for piece in
                super::pane::card_pieces(geometry, first_row, left, content_area.y + top, rows)
            {
                bubbles.push(piece);
            }
        }
        // Slots ride the list's order, one per piece, as in the
        // transcript: the runner's placement ids stay put across the
        // frames that keep the same pieces.
        for (index, piece) in bubbles.iter_mut().enumerate() {
            piece.slot = index as u16 + 1;
        }
    }
    if models_page && content_area.height > top + 2 {
        // Under the header the page builder laid out. The list sits on
        // the page's own text column, so its cursor lands where every
        // other page's row cursor lands, under the title, and its
        // columns line up with the text around them. The block takes
        // the page's whole body whatever the catalog holds: a filter
        // box that slid up as rows were filtered away would move out
        // from under the hands typing in it.
        let header = top + PAGE_HEADER_ROWS;
        let room = content_area.height - header;
        let rows = super::model_picker::render_model_picker(
            frame,
            Rect {
                x: content_area.x + PAGE_PAD + PAGE_BODY_INDENT as u16,
                y: content_area.y + header,
                width: text_width.saturating_sub(PAGE_BODY_INDENT) as u16,
                height: room,
            },
            &settings.model_picker,
            icons,
            theme,
            &super::model_picker::PickerChrome {
                title: None,
                // The page footer carries the hints; the picker's own
                // row stays the filter and the count.
                hints: "",
                focused: true,
                prompt: "",
            },
        );
        for (rect, index) in rows {
            hits.push((rect, SettingsHit::PageRow(index)));
        }
    }
    let footer = if models_page {
        // The page's keys follow the list's state: filter and pick once
        // the catalog settles, pick only while rows land, nothing but
        // the escape when there is no list at all.
        let hint = settings
            .model_picker
            .state_hints("type to filter · enter choose · ctrl-a all");
        vec![Span::raw(hint.to_owned()).fg(theme.text3)]
    } else {
        footer
    };
    frame.render_widget(
        Paragraph::new(Line::from(footer)).block(Block::default().padding(Padding::horizontal(2))),
        footer_area,
    );

    if modal {
        super::chrome::dim_backdrop(frame.buffer_mut(), theme);
    }
    if let Some(dialog) = &settings.dialog {
        render_add_dialog(frame, dialog, theme, hits);
    }
    if let Some(dialog) = &settings.add_profile {
        render_add_profile_dialog(frame, dialog, theme);
    }
    if let Some(dialog) = &settings.sandbox_dialog {
        render_add_sandbox_dialog(frame, dialog, theme);
    }
    if settings.sandbox_confirm.is_some() {
        render_sandbox_confirm(frame, theme);
    }
    if let Some(dialog) = &settings.websearch_dialog {
        render_add_websearch_dialog(frame, dialog, theme);
    }
    if let Some(dialog) = &settings.decision_dialog {
        render_add_decision_dialog(frame, dialog, theme);
    }
    if let Some(dialog) = &settings.mcp_dialog {
        render_add_mcp_dialog(frame, dialog, theme);
    }
    if let Some(name) = &settings.mcp_confirm {
        render_mcp_confirm(frame, name, theme);
    }
    if let Some(name) = &settings.websearch_confirm {
        render_deletion_confirm(frame, "provider", name, theme);
    }
    if let Some(name) = &settings.decision_confirm {
        render_deletion_confirm(frame, "provider", name, theme);
    }
    if let Some(name) = &settings.instance_confirm {
        render_deletion_confirm(frame, "provider", name, theme);
    }
    if let Some(name) = &settings.profile_confirm {
        render_deletion_confirm(frame, "profile", name, theme);
    }
    SettingsFrame {
        logo: about_logo,
        card: bubbles,
    }
}

/// One sidebar row and the section it opens, in drawn order: a group's
/// heading (no section) then that group's sections. The selected
/// section is bold and carries no cursor, the page's row is the
/// screen's only one.
fn sidebar_entries(
    settings: &crate::screens::SettingsScreen,
    theme: &Theme,
) -> Vec<(Line<'static>, Option<SettingsSection>)> {
    let mut entries = Vec::new();
    let mut group = None;
    for section in settings.sections() {
        if group != Some(section.group()) {
            group = Some(section.group());
            entries.push((
                Line::from(Span::styled(
                    section.group().label().to_owned(),
                    Style::default().fg(theme.text3),
                )),
                None,
            ));
        }
        let style = if section == settings.section {
            Style::default().fg(theme.accent_text).bold()
        } else {
            Style::default().fg(theme.text2)
        };
        entries.push((
            Line::from(Span::styled(format!(" {}", section.label()), style)),
            Some(section),
        ));
    }
    entries
}

/// Tokens as the Usage page spells an amount: kilo-scaled past a
/// thousand and mega-scaled past a million, one decimal, the trailing
/// `.0` trimmed.
pub(crate) fn usage_k(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        trim_tenth(format!("{:.1}M", tokens as f64 / 1_000_000.0), "M")
    } else if tokens >= 1_000 {
        trim_tenth(format!("{:.1}k", tokens as f64 / 1_000.0), "k")
    } else {
        tokens.to_string()
    }
}

/// Cuts a scaled amount's trailing `.0`: `12.0k` reads `12k`.
pub(crate) fn trim_tenth(amount: String, suffix: &str) -> String {
    match amount.strip_suffix(&format!(".0{suffix}")) {
        Some(base) => format!("{base}{suffix}"),
        None => amount,
    }
}

/// One `label  value` row of a settings page; the label column reads
/// dim. Wrapped to the pane, so the rendered line count is the
/// builder's to know.
pub(crate) fn settings_field(
    label: &str,
    value: Span<'static>,
    theme: &Theme,
    width: usize,
) -> Vec<Line<'static>> {
    wrap_line(
        &Line::from(vec![
            Span::raw(format!("{:<18}", label)).fg(theme.text3),
            value,
        ]),
        width,
    )
}

/// A secondary note, wrapped to the pane.
pub(crate) fn settings_hint(text: &str, theme: &Theme, width: usize) -> Vec<Line<'static>> {
    wrap_line(
        &Line::from(Span::raw(text.to_owned()).fg(theme.text3)),
        width,
    )
}

/// A selectable page row: the ❯ marker, the line lit when selected.
/// Only the row's first line takes the fill: a wrapped description is
/// part of the row, not a second lit row.
pub(crate) fn settings_row(line: Line<'static>, selected: bool, theme: &Theme) -> Line<'static> {
    if selected {
        line.style(Style::default().bg(theme.elevated))
    } else {
        line
    }
}

/// The Appearance page's live sample: one line of each surface the
/// app draws (a prompt bubble, a tool call, a response, the input box,
/// the footer), in the theme on screen, so every toggle above shows
/// itself in the same frame. The strip sits under the selector: the
/// rows are the controls, the strip is their result.
fn appearance_strip(
    settings: &crate::screens::SettingsScreen,
    theme: &Theme,
    width: usize,
) -> (Vec<Line<'static>>, Vec<(usize, super::pane::BubbleGeom)>) {
    if width == 0 {
        return (Vec::new(), Vec::new());
    }
    let icons = if settings.icons_nerd {
        &crate::icons::NERD
    } else {
        &crate::icons::UNICODE
    };
    // The rail takes the pane's last column, as in the transcript: the
    // sample rows wrap a cell short so the rail never covers text. The
    // scrollbar toggle draws or clears it.
    let rail = settings.scrollbar;
    let body = width.saturating_sub(if rail { 1 } else { 0 });
    let mut lines = Vec::new();

    // The reader's prompt: the real bubble, right-aligned. Its card
    // fill is an image, so the geometry rides back to the caller and
    // the runner's graphics pass paints it, the same nine-slice the
    // transcript places.
    let mut cards = Vec::new();
    let (bubble, geometry) =
        super::pane::render_user("fix the failing parser test", &[], &[], theme, body);
    if let Some(geometry) = geometry {
        cards.push((lines.len() + geometry.first_row, geometry));
    }
    lines.extend(bubble);

    // A tool call: the real transcript row for a finished shell call.
    lines.push(super::pane::render_line(
        &crate::transcript::Line::ToolCall {
            id: "preview".to_owned(),
            name: "bash".to_owned(),
            args: r#"{"command": "cargo test -p rhema-code"}"#.to_owned(),
            ok: Some(true),
            code: Some(0),
        },
        theme,
        icons.subagent,
    ));

    // The model's reply: the markdown renderer for the text, the
    // response bullet in front, wrapped at the transcript's width
    // (two cells for the bullet, one more for the rail).
    let reply_width = body.saturating_sub(2).saturating_sub(usize::from(rail));
    let reply =
        crate::markdown::render_markdown("The borrow ends before the retry.", theme, reply_width);
    let text = reply
        .first()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .unwrap_or_default();
    lines.extend(wrap_line(
        &Line::from(vec![
            Span::styled("● ", Style::default().fg(theme.accent_text)),
            Span::raw(text).fg(theme.text),
        ]),
        body,
    ));

    if rail {
        // The rail over the sample rows: a track in the border tone
        // with a brighter thumb over the window it marks.
        let thumb = 0..lines.len().min(4);
        for (index, line) in lines.iter_mut().enumerate() {
            let used = line.width();
            line.spans
                .push(Span::raw(" ".repeat(body.saturating_sub(used))));
            line.spans
                .push(Span::raw("▐").fg(if thumb.contains(&index) {
                    theme.text3
                } else {
                    theme.border
                }));
        }
    }

    // The input box: the real frame, the prompt, and the caret the
    // cursor toggle picks (the terminal's own reads as a thin neutral
    // bar, the picked shapes take the accent).
    let (caret, caret_ink) = match settings.cursor {
        crate::cursor::CursorStyle::Default => ("▏", theme.text3),
        crate::cursor::CursorStyle::Block => ("█", theme.accent_text),
        crate::cursor::CursorStyle::Line => ("│", theme.accent_text),
        crate::cursor::CursorStyle::Underline => ("▁", theme.accent_text),
    };
    let inner_width = width.saturating_sub(2);
    let prompt = Line::from(vec![
        Span::raw("❯ ").fg(theme.text3),
        Span::raw("add a regression test").fg(theme.text),
        Span::raw(caret).fg(caret_ink),
    ]);
    // The frame as rows, the way the pane hands a block to a paragraph:
    // the top border, the inner row, the bottom border.
    let edge = |left: char, right: char| {
        Line::from(Span::styled(
            format!("{left}{}{right}", "─".repeat(inner_width)),
            Style::default().fg(theme.accent),
        ))
    };
    lines.push(edge('╭', '╮'));
    let mut row = vec![Span::styled("│", Style::default().fg(theme.accent))];
    row.extend(prompt.spans);
    let used = row.iter().map(|span| span.content.width()).sum::<usize>();
    // `used` counts the opening border too, and the row must end on
    // the same column as the frame's corners.
    row.push(Span::raw(" ".repeat(inner_width + 1 - used)));
    row.push(Span::styled("│", Style::default().fg(theme.accent)));
    lines.push(Line::from(row));
    lines.push(edge('╰', '╯'));

    // The footer: the same segments and inks the real bar draws, with
    // sample figures. A narrow pane cuts the model id, as the real bar
    // cuts whatever runs past its edge.
    let fraction = 0.018;
    let model = "subq-savant-1.4-free";
    let footer = |model: &str| {
        vec![
            Span::raw(" ῥ").fg(theme.accent_text),
            Span::raw(" · ").fg(theme.text3),
            Span::raw("personal").fg(crate::palette::default_profile_color("personal", theme)),
            Span::raw(format!(" · {} ", icons.folder)).fg(theme.text3),
            Span::raw("prjs/").fg(theme.text3),
            Span::raw("rhema").fg(theme.text2).bold(),
            Span::raw(format!(" · {model}")).fg(theme.text2),
            Span::raw(format!(" · {} M", icons.thinking)).fg(theme.text3),
            Span::raw(format!(
                " · {} 75k/4.2M ({:.1}%)",
                (icons.context)(fraction),
                fraction * 100.0
            ))
            .fg(theme.text3),
            Span::raw(" · $0.00").fg(theme.text3),
        ]
    };
    // The bar is one row whatever the terminal: the pane's edge cuts
    // it, the same way the real footer loses its tail on a narrow
    // window. A segment half over the edge is cut with an ellipsis.
    let mut used = 0;
    let mut spans = Vec::new();
    for span in footer(model) {
        let room = width.saturating_sub(used);
        if room == 0 {
            break;
        }
        if span.content.width() <= room {
            used += span.content.width();
            spans.push(span);
        } else {
            spans.push(Span::styled(column(&span.content, room).0, span.style));
            break;
        }
    }
    lines.push(Line::from(spans));
    (lines, cards)
}

/// One table cell: the text cut to `width` display cells, an ellipsis
/// when it does not fit, and the padding that keeps the next column
/// starting on the same cell on every row.
fn column(text: &str, width: usize) -> (String, String) {
    let fits = text.width() <= width;
    let budget = if fits { width } else { width.saturating_sub(1) };
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let w = ch.width().unwrap_or(0);
        if used + w > budget {
            break;
        }
        out.push(ch);
        used += w;
    }
    if !fits && width > 0 {
        out.push('…');
        used += 1;
    }
    (out, " ".repeat(width.saturating_sub(used)))
}

/// A row's state, as a word: the one vocabulary every settings page
/// speaks, so a switch reads the same on Providers as on Skills. Color
/// repeats the meaning, but the word carries it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RowState {
    /// A switch that is on.
    On,
    /// A switch that is off.
    Off,
    /// The instance, profile, or sandbox in use.
    Active,
    /// The fallback a section uses while nothing is set.
    Default,
    /// Configured without the credential it needs.
    NoKey,
    /// Installed but held back from the session.
    Muted,
}

impl RowState {
    /// The word the row draws.
    pub(crate) fn label(self) -> &'static str {
        match self {
            RowState::On => "on",
            RowState::Off => "off",
            RowState::Active => "active",
            RowState::Default => "default",
            RowState::NoKey => "no key",
            RowState::Muted => "muted",
        }
    }

    /// The tone: success for what works, warning for what needs a
    /// hand, dim for what is simply off.
    fn tone(self, theme: &Theme) -> ratatui::style::Color {
        match self {
            RowState::On | RowState::Active => theme.ok,
            RowState::NoKey => theme.warn,
            RowState::Off | RowState::Default | RowState::Muted => theme.text3,
        }
    }
}

/// The state word, colored.
pub(crate) fn row_state(state: RowState, theme: &Theme) -> Span<'static> {
    Span::raw(state.label()).fg(state.tone(theme))
}

/// Several states in one slot, ` · ` between them: `active · no key`.
pub(crate) fn row_states(states: &[RowState], theme: &Theme) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for (index, state) in states.iter().enumerate() {
        if index > 0 {
            spans.push(Span::raw(" · ").fg(theme.text3));
        }
        spans.push(row_state(*state, theme));
    }
    spans
}

/// Word-wraps plain prose to `width` display cells. The settings
/// pages carry descriptions longer than their column; a long word is
/// split rather than allowed to overflow, and an empty string yields
/// no line, so the caller can skip the paragraph.
fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        let word_width = word.width();
        if word_width > width {
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
            }
            let mut chunk = String::new();
            for ch in word.chars() {
                if chunk.width() + ch.width().unwrap_or(0) > width {
                    lines.push(std::mem::take(&mut chunk));
                }
                chunk.push(ch);
            }
            current = chunk;
            continue;
        }
        if current.is_empty() {
            current.push_str(word);
        } else if current.width() + 1 + word_width <= width {
            current.push(' ');
            current.push_str(word);
        } else {
            lines.push(std::mem::take(&mut current));
            current.push_str(word);
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// The view's shape: a bar of the block's estimated tokens against the
/// band's, then the cut and the band as their own rows. The block is
/// drawn at least one cell wide, so one that is a rounding error still
/// reads as present; the percentage is what says it is small.
fn view_shape(
    stats: &rhema_transcript::TranscriptStats,
    theme: &Theme,
    width: usize,
) -> Vec<Line<'static>> {
    /// The bar's width in cells: a sliver stays visible, and the line
    /// still fits the page at its usual 80 columns.
    const CELLS: usize = 24;
    if stats.requests == 0 {
        return settings_field(
            "View",
            Span::raw("nothing measured yet".to_owned()).fg(theme.text3),
            theme,
            width,
        );
    }
    if stats.block_bytes == 0 {
        // No block, but the image cap can still be binding: say what
        // the request carried instead of claiming the log rode whole.
        if stats.dropped_images > 0 {
            return settings_field(
                "View",
                Span::raw(format!(
                    "under budget · {} of {} images in view",
                    stats.view_images,
                    stats.view_images + stats.dropped_images as usize
                ))
                .fg(theme.text3),
                theme,
                width,
            );
        }
        return settings_field(
            "View",
            Span::raw(format!(
                "under budget · {} requests rode the log whole",
                stats.pass_through
            ))
            .fg(theme.text3),
            theme,
            width,
        );
    }
    // One cell, at least, for a block that rounds to nothing: the bar
    // says the block is present, the percentage says it is small.
    let total = (stats.block_tokens + stats.band_tokens).max(1);
    let filled = ((CELLS as u64 * stats.block_tokens + total / 2) / total) as usize;
    let block_cells = if stats.block_tokens == 0 {
        0
    } else {
        filled.clamp(1, CELLS - 1)
    };
    let share = stats.block_tokens as f64 / total as f64 * 100.0;
    let bar = Line::from(vec![
        Span::raw(format!("{:<18}", "View")).fg(theme.text3),
        Span::raw("\u{2588}".repeat(block_cells)).fg(theme.accent),
        Span::raw("\u{2591}".repeat(CELLS - block_cells)).fg(theme.border_strong),
        Span::raw(format!("  {share:.1}% block")).fg(theme.text3),
    ]);
    let mut lines = wrap_line(&bar, width);
    lines.extend(settings_field(
        "Cut",
        Span::raw(format!(
            "{} of {} messages · {} digests",
            stats.sectioned_messages, stats.log_messages, stats.sections
        ))
        .fg(theme.text),
        theme,
        width,
    ));
    // The view's whole images, after the cap's drops; zero shows
    // nothing, the line stays about bytes then.
    let images = if stats.view_images > 0 {
        format!(" · {} images", stats.view_images)
    } else {
        String::new()
    };
    let dropped = if stats.dropped_images > 0 {
        format!(" · {} dropped", stats.dropped_images)
    } else {
        String::new()
    };
    lines.extend(settings_field(
        "Carried",
        Span::raw(format!(
            "~{} carried whole · ~{} this turn{}{}",
            usage_k(stats.band_tokens),
            usage_k(stats.tail_tokens),
            images,
            dropped,
        ))
        .fg(theme.text),
        theme,
        width,
    ));
    lines
}

/// The page's header: the section's title, a rule filling the rest of
/// the line, and the section's state at the rule's tail. A state too
/// long for the pane is dropped rather than clipped.
fn page_header(
    settings: &crate::screens::SettingsScreen,
    theme: &Theme,
    width: usize,
) -> Line<'static> {
    let title = settings.section.label();
    let title_width = UnicodeWidthStr::width(title);
    let state = section_state(settings)
        .filter(|state| title_width + UnicodeWidthStr::width(state.as_str()) + 5 <= width);
    let rule_width = match &state {
        Some(state) => {
            width.saturating_sub(title_width + 2 + UnicodeWidthStr::width(state.as_str()))
        }
        None => width.saturating_sub(title_width + 1),
    };
    let mut spans = vec![
        Span::raw(title).bold(),
        Span::raw(" ").fg(theme.border_strong),
        Span::raw("─".repeat(rule_width)).fg(theme.border_strong),
    ];
    if let Some(state) = state {
        spans.push(Span::raw(" ").fg(theme.border_strong));
        spans.push(Span::raw(state).fg(theme.text3));
    }
    Line::from(spans)
}

/// The header's trailing state: a few words naming what the section is
/// set to, so the page answers which one without a field row. `None`
/// when the section has nothing short and true to say.
fn section_state(settings: &crate::screens::SettingsScreen) -> Option<String> {
    let on_off = |on: bool| if on { "on" } else { "off" }.to_owned();
    let state = match settings.section {
        SettingsSection::Providers => {
            let provider = settings.stored.provider_name()?;
            match &settings.stored.model {
                Some(model) => format!("{} · {provider}/{model}", settings.profile),
                None => format!("{} · {provider}", settings.profile),
            }
        }
        SettingsSection::Models => settings.stored.model.clone()?,
        SettingsSection::Profiles => settings.profile.clone(),
        SettingsSection::Sandbox => settings.sandbox_active.stored_name().to_owned(),
        SettingsSection::Skills => counted(settings.skills.len(), "skill"),
        SettingsSection::Subagents => counted(settings.subagents.len(), "definition"),
        SettingsSection::Mcp => counted(settings.mcp.len(), "server"),
        SettingsSection::WebSearch => on_off(settings.websearch_enabled),
        SettingsSection::Decision => on_off(settings.decision_enabled),
        SettingsSection::Appearance => format!(
            "{} · {}",
            settings.colors.label(),
            if settings.theme_dark { "dark" } else { "light" }
        ),
        SettingsSection::Usage if settings.session_cost > 0.0 => {
            format!("${:.2} this session", settings.session_cost)
        }
        SettingsSection::About => format!("v{}", env!("CARGO_PKG_VERSION")),
        SettingsSection::Usage | SettingsSection::Update => return None,
    };
    Some(state)
}

/// `3 servers`, and `1 server`: a count with its noun, pluralized.
fn counted(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("{count} {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// The footer's hints, read off the row under the cursor rather than
/// the page: a key is advertised only where it does something. The
/// `selected_*` helpers answer `None` on the add rows, so each page's
/// add row gets the hint that opens its dialog.
fn page_footer(settings: &crate::screens::SettingsScreen, width: usize) -> String {
    match settings.section {
        SettingsSection::Models => String::new(),
        SettingsSection::Providers => {
            if settings.selected_instance().is_some() {
                "enter activates · d removes".to_owned()
            } else {
                "enter adds an instance".to_owned()
            }
        }
        SettingsSection::Profiles => {
            if settings.selected_profile().is_some() {
                "enter selects · c colors · d removes".to_owned()
            } else {
                "enter adds a profile".to_owned()
            }
        }
        SettingsSection::Appearance => {
            "enter toggles · c colors · t dark · b background · i icons · s cursor · r scrollbar"
                .to_owned()
        }
        SettingsSection::Subagents => {
            if settings.on_subagent_cap() {
                "-/+ or 1-9 set the cap".to_owned()
            } else if let Some(row) = settings.selected_subagent() {
                let mut hints = "enter/e edits · space toggles".to_owned();
                let note = "; the built-in is copied to the global dir first";
                if row.path.is_none() && width >= hints.chars().count() + note.chars().count() + 2 {
                    hints.push_str(note);
                }
                hints
            } else {
                String::new()
            }
        }
        SettingsSection::Sandbox => {
            if settings.selected_sandbox_instance().is_some() {
                "enter activates · d removes".to_owned()
            } else if settings.selected_sandbox().is_some() {
                "enter activates".to_owned()
            } else {
                "enter adds a sandbox".to_owned()
            }
        }
        SettingsSection::Skills => {
            if settings.selected_skill().is_some() {
                "enter/space toggles".to_owned()
            } else {
                String::new()
            }
        }
        SettingsSection::Mcp => {
            if settings.selected_mcp_server().is_some() {
                "enter toggles · d removes".to_owned()
            } else {
                "enter installs a server".to_owned()
            }
        }
        SettingsSection::WebSearch => {
            if settings.row == 0 {
                "enter toggles web search".to_owned()
            } else if settings.selected_websearch().is_some() {
                "k up · j down · d removes".to_owned()
            } else {
                "enter adds a provider".to_owned()
            }
        }
        SettingsSection::Decision => {
            if settings.row == 0 {
                "enter toggles decision models".to_owned()
            } else if settings.selected_decision().is_some() {
                "enter sets the default · d removes".to_owned()
            } else {
                "enter adds a model".to_owned()
            }
        }
        SettingsSection::Usage => "esc back".to_owned(),
        SettingsSection::Update => {
            if settings.update.update_available() {
                "enter installs, in the background".to_owned()
            } else {
                String::new()
            }
        }
        SettingsSection::About => String::new(),
    }
}

/// A settings page: its content lines, its footer hints, and the click
/// targets of its interactive rows as rendered line indices, the text
/// is wrapped to the pane's width, so the indices are exact.
pub(crate) fn settings_page(
    settings: &crate::screens::SettingsScreen,
    theme: &Theme,
    width: usize,
    logo_rows: Option<u16>,
) -> Page {
    let footer = |hints: &str| vec![Span::raw(hints.to_owned()).fg(theme.text3)];
    let hints = page_footer(settings, width);
    // Every page opens with one header line: its title, a rule, and
    // the section's state at the rule's tail, then a row of air. The
    // interactive row indices count these lines in.
    let mut lines = vec![page_header(settings, theme, width), Line::default()];
    // The body sits one step in under the header: it wraps two cells
    // narrower, and every body line takes the indent below.
    let width = width.saturating_sub(PAGE_BODY_INDENT);
    // The page's cards, by rendered line: only the Appearance strip
    // has one, and its fill is an image the graphics pass paints.
    let mut cards: Vec<(usize, super::pane::BubbleGeom)> = Vec::new();
    let (mut lines, footer, row_hits) = match settings.section {
        // The picker draws this page's rows under the heading.
        SettingsSection::Models => (lines, Vec::new(), Vec::new()),
        SettingsSection::Providers => {
            let provider_value = match settings.stored.provider_name() {
                None => Span::raw("None".to_owned()).fg(theme.warn),
                Some(provider) => match &settings.stored.instance {
                    Some(instance) => Span::raw(format!("{instance} ({provider})")).fg(theme.text),
                    None => Span::raw(provider).fg(theme.text),
                },
            };
            let model_value = match &settings.stored.model {
                Some(model) => Span::raw(model.clone()).fg(theme.text),
                None => Span::raw("None".to_owned()).fg(theme.text3),
            };
            lines.extend(settings_field(
                "Profile",
                Span::raw(settings.profile.clone()).fg(theme.text),
                theme,
                width,
            ));
            lines.extend(settings_field("Provider", provider_value, theme, width));
            lines.extend(settings_field("Model", model_value, theme, width));
            lines.push(Line::default());
            lines.push(Line::from(Span::raw("Logins").bold()));
            // One interactive row per instance plus the add row.
            let mut row_hits = Vec::new();
            for (index, row) in settings.instance_rows().into_iter().enumerate() {
                let selected = index == settings.row;
                row_hits.push((lines.len(), SettingsHit::PageRow(index)));
                let marker = super::chrome::marker(selected, theme);
                let line = if row.add {
                    Line::from(vec![
                        marker,
                        Span::raw("+ Add a new instance...").fg(theme.text2),
                    ])
                } else {
                    let mut spans =
                        vec![
                            marker,
                            Span::raw(format!("{} ({})", row.name, row.provider))
                                .fg(if row.active { theme.text } else { theme.text2 }),
                        ];
                    if row.active {
                        spans.push(Span::raw("  ").fg(theme.text3));
                        spans.push(row_state(RowState::Active, theme));
                    }
                    Line::from(spans)
                };
                lines.push(settings_row(line, selected, theme));
            }
            (lines, footer(&hints), row_hits)
        }
        SettingsSection::Profiles => {
            let mut row_hits = Vec::new();
            // The rows read as a table: name, backend and state each
            // keep one column, so a long name never shoves the next
            // profile's provider/model under a different cell.
            let targets: Vec<(String, Vec<RowState>)> = settings
                .profiles
                .iter()
                .map(|row| {
                    let mut target = match &row.provider {
                        Some(provider) => provider.clone(),
                        None => "no provider".to_owned(),
                    };
                    if let Some(model) = &row.model {
                        target.push('/');
                        target.push_str(model);
                    }
                    let mut states = Vec::new();
                    if row.active {
                        states.push(RowState::Active);
                    }
                    if !row.usable {
                        states.push(RowState::NoKey);
                    }
                    (target, states)
                })
                .collect();
            let states_text = |states: &[RowState]| {
                states
                    .iter()
                    .map(|state| state.label())
                    .collect::<Vec<_>>()
                    .join(" · ")
            };
            let name_max = settings
                .profiles
                .iter()
                .map(|row| row.name.width())
                .max()
                .unwrap_or(0);
            let target_max = targets
                .iter()
                .map(|(target, _)| target.width())
                .max()
                .unwrap_or(0);
            let states_max = targets
                .iter()
                .map(|(_, states)| states_text(states).width())
                .max()
                .unwrap_or(0);
            // The marker, the dot, one gap after each column, and the
            // state column are fixed; the name and backend share the
            // rest, the backend giving way first.
            let budget = width.saturating_sub(6 + states_max);
            let name_w = name_max.clamp(8, 20).min(budget.max(8));
            let target_w = target_max
                .clamp(8, 32)
                .min(budget.saturating_sub(name_w).max(8));
            for (index, row) in settings.profiles.iter().enumerate() {
                let selected = index == settings.row;
                row_hits.push((lines.len(), SettingsHit::PageRow(index)));
                // The dot wears the profile's color, the stored hex,
                // else the theme's tone for the name.
                let color = row
                    .color
                    .as_deref()
                    .and_then(crate::palette::parse_hex_color)
                    .unwrap_or_else(|| crate::palette::default_profile_color(&row.name, theme));
                let (name, name_pad) = column(&row.name, name_w);
                let (target, target_pad) = column(&targets[index].0, target_w);
                let mut spans = vec![
                    super::chrome::marker(selected, theme),
                    Span::raw("● ").fg(color),
                    Span::raw(name).fg(color),
                    Span::raw(format!("{name_pad} ")),
                    Span::raw(target).fg(theme.text3),
                    Span::raw(format!("{target_pad} ")),
                ];
                spans.extend(row_states(&targets[index].1, theme));
                let line = Line::from(spans);
                lines.push(settings_row(line, selected, theme));
            }
            let add = settings.profiles.len();
            let selected = settings.row == add;
            row_hits.push((lines.len(), SettingsHit::PageRow(add)));
            lines.push(settings_row(
                Line::from(vec![
                    super::chrome::marker(selected, theme),
                    Span::raw("+ Add a profile...").fg(theme.text2),
                ]),
                selected,
                theme,
            ));
            lines.push(Line::default());
            (lines, footer(&hints), row_hits)
        }
        SettingsSection::Sandbox => {
            // The page's one disclosure comes before the rows, so
            // nobody picks a backend without reading it.
            for line in wrap_line(
                &Line::from(Span::raw("Sandbox backends are experimental.").fg(theme.warn)),
                width,
            ) {
                lines.push(line);
            }
            lines.push(Line::default());
            let mut row_hits = Vec::new();
            for (index, row) in settings.sandbox_rows().iter().enumerate() {
                let selected = index == settings.row;
                let start = lines.len();
                if row.add {
                    row_hits.push((start, SettingsHit::PageRow(index)));
                    lines.push(settings_row(
                        Line::from(vec![
                            super::chrome::marker(selected, theme),
                            Span::raw("+ Add a sandbox instance...").fg(theme.text2),
                        ]),
                        selected,
                        theme,
                    ));
                    continue;
                }
                let mut detail = if row.built_in {
                    row.detail.clone()
                } else {
                    format!("{} · {}", row.kind.stored_name(), row.detail)
                };
                if !row.offered {
                    detail.push_str(" · not offered");
                }
                let name_style = if row.active {
                    Style::default().fg(theme.text).bold()
                } else {
                    Style::default().fg(theme.text)
                };
                let mut title = vec![
                    super::chrome::marker(selected, theme),
                    Span::styled(row.name.to_owned(), name_style),
                    Span::raw("  ").fg(theme.text3),
                    Span::raw(detail).fg(theme.text3),
                ];
                // The state closes the row, as on every other page.
                if row.active {
                    title.push(Span::raw("  ").fg(theme.text3));
                    title.push(row_state(RowState::Active, theme));
                }
                row_hits.push((start, SettingsHit::PageRow(index)));
                lines.push(settings_row(Line::from(title), selected, theme));
                // The instance's own line: what it allows, and what it
                // prevents, only while it is selected: a list that
                // spelled every entry out ran to several screens.
                if selected {
                    for part in wrap_text(&row.description, width.saturating_sub(4)) {
                        if part.is_empty() {
                            continue;
                        }
                        row_hits.push((lines.len(), SettingsHit::PageRow(index)));
                        // The description does not repeat the row's
                        // fill: one row, one lit line.
                        lines.push(Line::from(vec![
                            Span::raw("    "),
                            Span::raw(part).fg(theme.text3),
                        ]));
                    }
                }
                lines.push(Line::default());
            }
            lines.push(Line::default());
            (lines, footer(&hints), row_hits)
        }
        SettingsSection::Appearance => {
            let mut row_hits = Vec::new();
            let toggles = [
                ("Colors", settings.colors.label()),
                (
                    "Dark mode",
                    if settings.theme_dark { "Dark" } else { "Light" },
                ),
                (
                    "Background",
                    if settings.background_native {
                        "Native"
                    } else {
                        "Rhema"
                    },
                ),
                (
                    "Icons",
                    if settings.icons_nerd {
                        "Nerd"
                    } else {
                        "Unicode"
                    },
                ),
                ("Cursor", settings.cursor.label()),
                ("Scrollbar", if settings.scrollbar { "On" } else { "Off" }),
            ];
            for (index, (label, value)) in toggles.iter().enumerate() {
                // The rows split into what paints the screen and what
                // draws in it; the headings are lines, not targets.
                if index == 0 {
                    lines.push(Line::from(Span::raw("Theme").bold()));
                } else if index == 3 {
                    lines.push(Line::from(Span::raw("Terminal").bold()));
                }
                let selected = index == settings.row;
                row_hits.push((lines.len(), SettingsHit::PageRow(index)));
                let line = Line::from(vec![
                    super::chrome::marker(selected, theme),
                    Span::raw(format!("{:<18}", label)).fg(theme.text3),
                    Span::raw((*value).to_owned()).fg(theme.text),
                ]);
                lines.push(settings_row(line, selected, theme));
            }
            // The reset row closes the selector: one enter puts every
            // choice above back to its startup default.
            let selected = settings.row == toggles.len();
            row_hits.push((lines.len(), SettingsHit::PageRow(toggles.len())));
            lines.push(settings_row(
                Line::from(vec![
                    super::chrome::marker(selected, theme),
                    Span::raw("Reset to defaults").fg(theme.text2),
                ]),
                selected,
                theme,
            ));
            lines.push(Line::default());
            lines.push(Line::from(super::chrome::rule(width, theme)));
            let strip = lines.len();
            let (preview, preview_cards) = appearance_strip(settings, theme, width);
            lines.extend(preview);
            cards.extend(
                preview_cards
                    .into_iter()
                    .map(|(row, geometry)| (strip + row, geometry)),
            );
            (lines, footer(&hints), row_hits)
        }
        SettingsSection::Skills => {
            lines.extend(settings_field(
                "Global",
                Span::raw(
                    settings
                        .skills_global_dir
                        .clone()
                        .unwrap_or_else(|| "None".into()),
                )
                .fg(theme.text),
                theme,
                width,
            ));
            lines.extend(settings_field(
                "Workspace",
                Span::raw(settings.skills_workspace_dir.clone()).fg(theme.text),
                theme,
                width,
            ));
            lines.push(Line::default());
            let mut row_hits = Vec::new();
            if settings.skills.is_empty() {
                lines.extend(settings_hint("No skills discovered", theme, width));
            }
            for (index, skill) in settings.skills.iter().enumerate() {
                let selected = index == settings.row;
                row_hits.push((lines.len(), SettingsHit::PageRow(index)));
                // The state is a word, not a dot: the same `on`/`off`
                // every switch on every page speaks.
                let line = Line::from(vec![
                    super::chrome::marker(selected, theme),
                    Span::raw(skill.name.clone()).fg(if skill.enabled {
                        theme.text
                    } else {
                        theme.text3
                    }),
                    Span::raw(format!(" · {}", skill.source.label())).fg(theme.text3),
                    Span::raw("  ").fg(theme.text3),
                    row_state(
                        if skill.enabled {
                            RowState::On
                        } else {
                            RowState::Off
                        },
                        theme,
                    ),
                ]);
                lines.push(settings_row(line, selected, theme));
                // The description, at most two rows, the same cap the
                // Subagents page applies, so both catalogs scan alike.
                lines.extend(crate::ui::wrap_clamped(
                    &skill.description,
                    width,
                    4,
                    2,
                    Style::default().fg(theme.text3),
                ));
                // The license sits a step dimmer than the description:
                // same tone, dim modifier, attribution that reads only
                // when looked for, and never cut: a clipped copyright
                // line fails its one job.
                if let Some(license) = &skill.license {
                    lines.extend(crate::ui::wrap_clamped(
                        license,
                        width,
                        4,
                        2,
                        Style::default().fg(theme.text3).dim(),
                    ));
                }
            }
            (lines, footer(&hints), row_hits)
        }
        SettingsSection::Subagents => {
            // The cap leads, the page's one setting: the definitions
            // under it are a catalog. An unset row draws the number it
            // runs at, the framework's default, with `default` after
            // it; a set row draws the stored width and no tag.
            let cap_selected = settings.row == 0;
            let mut cap_line = Line::from(vec![
                super::chrome::marker(cap_selected, theme),
                Span::raw("Maximum parallel subagents").fg(theme.text),
                Span::raw("  ").fg(theme.text3),
                Span::raw(settings.subagent_jobs().to_string()).fg(theme.text),
            ]);
            if settings.subagent_jobs.is_none() {
                cap_line.push_span(Span::raw(" ").fg(theme.text3));
                cap_line.push_span(row_state(RowState::Default, theme));
            }
            let cap_hit = lines.len();
            lines.push(settings_row(cap_line, cap_selected, theme));
            lines.push(Line::default());
            lines.extend(settings_field(
                "Global",
                Span::raw(
                    settings
                        .subagents_global_dir
                        .clone()
                        .unwrap_or_else(|| "None".into()),
                )
                .fg(theme.text),
                theme,
                width,
            ));
            lines.extend(settings_field(
                "Workspace",
                Span::raw(settings.subagents_workspace_dir.clone()).fg(theme.text),
                theme,
                width,
            ));
            lines.push(Line::default());
            if settings.subagents.is_empty() {
                lines.extend(settings_hint("No subagents discovered", theme, width));
            }
            let mut row_hits = vec![(cap_hit, SettingsHit::PageRow(0))];
            for (index, subagent) in settings.subagents.iter().enumerate() {
                // The cap row is row zero; a definition's interactive
                // row is its position past it.
                let selected = index + 1 == settings.row;
                // The hit rect lands on the name line; the detail lines
                // under it are description, not a second target.
                row_hits.push((lines.len(), SettingsHit::PageRow(index + 1)));
                let line = Line::from(vec![
                    super::chrome::marker(selected, theme),
                    Span::raw(subagent.name.clone()).fg(if subagent.enabled {
                        theme.text
                    } else {
                        theme.text3
                    }),
                    Span::raw(format!(" · {}", subagent.source.label())).fg(theme.text3),
                    Span::raw("  ").fg(theme.text3),
                    row_state(
                        if subagent.enabled {
                            RowState::On
                        } else {
                            RowState::Off
                        },
                        theme,
                    ),
                ]);
                lines.push(settings_row(line, selected, theme));
                // The description, at most two rows: prose, indented
                // like the name, an ellipsis when it does not fit. Only
                // the selected row spells itself out.
                if !selected {
                    continue;
                }
                lines.extend(crate::ui::wrap_clamped(
                    &subagent.description,
                    width,
                    4,
                    2,
                    Style::default().fg(theme.text3),
                ));
                // Overrides only: a definition that changes nothing
                // renders no meta line, the session's model and the
                // default step budget are the norm, and a number that
                // looks configured when it is a default reads wrong.
                let mut meta = Vec::new();
                if let Some(model) = &subagent.model {
                    meta.push(model.clone());
                }
                if let Some(steps) = subagent.max_steps {
                    meta.push(format!("{steps} steps max"));
                }
                if !meta.is_empty() {
                    lines.extend(wrap_line(
                        &Line::from(Span::raw(format!("    {}", meta.join(" · "))).fg(theme.text3)),
                        width,
                    ));
                }
            }
            (lines, footer(&hints), row_hits)
        }
        SettingsSection::Mcp => {
            if settings.mcp.is_empty() {
                lines.extend(settings_hint("no servers in this sandbox", theme, width));
                lines.extend(settings_hint(
                    "the add row below installs one",
                    theme,
                    width,
                ));
            }
            let mut row_hits = Vec::new();
            for (index, server) in settings.mcp.iter().enumerate() {
                let selected = index == settings.row;
                // The hit rect lands on the name line; the description
                // and notice lines under it are detail, not a second
                // target.
                row_hits.push((lines.len(), SettingsHit::PageRow(index)));
                let name_color = if server.disabled {
                    theme.text3
                } else {
                    theme.text
                };
                let mut line = Line::from(vec![
                    super::chrome::marker(selected, theme),
                    Span::raw(server.name.clone()).fg(name_color),
                ]);
                if let Some(transport) = server.transport {
                    line.push_span(Span::raw(format!(" · {transport}")).fg(theme.text3));
                } else {
                    // No marker: the entry resolves to neither
                    // transport, and the notice under the row says
                    // what the assembly does about it.
                    line.push_span(Span::raw(" · unresolvable").fg(theme.warn));
                }
                line.push_span(Span::raw("  ").fg(theme.text3));
                line.push_span(row_state(
                    if server.disabled {
                        RowState::Muted
                    } else {
                        RowState::On
                    },
                    theme,
                ));
                lines.push(settings_row(line, selected, theme));
                // The detail under the row reads only while the row is
                // selected: one entry at a time, not the whole list.
                if selected {
                    lines.extend(wrap_line(
                        &Line::from(Span::raw(format!("    {}", server.description)))
                            .fg(theme.text3),
                        width,
                    ));
                    if let Some(notice) = &server.notice {
                        lines.extend(wrap_line(
                            &Line::from(Span::raw(format!("    {notice}"))).fg(theme.warn),
                            width,
                        ));
                    }
                }
            }
            let add = settings.mcp.len();
            let selected = settings.row == add;
            row_hits.push((lines.len(), SettingsHit::PageRow(add)));
            lines.push(settings_row(
                Line::from(vec![
                    super::chrome::marker(selected, theme),
                    Span::raw("+ Add a server...").fg(theme.text2),
                ]),
                selected,
                theme,
            ));
            lines.push(Line::default());
            (lines, footer(&hints), row_hits)
        }
        SettingsSection::WebSearch => {
            let mut row_hits = Vec::new();
            // The switch leads: one row, plain state, both provider
            // tiers under it. `search` is wired only when it is on.
            let selected = settings.row == 0;
            row_hits.push((lines.len(), SettingsHit::PageRow(0)));
            lines.push(settings_row(
                Line::from(vec![
                    super::chrome::marker(selected, theme),
                    Span::raw("Web search").fg(theme.text),
                    Span::raw("  ").fg(theme.text3),
                    row_state(
                        if settings.websearch_enabled {
                            RowState::On
                        } else {
                            RowState::Off
                        },
                        theme,
                    ),
                ]),
                selected,
                theme,
            ));
            // The rows always carry their add row; empty means no
            // provider above it.
            if settings.websearch.iter().all(|row| row.add) {
                lines.extend(settings_hint("no providers in this profile", theme, width));
                lines.extend(settings_hint(
                    "the add row below installs one, or export a BRAVE_SEARCH_API_KEY / \
                     EXA_API_KEY / TAVILY_API_KEY / OPENCODE_API_KEY",
                    theme,
                    width,
                ));
            }
            for (index, row) in settings.websearch.iter().enumerate() {
                // The add row is the sentinel closing the vec; the
                // hand-built line below renders it, the loop draws
                // providers only.
                if row.add {
                    continue;
                }
                let visual = index + 1;
                let selected = visual == settings.row;
                row_hits.push((lines.len(), SettingsHit::PageRow(visual)));
                // The position is the chain's truth: `search` walks
                // 1.., first success wins. An unordered row lists
                // dim, inert, and `[` enrolls it.
                let dim = !row.ordered;
                let line = Line::from(vec![
                    super::chrome::marker(selected, theme),
                    Span::raw(match row.position {
                        Some(position) => format!("{position}."),
                        None => "\u{b7}".to_owned(),
                    })
                    .fg(if dim { theme.text3 } else { theme.text2 }),
                    Span::raw(" ").fg(theme.text3),
                    Span::raw(row.name.clone()).fg(if dim { theme.text3 } else { theme.text }),
                    Span::raw(format!(" \u{b7} {}", row.kind)).fg(theme.text3),
                ]);
                lines.push(settings_row(line, selected, theme));
            }
            // The switch row shifts the vec's indexes by one: the
            // sentinel's row is the vec's last index plus one.
            let add = settings.websearch.len();
            let selected = settings.row == add;
            row_hits.push((lines.len(), SettingsHit::PageRow(add)));
            lines.push(settings_row(
                Line::from(vec![
                    super::chrome::marker(selected, theme),
                    Span::raw("+ Add a provider...").fg(theme.text2),
                ]),
                selected,
                theme,
            ));
            lines.push(Line::default());
            (lines, footer(&hints), row_hits)
        }
        SettingsSection::Decision => {
            let mut row_hits = Vec::new();
            // The switch row leads, the web search page's shape.
            let selected = settings.row == 0;
            row_hits.push((lines.len(), SettingsHit::PageRow(0)));
            lines.push(settings_row(
                Line::from(vec![
                    super::chrome::marker(selected, theme),
                    Span::raw("Decision models").fg(theme.text),
                    Span::raw("  ").fg(theme.text3),
                    row_state(
                        if settings.decision_enabled {
                            RowState::On
                        } else {
                            RowState::Off
                        },
                        theme,
                    ),
                ]),
                selected,
                theme,
            ));
            if settings.decision.iter().all(|row| row.add) {
                lines.extend(settings_hint(
                    "no decision models in this profile",
                    theme,
                    width,
                ));
            }
            for (index, row) in settings.decision.iter().enumerate() {
                // The add row is the sentinel closing the vec; the
                // hand-built line below renders it, the loop draws
                // instances only.
                if row.add {
                    continue;
                }
                let visual = index + 1;
                let selected = visual == settings.row;
                row_hits.push((lines.len(), SettingsHit::PageRow(visual)));
                // The kind shows as stored, the file's spelling, the
                // web search rows' rule.
                let mut detail = format!("{} · {}", row.kind, row.model);
                if let Some(url) = &row.base_url {
                    detail.push_str(&format!(" · {url}"));
                }
                let mut states = Vec::new();
                if !row.keyed {
                    states.push(RowState::NoKey);
                }
                if row.default {
                    states.push(RowState::Default);
                }
                let mut spans = vec![
                    super::chrome::marker(selected, theme),
                    Span::raw(row.name.clone()).fg(theme.text),
                    Span::raw(format!(" · {detail}")).fg(theme.text3),
                ];
                if !states.is_empty() {
                    spans.push(Span::raw("  ").fg(theme.text3));
                    spans.extend(row_states(&states, theme));
                }
                let line = Line::from(spans);
                // An endpoint makes a row longer than a narrow pane:
                // it wraps, and the first line carries the click.
                lines.extend(
                    wrap_line(&line, width)
                        .into_iter()
                        .enumerate()
                        .map(|(index, line)| settings_row(line, selected && index == 0, theme)),
                );
            }
            let add = settings.decision.len();
            let selected = settings.row == add;
            row_hits.push((lines.len(), SettingsHit::PageRow(add)));
            lines.push(settings_row(
                Line::from(vec![
                    super::chrome::marker(selected, theme),
                    Span::raw("+ Add a decision model...").fg(theme.text2),
                ]),
                selected,
                theme,
            ));
            lines.push(Line::default());
            (lines, footer(&hints), row_hits)
        }
        SettingsSection::Usage => {
            let allowance_value: Vec<Span<'static>> = match &settings.allowance {
                Some((backend, Some(allowance))) => {
                    let mut spans = vec![
                        Span::raw(format!("{backend} · ")).fg(theme.text),
                        Span::raw(allowance.amount.clone()).fg(theme.text),
                    ];
                    if !allowance.kind.is_empty() {
                        spans.push(Span::raw(format!(" {}", allowance.kind)).fg(theme.text3));
                    }
                    spans
                }
                Some((backend, None)) => {
                    vec![Span::raw(format!("{backend} · nothing reported")).fg(theme.text3)]
                }
                None => {
                    vec![Span::raw("no allowance from this backend".to_owned()).fg(theme.text3)]
                }
            };
            let cost = if settings.session_cost >= 0.01 || settings.session_cost == 0.0 {
                format!("${:.2}", settings.session_cost)
            } else {
                format!("${:.4}", settings.session_cost)
            };
            let last_turn = match settings.last_turn {
                Some(usage) => Span::raw(format!(
                    "{} in · {} cached · {} out",
                    format_tokens(Some(u64::from(usage.input_tokens))),
                    format_tokens(Some(u64::from(usage.cached_input_tokens))),
                    format_tokens(Some(u64::from(usage.output_tokens))),
                ))
                .fg(theme.text),
                None => Span::raw("no turn finished yet".to_owned()).fg(theme.text3),
            };
            lines.extend(wrap_line(
                &Line::from(
                    std::iter::once(Span::raw(format!("{:<18}", "Allowance")).fg(theme.text3))
                        .chain(allowance_value)
                        .collect::<Vec<_>>(),
                ),
                width,
            ));
            lines.extend(settings_field(
                "Session",
                Span::raw(cost).fg(theme.text),
                theme,
                width,
            ));
            lines.extend(settings_field("Last Turn", last_turn, theme, width));
            // The compaction benchmark, when the transcript is on: the
            // view's shape first, so the counters below have something
            // to point at.
            if let Some(stats) = settings.transcript {
                lines.extend(view_shape(&stats, theme, width));
                let cache = match stats.cache_hit_rate() {
                    Some(rate) => format!(
                        "{:.0}% · {} of {} tokens",
                        rate * 100.0,
                        format_tokens(Some(stats.cached_input_tokens)),
                        format_tokens(Some(stats.input_tokens)),
                    ),
                    None => "no usage yet".to_owned(),
                };
                lines.extend(settings_field(
                    "Cache",
                    Span::raw(cache).fg(theme.text),
                    theme,
                    width,
                ));
                let worker = if stats.summarizer_calls > 0 {
                    format!(
                        "worker {} calls, {} failed",
                        stats.summarizer_calls, stats.summarizer_failures
                    )
                } else {
                    "extractive".to_owned()
                };
                let compaction = format!(
                    "{}/{} requests viewed, {} flushes, block ~{} tokens, {}",
                    stats.viewed,
                    stats.requests,
                    stats.flushes,
                    usage_k(stats.block_tokens),
                    worker,
                );
                lines.extend(settings_field(
                    "Compaction",
                    Span::raw(compaction).fg(theme.text),
                    theme,
                    width,
                ));
            }
            // The detailed split: what the session's tokens bought,
            // each as its share of the total and in three counts. The
            // history rides every request, so a category's billed sum
            // dwarfs the content it stands for, and the log holds that
            // content once; the row without the other two reads as if
            // the session held millions of tokens of tool output.
            lines.push(Line::default());
            lines.push(Line::from(Span::raw("Detailed Session Usage")).bold());
            match settings.transcript {
                Some(stats) => {
                    let cache = match stats.cache_hit_rate() {
                        Some(rate) => format!("{:.0}% cached", rate * 100.0),
                        None => "no usage reported yet".to_owned(),
                    };
                    lines.extend(settings_hint(
                        &format!(
                            "sent is what one request carried on average, log is the \
                             conversation's own content counted once at about four bytes to \
                             the token, billed is the provider's sum over {} requests; {}",
                            stats.requests, cache,
                        ),
                        theme,
                        width,
                    ));
                    // No requests, no average: the rows would all read
                    // zero, which is what they say anyway.
                    let requests = stats.requests.max(1);
                    let billed = stats.usage.total();
                    lines.extend(settings_field(
                        "Total",
                        Span::raw(format!(
                            "{} sent \u{b7} ~{} log \u{b7} {} billed",
                            usage_k(billed / requests),
                            usage_k(stats.log_content.total()),
                            usage_k(billed),
                        ))
                        .fg(theme.text),
                        theme,
                        width,
                    ));
                    // The log figures line up with the breakdown's row
                    // order. The system prompt and the skills ride
                    // every request but live in no message, so the log
                    // holds none of them.
                    let of_log = [
                        None,
                        None,
                        Some(stats.log_content.tool_calls),
                        Some(stats.log_content.tool_results),
                        Some(stats.log_content.user_text),
                        Some(stats.log_content.assistant_text),
                    ];
                    for ((label, tokens), once) in stats.usage.labeled().into_iter().zip(of_log) {
                        let pct = if billed > 0 {
                            tokens as f64 / billed as f64 * 100.0
                        } else {
                            0.0
                        };
                        let once = match once {
                            Some(log) => format!("~{} log", usage_k(log)),
                            None => "no log".to_owned(),
                        };
                        let value = format!(
                            "{pct:.0}% {} sent \u{b7} {once} \u{b7} {} billed",
                            usage_k(tokens / requests),
                            usage_k(tokens),
                        );
                        lines.extend(settings_field(
                            label,
                            Span::raw(value).fg(theme.text),
                            theme,
                            width,
                        ));
                    }
                }
                None => {
                    lines.extend(settings_hint("no transcript in this session", theme, width));
                }
            }
            (lines, footer(&hints), Vec::new())
        }
        SettingsSection::Update => {
            let mut row_hits = Vec::new();
            let current = crate::update::current_version();
            lines.extend(settings_field(
                "Current",
                Span::raw(current.to_owned()).fg(theme.text),
                theme,
                width,
            ));
            let latest = match &settings.update.check {
                crate::screens::UpdateCheck::Idle => {
                    Span::raw("not checked yet".to_owned()).fg(theme.text3)
                }
                crate::screens::UpdateCheck::Checking => {
                    Span::raw("checking…".to_owned()).fg(theme.text3)
                }
                crate::screens::UpdateCheck::Done(Ok(latest)) => {
                    // The verdict rides the version: the channel's
                    // number beside this build's, colored by what a
                    // restart would bring.
                    let newer = crate::update::is_newer(latest, current);
                    Span::raw(format!(
                        "{latest}, {}",
                        if newer {
                            "update available"
                        } else {
                            "up to date"
                        }
                    ))
                    .fg(if newer { theme.warn } else { theme.ok })
                }
                crate::screens::UpdateCheck::Done(Err(err)) => {
                    Span::raw(err.clone()).fg(theme.warn)
                }
            };
            lines.extend(settings_field("Latest", latest, theme, width));
            lines.push(Line::default());
            // The install row. It lists dim until a check earned it, a
            // row that would refuse every enter must say so before the
            // enter.
            let rows = [("Update now", settings.update.update_available())];
            for (index, (label, enabled)) in rows.iter().enumerate() {
                let selected = index == settings.row;
                row_hits.push((lines.len(), SettingsHit::PageRow(index)));
                lines.push(settings_row(
                    Line::from(vec![
                        super::chrome::marker(selected, theme),
                        Span::raw((*label).to_owned()).fg(if *enabled {
                            theme.text2
                        } else {
                            theme.text3
                        }),
                    ]),
                    selected,
                    theme,
                ));
            }
            lines.push(Line::default());
            // The install run's outcome, when there is one: the
            // script's last lines (its final line names what landed
            // where), or why the run died.
            match &settings.update.install {
                crate::screens::UpdateInstall::Idle => {}
                crate::screens::UpdateInstall::Running => lines.extend(settings_hint(
                    "downloading and installing, this can take a minute",
                    theme,
                    width,
                )),
                crate::screens::UpdateInstall::Done(Ok(output)) => {
                    let tail: Vec<&str> = output.lines().rev().take(3).collect();
                    for line in tail.into_iter().rev() {
                        lines.extend(settings_hint(line, theme, width));
                    }
                    lines.extend(settings_hint(
                        "a restart picks the new version up",
                        theme,
                        width,
                    ));
                }
                crate::screens::UpdateInstall::Done(Err(err)) => {
                    lines.extend(settings_hint(
                        &format!("the install failed: {err}"),
                        theme,
                        width,
                    ));
                }
            }
            // Where the check that earned a greyed row would be pressed
            // is not the page's question: the startup check, `/update`
            // and `rhema update` are the ways to ask again.
            if !settings.update.update_available() {
                lines.extend(settings_hint(
                    "rhema checks at every start; /update asks again",
                    theme,
                    width,
                ));
            }
            (lines, footer(&hints), row_hits)
        }
        SettingsSection::About => {
            if let Some(rows) = logo_rows {
                // The image composites over these rows after the
                // frame; the version line sits one row under it.
                lines.extend(std::iter::repeat_n(Line::default(), usize::from(rows)));
                lines.push(Line::default());
            }
            lines.push(Line::from(
                Span::raw(format!("Rhema Code {}", env!("CARGO_PKG_VERSION"))).bold(),
            ));
            lines.extend(settings_field(
                "Website",
                Span::raw("https://rhema.rs".to_owned()).fg(theme.text),
                theme,
                width,
            ));
            lines.extend(settings_field(
                "Repository",
                Span::raw(env!("CARGO_PKG_REPOSITORY").to_owned()).fg(theme.text),
                theme,
                width,
            ));
            lines.extend(settings_field(
                "Config",
                Span::raw(settings.config_path.clone().unwrap_or_else(|| "-".into()))
                    .fg(theme.text),
                theme,
                width,
            ));
            lines.extend(settings_field(
                "Workspace",
                Span::raw(settings.workspace.clone()).fg(theme.text),
                theme,
                width,
            ));
            lines.extend(settings_field(
                "Profiles",
                Span::raw(settings.profile_count.to_string()).fg(theme.text),
                theme,
                width,
            ));
            (lines, footer(&hints), Vec::new())
        }
    };
    for line in lines.iter_mut().skip(PAGE_HEADER_ROWS as usize) {
        let style = line.style;
        let mut spans = vec![Span::raw(" ".repeat(PAGE_BODY_INDENT))];
        spans.append(&mut line.spans);
        *line = Line::from(spans).style(style);
    }
    (lines, footer, row_hits, cards)
}

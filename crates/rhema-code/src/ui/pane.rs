//! The transcript pane: partitioning into blocks, block rendering through
//! the wrap cache, and the per-line rendering underneath.

use crate::paste::PasteSpan;

use super::input::{chip_label, chip_spans, image_chip_label};
use super::*;
use crate::transcript;

/// One renderable unit of the transcript, the granularity the wrap
/// cache works at: one markdown response, one prompt, a tight run of
/// tool calls, a notice, or a system markdown block. Partitioning is
/// prefix-stable, appending lines extends the last block or adds one,
/// never rejoins an earlier one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Consecutive assistant lines: one markdown response, streaming or
    /// done.
    Response,
    /// A user prompt.
    User,
    /// A maximal run of tool-call lines; they sit tight together.
    ToolRun,
    /// A maximal run of session notifications: one left-aligned card
    /// per finish, stacked tight.
    Notification,
    /// A UI notice.
    Notice,
    /// A system-generated markdown block.
    Markdown,
}

/// A block: a half-open line range and its kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TranscriptBlock {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) kind: Kind,
}

/// A graphical bubble's geometry inside its block's rendered rows:
/// where its cap row sits, how tall the card runs, and where its left
/// edge sits in cells. The transcript render turns these into the arc
/// placements' screen coordinates; the wrap cache carries them beside
/// the rows they describe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BubbleGeom {
    /// The card's cap row, counted from its block's first rendered row.
    pub(crate) first_row: usize,
    /// The card's row count: cap, body, foot.
    pub(crate) rows: usize,
    /// The card's left edge, in cells from the row's own start.
    pub(crate) left: usize,
    /// The card's width in cells, corner to corner.
    pub(crate) width: usize,
    /// Which fill the graphics pass paints behind the card: the
    /// prompt's accent tint, or a notification's neutral one.
    pub(crate) fill: CardFill,
}

/// Partitions the transcript lines into blocks. A whitespace-only
/// assistant line with no response behind it is noise, models emit
/// empty text parts between tool calls, and belongs to no block.
pub(crate) fn partition(lines: &[transcript::Line]) -> Vec<TranscriptBlock> {
    let mut blocks = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let kind = match &lines[index] {
            transcript::Line::Assistant(text) => {
                if text.trim().is_empty() {
                    index += 1;
                    continue;
                }
                Kind::Response
            }
            transcript::Line::User { .. } => Kind::User,
            transcript::Line::ToolCall { .. } => Kind::ToolRun,
            transcript::Line::Notification(_) => Kind::Notification,
            transcript::Line::Notice(_) => Kind::Notice,
            transcript::Line::Markdown(_) => Kind::Markdown,
        };
        let start = index;
        index += 1;
        // A response runs while the lines stay assistant text. A tool
        // run also absorbs the model's empty text parts between calls:
        // they render as nothing and never end a run.
        match kind {
            Kind::Response => {
                while index < lines.len() && matches!(lines[index], transcript::Line::Assistant(_))
                {
                    index += 1;
                }
            }
            Kind::ToolRun => {
                while index < lines.len()
                    && match &lines[index] {
                        transcript::Line::ToolCall { .. } => true,
                        transcript::Line::Assistant(text) => text.trim().is_empty(),
                        _ => false,
                    }
                {
                    index += 1;
                }
            }
            Kind::Notification => {
                while matches!(lines.get(index), Some(transcript::Line::Notification(_))) {
                    index += 1;
                }
            }
            _ => {}
        }
        blocks.push(TranscriptBlock {
            start,
            end: index,
            kind,
        });
    }
    blocks
}

/// The banner's update line: the startup check found a release above
/// this build. One sentence carrying the three ways to install it, in
/// the color the settings page paints the same verdict.
fn update_notice(theme: &Theme) -> Line<'static> {
    Line::from(vec![
        Span::raw("A new update is available. Go to Settings -> Update, use ").fg(theme.warn),
        Span::raw("/update").fg(theme.warn).bold(),
        Span::raw(" or ").fg(theme.warn),
        Span::raw("rhema update").fg(theme.warn).bold(),
        Span::raw(".").fg(theme.warn),
    ])
}

/// The missing tools strip as one transcript row: the dim label, the
/// tool names in the text color, and the ask that installs them.
pub(crate) fn missing_tools_line(app: &App, theme: &Theme) -> Line<'static> {
    let mut line = Line::from(Span::raw("missing tools: ").fg(theme.text3));
    for (index, tool) in app.missing_tools.iter().enumerate() {
        if index > 0 {
            line.push_span(Span::raw(", ").fg(theme.text3));
        }
        line.push_span(Span::raw(tool.clone()).fg(theme.text2));
    }
    line.push_span(Span::raw(", ask the agent to install them").fg(theme.text3));
    line
}

pub(crate) fn render_transcript(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    theme: &Theme,
    occlusions: &[Rect],
) {
    let inner = Rect {
        x: area.x + 1,
        width: area.width.saturating_sub(2),
        ..area
    };

    // Wrapping is done here rather than by Paragraph so the row count is
    // exact: the scroll offset is expressed in rendered rows.
    let width = inner.width.saturating_sub(2) as usize;
    let lines = app.transcript.lines();
    let blocks = partition(lines);
    // The cards draw whole only when the sprites can round them: the
    // protocol, and a fill an RGB a sprite can bake in.
    let graphics = app.graphics && theme.prompt_fill_rgb().is_some();

    // The cached prefix: blocks whose range, first line, and mutation
    // watermark all still agree. A width or theme change, or a rebuilt
    // transcript (every block dirty), answers for none.
    let reusable = {
        let cache = &app.transcript_cache;
        if cache.width == width
            && cache.theme == Some(*theme)
            && cache.icons == Some(app.options.icons)
            && cache.epoch == app.transcript_epoch
        {
            blocks
                .iter()
                .zip(cache.blocks.iter())
                .take_while(|(block, cached)| {
                    block.start == cached.start
                        && block.end == cached.end
                        && block.end <= app.transcript.dirty_from()
                        && lines[block.start] == cached.first
                })
                .count()
        } else {
            0
        }
    };
    {
        let cache = &mut app.transcript_cache;
        cache.width = width;
        cache.theme = Some(*theme);
        cache.icons = Some(app.options.icons);
        cache.epoch = app.transcript_epoch;
        cache.blocks.truncate(reusable);
    }

    // The canvas of rows: the banner, then the blocks with their
    // separators. Blocks read apart: a prompt, a response, and a tool
    // run each end below a blank row, tool lines sit tight against
    // each other, notices and markdown take no trailing air.
    let banner = Line::from(vec![
        Span::raw("ῥ ").fg(theme.accent_text).bold(),
        Span::raw("rhema").bold(),
        // The TUI's name, lighter than the brand mark.
        Span::raw(" code").fg(theme.accent_text),
        // What tree this binary came from, floor-lit: identity,
        // not content.
        Span::raw(format!("  {}", crate::VERSION_LABEL)).fg(theme.text3),
    ]);
    let mut header: Vec<Line> = wrap_line(&banner, width);
    // The startup check's answer, when it found a release above this
    // build: right under the banner that names the build, so the first
    // screen says there is one. It scrolls away with the banner; the
    // settings' Update page and `/update` stay.
    if app.update.update_pending() {
        header.extend(wrap_line(&update_notice(theme), width));
    }
    // The banner always ends on a blank row, separating it (and the
    // notice when there is one) from the conversation or the tools
    // strip below.
    header.push(Line::from(""));
    // The startup tools strip: one row under the banner naming the
    // probed tools this machine misses, and the ask that installs them.
    // It rides the transcript canvas, so it shows once with the banner
    // and scrolls away as the conversation starts; the prompt's
    // environment section carries the same facts from the first turn
    // on, and a strip pinned over the prompt would repeat every frame.
    // Passive by design: the install goes through the agent and its
    // approval gate, where a password-prompting `sudo` is a
    // conversation, not a keystroke.
    if !app.missing_tools.is_empty() {
        header.extend(wrap_line(&missing_tools_line(app, theme), width));
        header.push(Line::from(""));
    }

    // The canvas lays out in two passes, so a frame costs what the
    // viewport holds, not what the session does. This pass walks the
    // blocks and records where each lands in rendered rows without
    // keeping a single row alive: a cached block answers with its
    // cached row count, a missed block renders once and moves its rows
    // straight into the cache, so the window pass below reads every
    // block the same way. Separators ride the accounting, one blank
    // row above a block that follows a prompt, a response, a tool run
    // or a notification.
    let mut block_spans: Vec<(usize, usize)> = Vec::with_capacity(blocks.len());
    let mut block_top = header.len();
    for (index, block) in blocks.iter().enumerate() {
        if index > 0
            && matches!(
                blocks[index - 1].kind,
                Kind::Response | Kind::User | Kind::ToolRun | Kind::Notification
            )
        {
            block_top += 1;
        }
        let count = if index < reusable {
            app.transcript_cache.blocks[index].rows.len()
        } else {
            let (rendered, geoms, links) = render_block(lines, block, theme, width, app.icons);
            let count = rendered.len();
            let cached = CachedBlock {
                start: block.start,
                end: block.end,
                first: lines[block.start].clone(),
                bubbles: geoms,
                rows: rendered,
                links,
            };
            let cache = &mut app.transcript_cache;
            if index < cache.blocks.len() {
                cache.blocks[index] = cached;
            } else {
                cache.blocks.push(cached);
            }
            count
        };
        block_spans.push((block_top, count));
        block_top += count;
    }
    // A user prompt as the last block keeps its trailing air: the blank
    // row below it is canvas too, and the scroll bounds answer for it.
    let trailing_blank = matches!(blocks.last().map(|block| block.kind), Some(Kind::User));
    let total = block_top + usize::from(trailing_blank);

    let visible = inner.height as usize;
    let max_top = total.saturating_sub(visible);
    // PgUp has no content bound at press time, so the offset can sit
    // above the top; clamping here keeps PgDn answering immediately
    // instead of burning the surplus first.
    app.chat.scroll = app.chat.scroll.min(max_top);
    // A selection pins the row it started on. Streaming appends rows
    // below, and following the bottom would slide the selected text up
    // under the pointer; holding the top keeps the highlight on the
    // words the drag covered. The offset stays in step with the pinned
    // top, so clearing the selection resumes from the view the user
    // saw instead of jumping back to the live tail.
    let top = match app.selection {
        Some(selection) => {
            let top = selection.viewport_top.min(max_top);
            app.chat.scroll = max_top - top;
            top
        }
        None => max_top - app.chat.scroll,
    };
    let bottom = top + visible;
    // The window pass. The layout is known and the offset clamped, so
    // the rows the frame draws can be named block by block: each block
    // under the window hands over the slice of its cached rows the
    // viewport covers, and a block entirely outside hands over
    // nothing. This is the only place rows are cloned, and it clones
    // what the viewport holds however long the session runs. The rows
    // stay sliced rather than handed to `Paragraph::scroll`, whose
    // `u16` offset stops at 65 535.
    let mut window: Vec<Line> = Vec::with_capacity(visible);
    if top < header.len() {
        let end = header.len().min(bottom);
        window.extend(header.into_iter().skip(top).take(end - top));
    }
    let mut bubbles: Vec<(usize, BubbleGeom)> = Vec::new();
    // Link labels in canvas-row coordinates, re-based off the cache's
    // block-relative rows; the mapping below slices them to the
    // viewport.
    let mut block_links: Vec<crate::markdown::LinkSpan> = Vec::new();
    let cache = &app.transcript_cache;
    for (index, &(block_top, count)) in block_spans.iter().enumerate() {
        // The separator is drawn only where the layout pass reserved
        // one: a block after a notice or a markdown block sits tight
        // under it, and `block_top - 1` there is that block's own last
        // row, not air. Pushing a blank anyway would add a row the
        // canvas never counted, and every row below it would draw one
        // line lower than the row the card math records, the bubble's
        // background image a line above its frame.
        let separated = index > 0
            && matches!(
                blocks[index - 1].kind,
                Kind::Response | Kind::User | Kind::ToolRun | Kind::Notification
            );
        let separator = block_top.saturating_sub(1);
        if separated && separator >= top && separator < bottom {
            window.push(Line::from(""));
        }
        let block_bottom = block_top + count;
        if block_bottom <= top {
            continue;
        }
        if block_top >= bottom {
            break;
        }
        let cached = &cache.blocks[index];
        let start = top.saturating_sub(block_top);
        let end = block_bottom.min(bottom) - block_top;
        window.extend(cached.rows[start..end].iter().cloned());
        for geometry in &cached.bubbles {
            bubbles.push((block_top + geometry.first_row, *geometry));
        }
        for link in &cached.links {
            block_links.push(crate::markdown::LinkSpan {
                row: block_top + link.row,
                ..link.clone()
            });
        }
    }
    if trailing_blank {
        let row = total - 1;
        if row >= top && row < bottom {
            window.push(Line::from(""));
        }
    }

    // The links the window shows, mapped from canvas rows onto screen
    // cells. A run absent from the window is not clickable, and the
    // full URL stays beside the cells rather than in the text.
    let links: Vec<crate::app::selection::LinkHit> = block_links
        .iter()
        .filter_map(|link| {
            let row = link.row.checked_sub(top)?;
            if row >= visible {
                return None;
            }
            let start = link.start;
            let width = link.end.saturating_sub(link.start);
            if width == 0 || start >= inner.width as usize {
                return None;
            }
            Some(crate::app::selection::LinkHit {
                area: Rect::new(
                    inner.x + start as u16,
                    inner.y + row as u16,
                    width.min(inner.width as usize - start) as u16,
                    1,
                ),
                url: link.url.clone(),
            })
        })
        .collect();
    // The prompt card: the screen cells its sprites cover, restated
    // for the runner's graphics pass. The card is a nine-slice, four
    // corner arcs at one cell each, the four edges and the interior as
    // half-cell-padded strips the placements stretch, sliced against
    // the viewport, so a
    // bubble scrolled half out of the well records only the pieces
    // that fit and no sprite crosses under the input. The popups clip
    // it too: the card sits under the text layer, but a piece crossing
    // a dialog would tint it.
    app.bubble_pieces = Vec::new();
    if graphics {
        for (first_row, geometry) in &bubbles {
            let first_row = *first_row as isize - top as isize;
            let left = inner.x + geometry.left as u16;
            for piece in card_pieces(geometry, first_row, left, inner.y, visible) {
                let rect = Rect::new(piece.col, piece.row, piece.cols, piece.rows);
                if occlusions.iter().any(|dialog| dialog.intersects(rect)) {
                    continue;
                }
                app.bubble_pieces.push(piece);
            }
        }
    }
    // Slots ride the list's order: one per piece, stable across the
    // frames that keep the same pieces, so the runner's placement ids
    // stay put and a scroll moves placements instead of deleting and
    // re-placing them.
    for (index, piece) in app.bubble_pieces.iter_mut().enumerate() {
        piece.slot = index as u16 + 1;
    }
    // The rows the frame draws, as plain text: the cells a mouse
    // selection maps onto and copies from.
    let visible_rows: Vec<String> = window
        .iter()
        .take(visible)
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect()
        })
        .collect();
    // The bubbles the window shows, in viewport rows: a selection
    // reads their messages and skips their frames. A card scrolled
    // partly above the window keeps its true cap row, negative here, so
    // only the rows still drawn count as frame.
    let visible_bubbles: Vec<crate::app::selection::BubbleHit> = bubbles
        .iter()
        .filter_map(|(first_row, geometry)| {
            let row = *first_row as isize - top as isize;
            if row + geometry.rows as isize <= 0 || row >= visible as isize {
                return None;
            }
            Some(crate::app::selection::BubbleHit {
                row,
                rows: geometry.rows,
                left: geometry.left,
                width: geometry.width,
            })
        })
        .collect();
    frame.render_widget(
        Paragraph::new(window).style(Style::default().bg(theme.sunken).fg(theme.text)),
        inner,
    );
    app.transcript_view = crate::app::selection::TranscriptView {
        area: inner,
        top,
        rows: visible_rows,
        rail: None,
        links,
        bubbles: visible_bubbles,
    };
    if let Some(selection) = app.selection {
        crate::app::selection::highlight(frame, &app.transcript_view, selection);
    }
    // The rail draws last: over the text and the selection highlight,
    // since it is a control, not content. It is a history affordance,
    // off at the live tail, so the reading column stays clean until
    // the reader leaves it. A drag keeps it on even when the drag
    // reaches the tail: the control must not vanish under the pointer.
    if app.options.scrollbar && (app.chat.scroll > 0 || app.rail_drag) {
        app.transcript_view.rail = render_scroll_rail(frame, inner, total, visible, top, theme);
    }
    // The pass re-drew every block from the watermark on, so the cache
    // holds the lines as they stand and the watermark lifts until the
    // next in-place mutation reopens the range. The lift waits for the
    // window pass so the `lines` borrow the blocks render from has
    // fallen.
    app.transcript.clear_dirty();
}

/// One card's nine-slice pieces, clipped to a viewport. `first_row`
/// is the cap's row relative to the viewport's first row, negative
/// when the card starts above it, `left` the card's left column on
/// screen, `viewport_y` and `viewport_rows` the rows the frame holds:
/// a piece anchors on whole cells, so every cell it claims must be a
/// viewport cell. The pieces are ordered cap, body, foot, and carry no
/// slot: the caller numbers them.
pub(crate) fn card_pieces(
    geometry: &BubbleGeom,
    first_row: isize,
    left: u16,
    viewport_y: u16,
    viewport_rows: usize,
) -> Vec<BubblePiece> {
    let height = geometry.rows as isize;
    let last = (viewport_rows as isize - 1).min(first_row + height - 1);
    let first = first_row.max(0);
    if viewport_rows == 0 || first > last {
        return Vec::new();
    }
    let width = geometry.width as u16;
    let right = left + width - 1;
    // A relative row's screen row: the viewport's origin plus the row.
    let screen_y = |row: isize| viewport_y + row as u16;
    let offset = geometry.fill.sprite_offset();
    let mut card: Vec<BubblePiece> = Vec::new();
    let mut edge = |sprite: u32, col: u16, row: u16, cols: u16, rows: u16| {
        card.push(BubblePiece {
            sprite: sprite + offset,
            col,
            row,
            cols,
            rows,
            slot: 0,
        });
    };
    // The cap band: the two arcs and the rule between them. Drawn
    // only when the cap row itself is in the viewport.
    if first_row >= 0 {
        let row = screen_y(first_row);
        edge(
            crate::term_image::Corner::TopLeft.sprite_id(),
            left,
            row,
            1,
            1,
        );
        edge(
            crate::term_image::Edge::Top.sprite_id(),
            left + 1,
            row,
            width - 2,
            1,
        );
        edge(
            crate::term_image::Corner::TopRight.sprite_id(),
            right,
            row,
            1,
            1,
        );
    }
    // The interior band: the fill and the two sides it runs between.
    // A card scrolled above the viewport fills from its first row.
    let body_top = (first_row + 1).max(0);
    let body_foot = (first_row + height - 2).min(last);
    if body_top <= body_foot {
        let rows = (body_foot - body_top + 1) as u16;
        let row = screen_y(body_top);
        edge(
            crate::term_image::Edge::Left.sprite_id(),
            left,
            row,
            1,
            rows,
        );
        edge(
            crate::term_image::Edge::Fill.sprite_id(),
            left + 1,
            row,
            width - 2,
            rows,
        );
        edge(
            crate::term_image::Edge::Right.sprite_id(),
            right,
            row,
            1,
            rows,
        );
    }
    // The foot band: the rule and its two arcs, drawn only when the
    // foot row itself is in the viewport.
    if last == first_row + height - 1 {
        let row = screen_y(last);
        edge(
            crate::term_image::Corner::BottomLeft.sprite_id(),
            left,
            row,
            1,
            1,
        );
        edge(
            crate::term_image::Edge::Bottom.sprite_id(),
            left + 1,
            row,
            width - 2,
            1,
        );
        edge(
            crate::term_image::Corner::BottomRight.sprite_id(),
            right,
            row,
            1,
            1,
        );
    }
    card
}

/// The scroll rail in the transcript's right margin: one half-block
/// column whose brighter thumb marks the visible window in the whole
/// content. It only draws when the rows run past the viewport, so a
/// short conversation keeps a clean right edge, and it stays inside
/// the two cells the wrap width already leaves free, so showing it
/// never re-wraps a block. The returned rail is the pointer's hit
/// target; `None` means nothing to drag.
fn render_scroll_rail(
    frame: &mut Frame,
    area: Rect,
    total: usize,
    visible: usize,
    top: usize,
    theme: &Theme,
) -> Option<crate::app::selection::ScrollRail> {
    // A one-row viewport cannot show a thumb that means anything.
    if area.width == 0 || visible < 2 || total <= visible {
        return None;
    }
    let rail = crate::app::selection::ScrollRail {
        area: Rect::new(area.x + area.width - 1, area.y, 1, visible as u16),
        total,
        visible,
    };
    let (thumb_row, thumb_rows) = rail.thumb(top);
    let buffer = frame.buffer_mut();
    for row in 0..visible {
        let y = area.y + row as u16;
        let in_thumb = row >= thumb_row && row < thumb_row + thumb_rows;
        let color = if in_thumb { theme.text3 } else { theme.border };
        if let Some(cell) = buffer.cell_mut((rail.area.x, y)) {
            cell.set_symbol("▐");
            cell.set_fg(color);
            // The rail is chrome, not content: a selection covering
            // it must not reverse it into a solid block.
            cell.modifier = ratatui::style::Modifier::empty();
        }
    }
    Some(rail)
}

/// Renders one block's wrapped content rows at `width`, the separators
/// between blocks live at assembly, so a block's rows are cacheable
/// regardless of what comes after it. A graphical prompt block also
/// reports its cards' geometry, in the same row coordinates the rows
/// use; markdown links report the cells their labels cover.
pub(crate) fn render_block(
    lines: &[transcript::Line],
    block: &TranscriptBlock,
    theme: &Theme,
    width: usize,
    icons: &'static crate::icons::Icons,
) -> (
    Vec<Line<'static>>,
    Vec<BubbleGeom>,
    Vec<crate::markdown::LinkSpan>,
) {
    let mut bubbles: Vec<BubbleGeom> = Vec::new();
    let range = &lines[block.start..block.end];
    let (raw, raw_links): (Vec<Line<'static>>, Vec<crate::markdown::LinkSpan>) = match block.kind {
        Kind::Response => {
            // One markdown response. The bullet marks the turn's
            // closing message: a response followed by tool runs is the
            // model's mid-turn narration and goes unmarked, so the
            // bullet singles out the answer the turn ends on.
            let closing = !lines[block.end..]
                .iter()
                .take_while(|line| !matches!(line, transcript::Line::User { .. }))
                .any(|line| matches!(line, transcript::Line::ToolCall { .. }));
            let source = range
                .iter()
                .filter_map(|line| match line {
                    transcript::Line::Assistant(text) => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            let (lines, mut links) =
                crate::markdown::render_markdown_with_links(&source, theme, width);
            let rows = lines
                .into_iter()
                .enumerate()
                .map(|(index, mut line)| {
                    if index == 0 && closing {
                        line.spans.insert(
                            0,
                            Span::styled("● ", Style::default().fg(theme.accent_text)),
                        );
                    }
                    line
                })
                .collect();
            // The bullet shifts the first row's cells by its own width.
            if closing {
                for link in &mut links {
                    if link.row == 0 {
                        link.start += 2;
                        link.end += 2;
                    }
                }
            }
            (rows, links)
        }
        Kind::User => {
            let mut rows: Vec<Line<'static>> = Vec::new();
            for (text, images, pastes) in range.iter().filter_map(|line| match line {
                transcript::Line::User {
                    text,
                    images,
                    pastes,
                } => Some((text.as_str(), images, pastes.as_slice())),
                _ => None,
            }) {
                let (mut bubble_rows, geometry) = render_user(text, images, pastes, theme, width);
                if let Some(geometry) = geometry {
                    bubbles.push(BubbleGeom {
                        first_row: rows.len() + geometry.first_row,
                        ..geometry
                    });
                }
                rows.append(&mut bubble_rows);
            }
            (rows, Vec::new())
        }
        Kind::Notification => {
            let mut rows: Vec<Line<'static>> = Vec::new();
            for text in range.iter().filter_map(|line| match line {
                transcript::Line::Notification(text) => Some(text.as_str()),
                _ => None,
            }) {
                let (mut card_rows, mut geoms) = render_notification(text, theme, width);
                for geometry in geoms.iter_mut() {
                    geometry.first_row += rows.len();
                }
                bubbles.extend(geoms);
                rows.append(&mut card_rows);
            }
            (rows, Vec::new())
        }
        // The run's absorbed empty text parts render as nothing.
        Kind::ToolRun => (
            range
                .iter()
                .flat_map(|line| match line {
                    transcript::Line::ToolCall {
                        name,
                        args,
                        ok,
                        code,
                        job_id,
                        ..
                    } => tool_call_rows(
                        name,
                        args,
                        *ok,
                        *code,
                        job_id.as_deref(),
                        width,
                        theme,
                        icons,
                    ),
                    _ => Vec::new(),
                })
                .collect(),
            Vec::new(),
        ),
        Kind::Notice => (
            range
                .iter()
                .map(|line| render_line(line, theme, icons))
                .collect(),
            Vec::new(),
        ),
        Kind::Markdown => {
            let mut rows = Vec::new();
            let mut links = Vec::new();
            for source in range.iter().filter_map(|line| match line {
                transcript::Line::Markdown(source) => Some(source.as_str()),
                _ => None,
            }) {
                let (rendered, mut spans) =
                    crate::markdown::render_markdown_with_links(source, theme, width);
                let base = rows.len();
                for link in &mut spans {
                    link.row += base;
                }
                rows.extend(rendered);
                links.append(&mut spans);
            }
            (rows, links)
        }
    };
    if block.kind == Kind::User {
        // A prompt arrives already wrapped to its bubble's width and
        // filled out to the row: re-wrapping would drop the right-side
        // padding that holds the bubble against the edge.
        return (raw, bubbles, Vec::new());
    }
    let (rows, links) = wrap_links(raw, raw_links, width);
    (rows, bubbles, links)
}

/// Wraps a block's raw rows to `width` and moves each link's cell run to
/// the row it landed on.
fn wrap_links(
    raw: Vec<Line<'static>>,
    links: Vec<crate::markdown::LinkSpan>,
    width: usize,
) -> (Vec<Line<'static>>, Vec<crate::markdown::LinkSpan>) {
    let mut rows: Vec<Line<'static>> = Vec::new();
    let mut out: Vec<crate::markdown::LinkSpan> = Vec::new();
    for (index, line) in raw.iter().enumerate() {
        let line_links: Vec<crate::markdown::LinkSpan> = links
            .iter()
            .filter(|link| link.row == index)
            .cloned()
            .collect();
        let (wrapped, mut landed) = super::wrap_line_with_links(line, width, &line_links);
        let base = rows.len();
        for link in &mut landed {
            link.row += base;
        }
        rows.extend(wrapped);
        out.append(&mut landed);
    }
    (rows, out)
}

/// The share of the transcript width a prompt bubble may occupy: at
/// three quarters, a long prompt still reads as a message of its own,
/// with the model's output keeping the column's left side.
const BUBBLE_WIDTH_NUM: usize = 3;
/// Denominator of [`BUBBLE_WIDTH_NUM`].
const BUBBLE_WIDTH_DEN: usize = 4;
/// The cells a bubble spends on its frame: two border cells and one
/// padding cell on each side.
const BUBBLE_CHROME: usize = 4;

/// A prompt's body rows before wrapping: one span list per logical line,
/// with each recorded paste and image as its chip. Shared by the bubble
/// and the single-row fallback.
fn user_body(
    text: &str,
    images: &[Image],
    pastes: &[PasteSpan],
    theme: &Theme,
) -> Vec<Vec<Span<'static>>> {
    let mut rows: Vec<Vec<Span<'static>>> = vec![Vec::new()];
    let mut anchors = 0usize;
    let mut cursor = 0usize;
    // A span's bytes must land on the text's boundaries; a stale note (a
    // message edited outside the frontend) is dropped, and the payload
    // renders as plain text.
    for span in pastes {
        let Some(before) = text.get(cursor..span.start) else {
            continue;
        };
        if span.end > text.len() || !text.is_char_boundary(span.end) {
            continue;
        }
        push_text_rows(&mut rows, before);
        rows.last_mut()
            .unwrap()
            .extend(chip_spans(chip_label(span.lines, anchors), theme));
        anchors += 1;
        cursor = span.end;
    }
    push_text_rows(&mut rows, &text[cursor..]);
    // The images ride after the text, on its last row: they have no
    // inline form to sit inside.
    for image in images {
        rows.last_mut()
            .unwrap()
            .extend(chip_spans(image_chip_label(image, anchors), theme));
        anchors += 1;
    }
    rows
}

/// Appends `text` to `rows`, one row per newline.
fn push_text_rows(rows: &mut Vec<Vec<Span<'static>>>, text: &str) {
    for (index, line_text) in text.split('\n').enumerate() {
        if index > 0 {
            rows.push(Vec::new());
        }
        if !line_text.is_empty() {
            rows.last_mut()
                .unwrap()
                .push(Span::raw(line_text.to_owned()));
        }
    }
}

/// A submitted prompt as a chat bubble: right-aligned, at most three
/// quarters of the column wide, the palette's drawn rounded frame. The
/// frame carries no background, every cell stays on the page's
/// ground, so nothing bleeds around the bubble and `background:
/// native` keeps the terminal's own ground inside it. Where the
/// graphics protocol is available the runner lays the prompt card,
/// the tint, rounded by the same four anti-aliased arcs, underneath
/// the whole frame, under the text layer, so the drawn bubble gains
/// its background back without a cell painting over the page. A paste
/// renders as its chip (id and size, the body hidden).
/// The geometry rides along for the runner's card.
pub(crate) fn render_user(
    text: &str,
    images: &[Image],
    pastes: &[PasteSpan],
    theme: &Theme,
    width: usize,
) -> (Vec<Line<'static>>, Option<BubbleGeom>) {
    let body = user_body(text, images, pastes, theme);
    bubble_card(body, width, true, theme, CardFill::Prompt)
}

/// A session notification as its own card: the same bubble frame, but
/// hugging the left edge and painted with the neutral fill. The
/// alignment and the fill carry the whole read, this is neither the
/// reader's prompt nor the model's response, so the text itself
/// carries no marker and no status hue. One card per finish; a run of
/// finishes stacks them tight.
pub(crate) fn render_notification(
    text: &str,
    theme: &Theme,
    width: usize,
) -> (Vec<Line<'static>>, Vec<BubbleGeom>) {
    // A card body is rows, never line breaks: a feed's text can carry a
    // heredoc or a wrapped error report, and a control glyph left in a
    // span would join its words when the terminal draws.
    let text = crate::transcript::one_row(text);
    let body = vec![vec![Span::styled(text, Style::default().fg(theme.text))]];
    let (rows, geometry) = bubble_card(body, width, false, theme, CardFill::Notice);
    (rows, geometry.into_iter().collect())
}

/// Which card a bubble is: the reader's prompt, or a session
/// notification. The card the graphics pass paints under the frame,
/// and with it the sprite set the placements reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CardFill {
    /// The prompt card: the palette's accent tint.
    Prompt,
    /// The notification card: the palette's neutral lift.
    Notice,
}

impl CardFill {
    /// The sprite-id offset this card's set transmits under: the
    /// prompt set sits at the base, the notification set one width
    /// above it.
    fn sprite_offset(self) -> u32 {
        match self {
            CardFill::Prompt => 0,
            CardFill::Notice => crate::term_image::NOTICE_SPRITE_OFFSET,
        }
    }
}

/// Frames body rows as a bubble: the rounded cap and foot, one pad
/// cell each side, hugging its longest row up to the quarter-share
/// cap, at the right edge for a prompt, the left for a notification.
/// An empty body still draws a frame. Returns the rows and the card
/// geometry the graphics pass paints behind them.
fn bubble_card(
    body: Vec<Vec<Span<'static>>>,
    width: usize,
    align_right: bool,
    theme: &Theme,
    fill: CardFill,
) -> (Vec<Line<'static>>, Option<BubbleGeom>) {
    if width < BUBBLE_CHROME + 1 {
        // Too narrow for a frame: the text uses the cells it has.
        let rows = body
            .into_iter()
            .flat_map(|spans| wrap_line(&Line::from(spans), width))
            .collect();
        return (rows, None);
    }
    let max_width = (width * BUBBLE_WIDTH_NUM / BUBBLE_WIDTH_DEN)
        .max(BUBBLE_CHROME + 1)
        .min(width);
    let padded = max_width - BUBBLE_CHROME;
    let wrapped: Vec<Line<'static>> = body
        .into_iter()
        .flat_map(|spans| wrap_line(&Line::from(spans), padded))
        .collect();
    let widest = wrapped.iter().map(Line::width).max().unwrap_or(0);
    let bubble_width = (widest + BUBBLE_CHROME).min(max_width);
    let content_width = bubble_width - BUBBLE_CHROME;
    let left = if align_right { width - bubble_width } else { 0 };

    let mut rows = Vec::with_capacity(wrapped.len() + 2);
    rows.push(bubble_edge(left, '╭', '╮', bubble_width, theme));
    for line in wrapped {
        let used = line.width().min(content_width);
        let mut spans = Vec::with_capacity(line.spans.len() + 4);
        if left > 0 {
            spans.push(Span::raw(" ".repeat(left)));
        }
        spans.push(Span::styled("│", bubble_edge_style(theme)));
        spans.push(Span::styled(" ", bubble_pad(theme)));
        spans.extend(line.spans.into_iter().map(|span| on_bubble(span, theme)));
        // The right padding, one cell at least: content_width - used
        // plus the pad cell before the border.
        spans.push(Span::styled(
            " ".repeat(content_width - used + 1),
            bubble_pad(theme),
        ));
        spans.push(Span::styled("│", bubble_edge_style(theme)));
        rows.push(Line::from(spans));
    }
    rows.push(bubble_edge(left, '╰', '╯', bubble_width, theme));
    let geometry = BubbleGeom {
        first_row: 0,
        rows: rows.len(),
        left,
        width: bubble_width,
        fill,
    };
    (rows, Some(geometry))
}

/// The bubble's interior pad cells: the ink only. The background
/// stays the page's, the protocol card (or nothing) sits behind it.
fn bubble_pad(theme: &Theme) -> Style {
    Style::default().fg(theme.text)
}

/// The bubble's frame ink: border glyphs on the page's own ground, no
/// fill of their own. A cell is the smallest thing a terminal paints,
/// so the card's tint stays inside the `│` cells and the frame reads as
/// an outline instead of a ring of colored cells.
fn bubble_edge_style(theme: &Theme) -> Style {
    Style::default().fg(theme.border_strong)
}

/// Puts a body span inside the frame: plain text takes the bubble's
/// ink, a chip keeps a card of its own. The light palettes give
/// `surface` and `elevated` the same value, so a chip inset against
/// the bubble uses the sunken fill to stay a box.
fn on_bubble(mut span: Span<'static>, theme: &Theme) -> Span<'static> {
    if span.style.bg == Some(theme.surface) {
        span.style = span.style.bg(theme.sunken);
        return span;
    }
    if span.style.fg.is_none() {
        span.style = span.style.fg(theme.text);
    }
    span
}

/// One horizontal edge of the bubble: the corners and the rule between
/// them, right-aligned to `width` by the caller's left pad.
fn bubble_edge(
    left: usize,
    start: char,
    end: char,
    bubble_width: usize,
    theme: &Theme,
) -> Line<'static> {
    let mut spans = Vec::with_capacity(2);
    if left > 0 {
        spans.push(Span::raw(" ".repeat(left)));
    }
    spans.push(Span::styled(
        format!("{start}{}{end}", "─".repeat(bubble_width - 2)),
        bubble_edge_style(theme),
    ));
    Line::from(spans)
}

pub(crate) fn render_line(
    line: &transcript::Line,
    theme: &Theme,
    icons: &'static crate::icons::Icons,
) -> Line<'static> {
    match line {
        transcript::Line::User {
            text,
            images,
            pastes,
        } => {
            // This arm is the fallback off the transcript's bubble path;
            // pastes collapse to their chips here too.
            let mut spans = Vec::new();
            for (index, row) in user_body(text, images, pastes, theme)
                .into_iter()
                .enumerate()
            {
                if index > 0 {
                    spans.push(Span::raw(" "));
                }
                spans.extend(row);
            }
            Line::from(spans)
        }
        // Off the card path, selection copy reads the same rows,
        // a notification is its plain text.
        transcript::Line::Notification(text) => Line::from(Span::raw(text.clone())),
        transcript::Line::Assistant(text) => Line::from(Span::raw(text.clone())),
        transcript::Line::ToolCall {
            name,
            args,
            ok,
            code,
            job_id,
            ..
        } => {
            // A shell call reads as the effects it names when the
            // filter recognizes the whole command, and as a command
            // row otherwise; a nonzero exit code trails in brackets in
            // the error color, and success leaves no mark.
            if name == "bash" {
                return inline_tool_row(args, *ok, *code, theme, icons);
            }
            // Native tools share the work-log vocabulary: their icon,
            // action, and muted detail in one row.
            if let Some(summary) =
                super::tool_summary::native_summary(name, args, job_id.as_deref(), icons)
            {
                return inline_native_tool_row(summary, *ok, *code, theme);
            }
            generic_tool_line(name, args, *ok, theme)
        }
        transcript::Line::Notice(text) => {
            Line::from(Span::raw(text.clone()).fg(theme.info).italic())
        }
        // Markdown blocks never reach here: they expand in the
        // transcript loop.
        transcript::Line::Markdown(_) => Line::from(""),
    }
}

/// One tool call's rows, built at the terminal's width. Shell calls get
/// the filter's action summaries, native tools their own icon and
/// action row, and unrecognized tools the generic fallback.
#[allow(clippy::too_many_arguments)]
pub(crate) fn tool_call_rows(
    name: &str,
    args: &str,
    ok: Option<bool>,
    code: Option<i32>,
    job_id: Option<&str>,
    width: usize,
    theme: &Theme,
    icons: &'static crate::icons::Icons,
) -> Vec<Line<'static>> {
    if name == "bash" {
        return tool_rows(args, ok, code, width, theme, icons);
    }
    if let Some(summary) = super::tool_summary::native_summary(name, args, job_id, icons) {
        let suffix = tool_suffix(ok, code, theme);
        let detail = summary
            .detail
            .as_ref()
            .map(|detail| (detail.separator(), detail.text.as_str()));
        let icon_color = if summary.elevated {
            theme.warn
        } else {
            theme.text3
        };
        return vec![layout_tool_row(
            summary.icon,
            icon_color,
            &summary.label,
            detail,
            summary.elevated,
            suffix,
            width,
            theme,
        )];
    }
    // A tool with no dedicated renderer: the work-log row shape, with
    // a clear message when the call failed (an unknown tool name, most
    // often) instead of the bare name beside a cryptic mark.
    let suffix = tool_suffix(ok, code, theme);
    let failed = ok == Some(false);
    let label = if failed {
        format!("Tried unknown tool '{name}'")
    } else {
        transcript::describe(name, args)
    };
    let icon_color = if failed { theme.error } else { theme.text3 };
    vec![layout_tool_row(
        "⌁", icon_color, &label, None, false, suffix, width, theme,
    )]
}

/// One bash tool call's rows, built at the terminal's width: one row
/// per effect kind when the filter recognizes the whole command, else
/// one `❯ Ran command` row. A nonzero exit code rides the last row,
/// flush right; success, a call still running, and a rejection before a
/// shell has nothing to show there.
pub(crate) fn tool_rows(
    args: &str,
    ok: Option<bool>,
    code: Option<i32>,
    width: usize,
    theme: &Theme,
    icons: &'static crate::icons::Icons,
) -> Vec<Line<'static>> {
    let raw = transcript::bash_command(args);
    let suffix = tool_suffix(ok, code, theme);
    if let Some(summaries) = raw
        .as_deref()
        .and_then(|command| super::tool_summary::summarize(command, icons))
    {
        let last = summaries.len().saturating_sub(1);
        return summaries
            .into_iter()
            .enumerate()
            .map(|(index, summary)| {
                let suffix = if index == last { suffix.clone() } else { None };
                let detail = summary
                    .detail
                    .as_ref()
                    .map(|detail| (detail.separator(), detail.text.as_str()));
                let icon_color = if summary.elevated {
                    theme.warn
                } else {
                    theme.text3
                };
                layout_tool_row(
                    summary.icon,
                    icon_color,
                    &summary.label,
                    detail,
                    summary.elevated,
                    suffix,
                    width,
                    theme,
                )
            })
            .collect();
    }
    let command = transcript::describe("bash", args);
    vec![layout_tool_row(
        icons.run,
        theme.text3,
        "Ran",
        Some((" ", &command)),
        false,
        suffix,
        width,
        theme,
    )]
}

/// The same bash row without a width budget, for previews and notices
/// that render a line outside the transcript pane.
fn inline_tool_row(
    args: &str,
    ok: Option<bool>,
    code: Option<i32>,
    theme: &Theme,
    icons: &'static crate::icons::Icons,
) -> Line<'static> {
    let raw = transcript::bash_command(args);
    let suffix = tool_suffix(ok, code, theme);
    let mut spans = Vec::new();
    if let Some(summaries) = raw
        .as_deref()
        .and_then(|command| super::tool_summary::summarize(command, icons))
    {
        for (index, summary) in summaries.into_iter().enumerate() {
            if index > 0 {
                spans.push(Span::raw("  ").fg(theme.text3));
            }
            let icon_color = if summary.elevated {
                theme.warn
            } else {
                theme.text3
            };
            spans.push(Span::raw(format!("{} ", summary.icon)).fg(icon_color));
            let mut label = Span::raw(summary.label).fg(theme.text2);
            if summary.elevated {
                label = label.add_modifier(ratatui::style::Modifier::BOLD);
            }
            spans.push(label);
            if let Some(detail) = summary.detail {
                spans.push(Span::raw(detail.separator()).fg(theme.text3));
                spans.push(Span::raw(detail.text).fg(theme.text3));
            }
            if summary.elevated {
                spans.push(Span::raw(" · elevated").fg(theme.text3));
            }
        }
    } else {
        let command = transcript::describe("bash", args);
        spans.push(Span::raw(format!("{} ", icons.run)).fg(theme.text3));
        spans.push(Span::raw("Ran ").fg(theme.text2));
        spans.push(Span::raw(command).fg(theme.text3));
    }
    if let Some((text, color)) = suffix {
        spans.push(Span::raw(" ").fg(theme.text3));
        spans.push(Span::styled(text, Style::default().fg(color)));
    }
    Line::from(spans)
}

/// A native tool's work-log row without a width budget, for previews
/// and notices rendered outside the transcript pane.
fn inline_native_tool_row(
    summary: super::tool_summary::Summary,
    ok: Option<bool>,
    code: Option<i32>,
    theme: &Theme,
) -> Line<'static> {
    let icon_color = if summary.elevated {
        theme.warn
    } else {
        theme.text3
    };
    let mut spans = vec![Span::raw(format!("{} ", summary.icon)).fg(icon_color)];
    let mut label = Span::raw(summary.label).fg(theme.text2);
    if summary.elevated {
        label = label.add_modifier(ratatui::style::Modifier::BOLD);
    }
    spans.push(label);
    if let Some(detail) = summary.detail {
        spans.push(Span::raw(detail.separator()).fg(theme.text3));
        spans.push(Span::raw(detail.text).fg(theme.text3));
    }
    if summary.elevated {
        spans.push(Span::raw(" · elevated").fg(theme.text3));
    }
    if let Some((text, color)) = tool_suffix(ok, code, theme) {
        spans.push(Span::raw(" ").fg(theme.text3));
        spans.push(Span::styled(text, Style::default().fg(color)));
    }
    Line::from(spans)
}

/// A tool with no dedicated renderer, for previews and selection copy
/// outside the transcript pane: its glyph, success or failure mark, and
/// the generic argument description. A failed call names the tool it
/// tried instead of showing the bare name beside a cryptic mark.
fn generic_tool_line(name: &str, args: &str, ok: Option<bool>, theme: &Theme) -> Line<'static> {
    let mut spans = vec![Span::raw("⌁ ").fg(theme.text3)];
    match ok {
        Some(true) => {
            spans.push(Span::raw("✓ ").fg(theme.text3));
            spans.push(Span::raw(transcript::describe(name, args)).fg(theme.text3));
        }
        Some(false) => {
            spans.push(Span::raw("✗ ").fg(theme.error));
            spans.push(Span::raw(format!("Tried unknown tool '{name}'")).fg(theme.error));
        }
        // Still running: keep the mark column aligned.
        None => {
            spans.push(Span::raw("  "));
            spans.push(Span::raw(transcript::describe(name, args)).fg(theme.text3));
        }
    }
    Line::from(spans)
}

/// The trailing failure mark: a nonzero exit code in the error color,
/// and `✗` for a rejection that never reached a shell. Success is the
/// unmarked state.
fn tool_suffix(
    ok: Option<bool>,
    code: Option<i32>,
    theme: &Theme,
) -> Option<(String, ratatui::style::Color)> {
    match code {
        Some(0) => None,
        Some(n) => Some((format!("[{n}]"), theme.error)),
        None if ok == Some(false) => Some(("✗".to_owned(), theme.error)),
        None => None,
    }
}

/// One tab stop of air on each side of a work-log row. The row
/// ellipsizes to the inset column, so a long command does not run edge
/// to edge, and the exit mark lands on the column's right edge.
const TOOL_TAB: usize = 8;

/// Draws one work-log row: one tab of left inset, the icon in a fixed
/// gutter, the label in the secondary ink, an optional detail in the
/// hint ink after its separator, and the exit mark flush right inside a
/// matching tab of right inset, with a gap of at least one cell.
#[allow(clippy::too_many_arguments)]
fn layout_tool_row(
    icon: &str,
    icon_color: ratatui::style::Color,
    label: &str,
    detail: Option<(&'static str, &str)>,
    elevated: bool,
    suffix: Option<(String, ratatui::style::Color)>,
    width: usize,
    theme: &Theme,
) -> Line<'static> {
    let inset = TOOL_TAB.min(width.saturating_sub(4) / 2);
    let usable = width.saturating_sub(inset * 2);
    let prefix = format!("{}{icon} ", " ".repeat(inset));
    let icon_prefix_width = format!("{icon} ").width();
    let suffix_width = suffix.as_ref().map_or(0, |(text, _)| text.width());
    // An elevated command carries a muted word after its detail; it is
    // budgeted like any other tail so the exit mark keeps its edge.
    let elevated_width = usize::from(elevated) * " · elevated".width();
    // Leave one cell between the content and a trailing exit mark.
    let gap = usize::from(suffix.is_some());
    // Cells, not chars: the row is drawn by terminal cells, so a wide
    // glyph in the path or the code shifts the alignment otherwise.
    let budget = usable.saturating_sub(icon_prefix_width + suffix_width + elevated_width + gap);
    let label = transcript::truncate_width(label, budget);
    let label_width = label.width();
    let mut detail_text = None;
    if let Some((separator, detail)) = detail
        && label_width < budget
    {
        let separator_width = separator.width();
        let room = budget.saturating_sub(label_width + separator_width);
        if room >= 4 {
            detail_text = Some((separator, transcript::truncate_width(detail, room)));
        }
    }
    let mut content_width = label_width;
    if let Some((separator, detail)) = &detail_text {
        content_width += separator.width() + detail.width();
    }
    let mut spans = vec![Span::raw(prefix).fg(icon_color)];
    let mut styled_label = Span::raw(label).fg(theme.text2);
    if elevated {
        styled_label = styled_label.add_modifier(ratatui::style::Modifier::BOLD);
    }
    spans.push(styled_label);
    if let Some((separator, detail)) = detail_text {
        spans.push(Span::raw(separator).fg(theme.text3));
        spans.push(Span::raw(detail).fg(theme.text3));
    }
    if elevated {
        spans.push(Span::raw(" · elevated").fg(theme.text3));
    }
    if let Some((tail, color)) = suffix {
        // The elevated word sits inside the row too: subtracting it
        // here keeps the exit mark on the same right edge as every
        // other row, and the row within its wrap width.
        let gap = usable
            .saturating_sub(
                icon_prefix_width + content_width + elevated_width + suffix_width,
            )
            .max(1);
        spans.push(Span::raw(" ".repeat(gap)));
        spans.push(Span::styled(tail, Style::default().fg(color)));
    }
    Line::from(spans)
}

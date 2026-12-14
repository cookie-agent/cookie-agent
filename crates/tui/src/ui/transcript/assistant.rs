//! Assistant turn layout: headers, attribution, body, and thinking blocks.

use cookie_agent_client_state::transcript_mode::{self, ChildFold, ItemFold, WorkKey};

use super::*;

pub(super) fn assistant_item_layout(
    state: &SessionState,
    item_id: u64,
    attribution: &crate::state::FrozenAssistantAttribution,
    children: &[AssistantChild],
    context: &mut TranscriptRenderContext<'_>,
) -> ChunkedItem {
    let mut layout = ChunkedItem::default();
    let header = |context: &TranscriptRenderContext<'_>| {
        assistant_header(
            attribution.header(context.model_names).as_str(),
            context.width,
            context.theme,
        )
    };
    let mut previous_is_prose = None;
    // The reduced mode folds a run's work, across the blocks background rows
    // split it into, into one row where it starts; a long text breaks it, and
    // the reply shows. A call waiting on the user stays out of the fold. A
    // folded run reads as one block: its first block's header, its last
    // block's footer.
    let Some(ItemFold::Block(fold)) = context.folds.get(item_id) else {
        layout.lines.push_lines(header(context));
        for child in children {
            push_assistant_child(
                state,
                item_id,
                child,
                &mut layout,
                &mut previous_is_prose,
                context,
            );
        }
        return finish_assistant_layout(state, item_id, layout, context);
    };
    let fold = fold.clone();
    if fold.first {
        layout.lines.push_lines(header(context));
    }
    // The lines each open fold shows in this block, for its pinned row.
    let mut bands: Vec<(WorkKey, usize, usize)> = Vec::new();
    let mut band = |key: WorkKey, start: usize, end: usize| match bands.last_mut() {
        Some((last, _, band_end)) if *last == key => *band_end = end,
        _ => bands.push((key, start, end)),
    };
    for (index, child) in children.iter().enumerate() {
        let place = fold
            .children
            .get(index)
            .copied()
            .unwrap_or(ChildFold::Shown);
        let ChildFold::Work { key, starts } = place else {
            push_assistant_child(
                state,
                item_id,
                child,
                &mut layout,
                &mut previous_is_prose,
                context,
            );
            continue;
        };
        let open = context
            .expanded
            .is_some_and(|blocks| blocks.contains(&BlockId::work(key)));
        if starts && let Some((row, fresh)) = context.work_rows.get(&key) {
            if previous_is_prose.is_some() {
                layout.lines.push_lines(assistant_body_line(
                    Line::default(),
                    context.width,
                    context.theme,
                ));
            }
            let start = layout.lines.len();
            layout.push_layout(work_row_layout(
                key,
                row,
                fresh,
                open,
                context.width,
                context.theme,
                context.machines,
                (context.now, context.clock_bucket),
            ));
            // The media the work saw, on one line under the row while it is
            // folded; open, each call shows its own.
            if !open && !row.summary.seen.is_empty() {
                layout.push_layout(seen_line_layout(
                    key,
                    row,
                    fresh.seen,
                    context.figure_links.linkable(),
                    context.width,
                    context.theme,
                ));
            }
            if open {
                band(key, start, layout.lines.len());
            }
            previous_is_prose = Some(false);
        }
        let shown = open
            || matches!(child, AssistantChild::Tool { call_id } if transcript_mode::needs_user(state, call_id));
        if shown {
            let start = layout.lines.len();
            push_assistant_child(
                state,
                item_id,
                child,
                &mut layout,
                &mut previous_is_prose,
                context,
            );
            if open {
                band(key, start, layout.lines.len());
            }
        } else {
            // Rows spliced in before a folded child land below the row.
            context.assistant_child_lines.push(layout.lines.len());
        }
    }
    layout
        .regions
        .extend(bands.into_iter().map(|(key, start, end)| BlockRegion {
            id: BlockId::work_span(key),
            start_line: start,
            end_line: end,
            header_lines: Some(0),
            header_gutter: None,
        }));
    if fold.last {
        return finish_assistant_layout(state, item_id, layout, context);
    }
    layout
}

/// The attachments of the text child `child_id`
/// (`docs/site/specs/message-attachments.md` section 6), under its text: a
/// line each, what it is, why it waits, or why it failed; an attached one's
/// link into the web page, or *Allow* and *Deny* for one that waits for the
/// user.
fn attachment_layout(
    state: &SessionState,
    child_id: u64,
    markdown: &crate::markdown::MarkdownDocument,
    context: &TranscriptRenderContext<'_>,
) -> Option<ItemLayout> {
    use cookie_agent_protocol::{AttachmentOutcome, PersistedFileSource};
    let tags = cookie_agent_protocol::attach_tags(markdown.as_str());
    if tags.is_empty() {
        return None;
    }
    let (width, theme) = (context.width, context.theme);
    let attachments = state.attachments_of(child_id);
    let place = state.text_part(child_id);
    let mut lines = Vec::new();
    let mut regions = Vec::new();
    let mut target = |lines: &mut Vec<Line<'static>>, line: Line<'static>, id: Option<BlockId>| {
        let start = lines.len();
        lines.extend(assistant_body_line(line, width, theme));
        if let Some(id) = id {
            regions.push(BlockRegion {
                id,
                start_line: start,
                end_line: lines.len(),
                header_lines: None,
                header_gutter: Some(2),
            });
        }
    };
    for (index, tag) in tags.iter().enumerate() {
        let ordinal = u32::try_from(index).unwrap_or(u32::MAX);
        let key = place.map(|(model_turn_seq, content_index)| AttachmentKey {
            model_turn_seq,
            content_index,
            ordinal,
        });
        let label = flatten_header_argument(&tag.label());
        match attachments
            .and_then(|attachments| attachments.get(&ordinal))
            .map(|attachment| &attachment.outcome)
        {
            None => target(
                &mut lines,
                Line::styled(format!(" 📎 {label} — attaching…"), theme.muted()),
                None,
            ),
            Some(AttachmentOutcome::PendingApproval) => {
                target(
                    &mut lines,
                    Line::from(vec![
                        Span::raw(format!(" 📎 {label}")),
                        Span::styled(" — the agent wants to attach this file", theme.muted()),
                    ]),
                    None,
                );
                target(
                    &mut lines,
                    Line::styled("   ✓ Allow", theme.link()),
                    key.map(BlockId::AttachmentAllow),
                );
                target(
                    &mut lines,
                    Line::styled("   ✗ Deny", theme.link()),
                    key.map(BlockId::AttachmentDeny),
                );
            }
            Some(AttachmentOutcome::Failed { reason }) => target(
                &mut lines,
                Line::from(vec![
                    Span::raw(format!(" 📎 {label}")),
                    Span::styled(
                        format!(" — not attached: {}", flatten_header_argument(reason)),
                        theme.warning(),
                    ),
                ]),
                None,
            ),
            Some(AttachmentOutcome::Attached { file }) => {
                let (bytes, sha256) = match &file.source {
                    PersistedFileSource::Artifact {
                        byte_length,
                        sha256,
                        ..
                    } => (Some(*byte_length), Some(sha256.as_str())),
                    _ => (None, None),
                };
                let link = sha256.is_some() && context.figure_links.linkable();
                // A tag without a title names an asset by its handle: the
                // attached file's own name says more.
                let label = file
                    .filename
                    .as_deref()
                    .filter(|name| tag.title.is_none() && !name.trim().is_empty())
                    .map_or(label, flatten_header_argument);
                let label = FileLabel {
                    name: &label,
                    media_type: file.media_type.as_str(),
                    byte_length: bytes,
                    name_only: false,
                    alt: None,
                    link,
                };
                let id = key.filter(|_| link).map(BlockId::AttachmentOpen);
                target(&mut lines, file_line(" ", &label, theme), id);
            }
            Some(AttachmentOutcome::Unknown) => target(
                &mut lines,
                Line::styled(
                    format!(" 📎 {label} — this version cannot show it"),
                    theme.muted(),
                ),
                None,
            ),
            Some(AttachmentOutcome::Forwarded { forward, .. }) => {
                let link = context.figure_links.linkable();
                let name = forward
                    .title
                    .clone()
                    .unwrap_or_else(|| forward.route.clone());
                let line = Line::from(vec![
                    Span::raw(format!(" 🌐 {name}")),
                    Span::styled(format!(" · {}", forward.handle), theme.muted()),
                ]);
                let id = key.filter(|_| link).map(BlockId::AttachmentOpen);
                target(&mut lines, line, id);
            }
            Some(AttachmentOutcome::Shown { asset }) => {
                let link = context.figure_links.linkable();
                let label = FileLabel {
                    name: &asset.title,
                    media_type: &asset.media_type,
                    byte_length: Some(asset.byte_length),
                    name_only: false,
                    alt: None,
                    link,
                };
                let id = key.filter(|_| link).map(BlockId::AttachmentOpen);
                target(&mut lines, file_line(" ", &label, theme), id);
            }
        }
    }
    Some(ItemLayout {
        regions,
        lines,
        user_seq: None,
    })
}

/// Closes an assistant block's layout with its footer.
fn finish_assistant_layout(
    state: &SessionState,
    item_id: u64,
    mut layout: ChunkedItem,
    context: &mut TranscriptRenderContext<'_>,
) -> ChunkedItem {
    // The block footer closes the run: one muted, gutter-aligned row with
    // generation speed and context use, from committed-turn usage and
    // durable event timestamps, absent when the data is missing. The last
    // block of a finished run always has one, ending in `⋯`: a click opens
    // the reply's revert/fork menu.
    let menu = state.reply_cut(item_id).is_some();
    if let Some(footer) = assistant_footer_line(state, item_id, menu, context.width, context.theme)
    {
        let lines = footer.len();
        let gutter = if context.width >= 4 { 3 } else { 0 };
        layout.push_layout(ItemLayout {
            regions: menu
                .then_some(BlockRegion {
                    id: BlockId::ReplyEnd(item_id),
                    start_line: 0,
                    end_line: lines,
                    header_lines: Some(lines),
                    header_gutter: Some(gutter),
                })
                .into_iter()
                .collect(),
            lines: footer,
            user_seq: None,
        });
    }
    layout
}

/// Appends one child of an assistant block, with the blank row that
/// separates prose from the compact tool and thinking rows.
fn push_assistant_child(
    state: &SessionState,
    item_id: u64,
    child: &AssistantChild,
    layout: &mut ChunkedItem,
    previous_is_prose: &mut Option<bool>,
    context: &mut TranscriptRenderContext<'_>,
) {
    context.assistant_child_lines.push(layout.lines.len());
    // Prose and the compact tool/thinking rows are separated by one blank
    // gutter row whenever the reply switches between them; runs of rows
    // stay tight. Separators sit between parts, never inside a part's
    // rows, so each part stays one shared chunk.
    // A silent reply is a compact row, as a thinking row is.
    let is_prose = matches!(child, AssistantChild::Text { id, markdown, .. }
        if transcript_mode::no_reply_note(state, item_id, *id, markdown.as_str()).is_none());
    if previous_is_prose.is_some_and(|previous| previous != is_prose) {
        layout.lines.push_lines(assistant_body_line(
            Line::default(),
            context.width,
            context.theme,
        ));
    }
    *previous_is_prose = Some(is_prose);
    match child {
        AssistantChild::Text { .. } | AssistantChild::Thinking { .. } => {
            let key = assistant_part_layout_key(state, item_id, child, context);
            // A part with code left plain renders again once the code
            // is asked for, or wherever highlighting is not deferred.
            let defer = context.defer_highlights;
            let cached = context
                .assistant_part_cache
                .get(&child.id())
                .filter(|cached| {
                    cached.key == key
                        && cached
                            .deferred
                            .iter()
                            .all(|(_, deferred)| defer && !deferred.is_requested())
                });
            let start = layout.lines.len();
            if let Some(cached) = cached {
                layout.push_chunks(&cached.lines, &cached.regions);
                context
                    .deferred_highlights
                    .extend(shifted_deferred(&cached.deferred, start));
            } else {
                let previous = context.assistant_part_cache.remove(&child.id());
                let cached = match child {
                    AssistantChild::Text { id, markdown, .. } => {
                        if let Some(note) =
                            transcript_mode::no_reply_note(state, item_id, *id, markdown.as_str())
                        {
                            let part_layout = no_reply_layout(
                                *id,
                                note,
                                key.expanded,
                                context.width,
                                context.theme,
                            );
                            let mut lines = LineChunks::default();
                            lines.push_lines(part_layout.lines);
                            CachedAssistantPartLayout {
                                key,
                                lines,
                                regions: part_layout.regions,
                                blocks: Vec::new(),
                                thinking_rows: ThinkingRows::default(),
                                deferred: Vec::new(),
                            }
                        } else {
                            let (lines, blocks, deferred) = text_part_lines(
                                markdown,
                                previous.as_ref().map_or(&[], |previous| &previous.blocks),
                                context.width,
                                context.theme,
                                context.highlighter,
                                defer,
                            );
                            CachedAssistantPartLayout {
                                key,
                                lines,
                                regions: Vec::new(),
                                blocks,
                                thinking_rows: ThinkingRows::default(),
                                deferred,
                            }
                        }
                    }
                    _ => {
                        let mut thinking_rows = previous
                            .map(|previous| previous.thinking_rows)
                            .unwrap_or_default();
                        let part_layout = assistant_child_layout(
                            child,
                            key,
                            context.width,
                            context.theme,
                            context.highlighter,
                            &mut thinking_rows,
                        );
                        let mut lines = LineChunks::default();
                        lines.push_lines(part_layout.lines);
                        CachedAssistantPartLayout {
                            key,
                            lines,
                            regions: part_layout.regions,
                            blocks: Vec::new(),
                            thinking_rows,
                            deferred: Vec::new(),
                        }
                    }
                };
                layout.push_chunks(&cached.lines, &cached.regions);
                context
                    .deferred_highlights
                    .extend(shifted_deferred(&cached.deferred, start));
                context.assistant_part_cache.insert(child.id(), cached);
                *context.assistant_part_layout_passes =
                    context.assistant_part_layout_passes.wrapping_add(1);
            }
            // A text's attachments, under it.
            if let AssistantChild::Text { id, markdown, .. } = child
                && let Some(attachments) = attachment_layout(state, *id, markdown, context)
            {
                layout.push_layout(attachments);
            }
        }
        AssistantChild::Tool { call_id } => {
            // A message the agent sent is a block of its own.
            if let Some(tool) = state.tools.get(call_id)
                && let Some(block) = cookie_agent_client_state::rows::sent_message(tool)
            {
                let status = match tool.status {
                    ToolStatus::Completed => None,
                    ToolStatus::Running => Some("sending"),
                    ToolStatus::Failed | ToolStatus::Cancelled | ToolStatus::Interrupted => {
                        Some("not sent")
                    }
                };
                let message = super::events::message_block_layout(
                    BlockId::Tool(*call_id),
                    &block,
                    status,
                    context,
                );
                layout.push_layout(message);
            } else {
                let row = cached_tool_row(state, Some(*call_id), *call_id, None, context);
                layout.push(&row.lines, &row.regions);
            }
        }
        AssistantChild::Attribution { resolved_model } => {
            layout.lines.push_lines(attribution_line(
                resolved_model,
                context.model_names,
                context.width,
                context.theme,
            ));
        }
        AssistantChild::Notice { text } => {
            layout.lines.push_lines(assistant_body_line(
                Line::from(Span::styled(text.clone(), context.theme.muted())),
                context.width,
                context.theme,
            ));
        }
        AssistantChild::CommittedTool {
            turn_seq,
            content_index,
            name,
        } => {
            let row = cached_tool_row(
                state,
                None,
                BlockKey::CommittedTool {
                    turn_seq: *turn_seq,
                    content_index: *content_index,
                },
                Some(name.as_str()),
                context,
            );
            layout.push(&row.lines, &row.regions);
        }
        AssistantChild::MediaFile {
            turn_seq,
            content_index,
            file,
        } => {
            layout.push_layout(media_file_layout(*turn_seq, *content_index, file, context));
        }
    }
}

/// The reduced mode's row for an assistant block's work: `▸ Worked for
/// 1m 23s · 7 tool calls`, with a failed count in the warning colour, and
/// while the block is live the line saying what it does now. The whole row
/// opens and folds the work.
/// The runtime of the call `text` names on `row`'s call line.
fn shown_runtime<'a>(
    row: &'a transcript_mode::WorkRow,
    text: &str,
) -> Option<&'a cookie_agent_protocol::RuntimeId> {
    let lines = row.lines.as_ref()?;
    (lines.tool.as_deref() == Some(text))
        .then_some(lines.tool_runtime.as_ref())
        .flatten()
}

// Each argument is an independent input of the row.
#[allow(clippy::too_many_arguments)]
fn work_row_layout(
    key: WorkKey,
    row: &transcript_mode::WorkRow,
    fresh: WorkLinesFresh,
    open: bool,
    width: u16,
    theme: &Theme,
    machines: &cookie_agent_client_state::call_machines::MachineLabels,
    (now, clock_bucket): (jiff::Timestamp, u8),
) -> ItemLayout {
    use cookie_agent_client_state::transcript_mode::ToolWait;
    use tool_rows::{MACHINE_SHORT_BELOW, machine_spans};
    let short = width < MACHINE_SHORT_BELOW;
    let summary = &row.summary;
    let chevron = if open { "▾" } else { "▸" };
    let mut spans = vec![Span::styled(
        format!("{chevron} {}", summary.label()),
        theme.muted_text(),
    )];
    // A live row counts its calls on its call line, so its label stays the
    // time alone.
    if let Some(failed) = summary.failed_label().filter(|_| !summary.live) {
        spans.push(Span::styled(format!(" {failed}"), theme.warning()));
    }
    // The media its calls returned, after the calls (and a live row's time).
    if let Some(seen) = summary.seen_label() {
        spans.push(Span::styled(format!(" {seen}"), theme.muted_text()));
    }
    // A finished row names the machines its work touched.
    if !summary.live {
        let (shown, more) = machines.work_row(&summary.runtimes);
        for (index, machine) in shown.iter().enumerate() {
            let separator = if index == 0 { " · " } else { "  " };
            spans.push(Span::styled(separator, theme.muted_text()));
            spans.extend(machine_spans(machine, short, theme));
        }
        if more > 0 {
            spans.push(Span::styled(format!("  +{more}"), theme.muted_text()));
        }
    }
    let label = Line::from(spans);
    let (mut lines, header_gutter) = if panel_margin(width) {
        let (rows, gutter) = margin_rows(label, width, theme, None);
        (rows, (gutter > 0).then_some(2))
    } else {
        (assistant_body_line(label, width, theme), None)
    };
    // Under the label's text, one line each, cut to fit: what the work
    // last said, then the call running now, or while none runs the calls so
    // far and the failed ones. A line that just changed draws dim for one
    // animation step, so it settles in rather than snapping.
    let room = work_line_room(width);
    let calls = row.lines.as_ref().map(|_| summary.calls_label());
    let shown = row.lines.iter().flat_map(|shown| {
        [
            shown
                .text
                .as_deref()
                .map(|text| ("  ", text, theme.muted_text(), fresh.text, None, None)),
            match shown.tool.as_deref() {
                Some(tool) => Some(("  ⎿ ", tool, theme.muted(), fresh.tool, None, shown.wait)),
                None => calls.as_deref().map(|calls| {
                    (
                        "  ⎿ ",
                        calls,
                        theme.muted(),
                        fresh.tool,
                        summary.failed_label(),
                        None,
                    )
                }),
            },
        ]
    });
    for (prefix, text, style, fresh, failed, wait) in shown.flatten() {
        let room = room.saturating_sub(UnicodeWidthStr::width(prefix) - 2);
        let text = text.to_owned();
        let dim = |style: Style| {
            if fresh {
                style.add_modifier(ratatui::style::Modifier::DIM)
            } else {
                style
            }
        };
        // The running call's line leads with its machine.
        let machine = shown_runtime(row, &text).and_then(|runtime| machines.runtime(runtime));
        let mut spans = vec![Span::styled(prefix.to_owned(), dim(style))];
        let mut room_left = room;
        if let Some(machine) = machine {
            let labelled = machine_spans(machine, short, theme);
            room_left =
                room_left.saturating_sub(labelled.iter().map(Span::width).sum::<usize>() + 3);
            spans.extend(labelled);
            spans.push(Span::styled(" · ", dim(style)));
        }
        // A call that waits says on whom: the user's wait leads the line in
        // the warning colour, the reviewer's follows the call.
        let after = match wait {
            Some(ToolWait::User) => {
                let label = format!("{}: ", tool_rows::wait_label(ToolWait::User, now, 0));
                room_left = room_left.saturating_sub(UnicodeWidthStr::width(label.as_str()));
                spans.push(Span::styled(
                    label,
                    theme.warning().add_modifier(ratatui::style::Modifier::BOLD),
                ));
                None
            }
            Some(wait) => Some(format!(
                "  {}",
                tool_rows::wait_label(wait, now, clock_bucket)
            )),
            None => None,
        };
        let after_width = after.as_deref().map_or(0, UnicodeWidthStr::width);
        let text = crate::ui::app::truncate_with_ellipsis(
            &text,
            room_left.saturating_sub(after_width).max(room_left.min(12)),
        );
        let text_width = UnicodeWidthStr::width(text.as_str());
        spans.push(Span::styled(text, dim(style)));
        if let Some(after) = after.filter(|_| text_width + after_width <= room_left) {
            spans.push(Span::styled(after, theme.muted()));
        }
        if let Some(failed) = failed {
            spans.push(Span::styled(format!(" {failed}"), dim(theme.warning())));
        }
        let line = Line::from(spans);
        let rows = if panel_margin(width) {
            margin_rows(line, width, theme, None).0
        } else {
            assistant_body_line(line, width, theme)
        };
        lines.extend(rows);
    }
    ItemLayout {
        regions: vec![BlockRegion {
            id: BlockId::work(key),
            start_line: 0,
            end_line: lines.len(),
            header_lines: Some(lines.len()),
            header_gutter,
        }],
        lines,
        user_seq: None,
    }
}

/// The columns a work row's line has at `width`, after the gutter and the
/// two columns it hangs under the label's text; a streaming line shows
/// once it is this long, where the row cuts it anyway.
pub(super) fn work_line_room(width: u16) -> usize {
    let gutter = if panel_margin(width) {
        3
    } else {
        usize::from(width >= 3) * 2
    };
    usize::from(width).saturating_sub(gutter + 3)
}

/// What leads a folded work row's line of the media its calls returned.
pub(super) const SEEN_LEAD: &str = "🖼 ";
/// The most columns a name on that line takes.
const SEEN_NAME_COLUMNS: usize = 24;

/// A folded work row's line of the pictures, videos, and PDFs its calls
/// returned to the agent (`docs/site/specs/folded-media.md` section 5):
/// `🖼 a.png · b.png · rollout.mp4  ↗ open`, each name cut at 24 columns,
/// `°` after one the model never saw. What does not fit is counted, `+N`:
/// at the end once the work ended, before the newest while it goes on, so
/// the newest stays shown; `fresh`, the newest draws dim for one animation
/// step. Each name opens its file, as `↗ open` (with a page to open it in)
/// does the first.
fn seen_line_layout(
    key: WorkKey,
    row: &transcript_mode::WorkRow,
    fresh: bool,
    link: bool,
    width: u16,
    theme: &Theme,
) -> ItemLayout {
    use cookie_agent_client_state::transcript_mode::SeenKind;
    const SEPARATOR: &str = " · ";
    let summary = &row.summary;
    let seen = &summary.seen;
    let mut ordinals = [0usize; 3];
    let names = seen
        .iter()
        .map(|file| {
            let slot = match file.kind() {
                SeenKind::Image => 0,
                SeenKind::Video => 1,
                SeenKind::Pdf => 2,
            };
            ordinals[slot] += 1;
            let name = flatten_header_argument(&file.label(ordinals[slot]));
            crate::ui::app::truncate_with_ellipsis(&name, SEEN_NAME_COLUMNS)
        })
        .collect::<Vec<_>>();
    let marked = |index: usize| {
        UnicodeWidthStr::width(names[index].as_str()) + usize::from(!seen[index].model_saw())
    };
    // The columns after the lead, less the link's.
    let tail = if link {
        2 + UnicodeWidthStr::width(files::OPEN_LINK)
    } else {
        0
    };
    let room = work_line_room(width)
        .saturating_sub(UnicodeWidthStr::width(SEEN_LEAD) + 2)
        .saturating_sub(tail);
    // How many fit, from the first or from the newest, with room for the
    // count of the rest while there is a rest.
    let order: Vec<usize> = if summary.live {
        (0..seen.len()).rev().collect()
    } else {
        (0..seen.len()).collect()
    };
    let mut shown = Vec::new();
    let mut used = 0usize;
    for (taken, &index) in order.iter().enumerate() {
        let rest = seen.len() - taken - 1;
        let count = if rest > 0 {
            2 + format!("+{rest}").len()
        } else {
            0
        };
        let next = used + usize::from(!shown.is_empty()) * SEPARATOR.len() + marked(index);
        if next + count > room && !shown.is_empty() {
            break;
        }
        used = next;
        shown.push(index);
    }
    shown.sort_unstable();
    let hidden = seen.len() - shown.len();
    let mut spans = vec![Span::styled(format!("  {SEEN_LEAD}"), theme.muted_text())];
    let mut regions = Vec::new();
    // Where each target starts, after the lead.
    let mut column = 0usize;
    fn push(spans: &mut Vec<Span<'static>>, column: &mut usize, text: String, style: Style) {
        *column += UnicodeWidthStr::width(text.as_str());
        spans.push(Span::styled(text, style));
    }
    let target = |index: usize, from: usize, columns: usize| BlockRegion {
        id: BlockId::SeenMedia {
            item: key.item,
            child: key.child,
            index: u32::try_from(index).unwrap_or(u32::MAX),
            from: u16::try_from(from).unwrap_or(u16::MAX),
            columns: u16::try_from(columns).unwrap_or(u16::MAX),
        },
        start_line: 0,
        end_line: 1,
        header_lines: None,
        header_gutter: None,
    };
    let count = format!("+{hidden}");
    if hidden > 0 && summary.live {
        push(&mut spans, &mut column, count.clone(), theme.muted_text());
        push(
            &mut spans,
            &mut column,
            SEPARATOR.to_owned(),
            theme.muted_text(),
        );
    }
    let newest = seen.len() - 1;
    for (place, &index) in shown.iter().enumerate() {
        if place > 0 {
            push(
                &mut spans,
                &mut column,
                SEPARATOR.to_owned(),
                theme.muted_text(),
            );
        }
        let style = if fresh && summary.live && index == newest {
            theme.link().add_modifier(ratatui::style::Modifier::DIM)
        } else {
            theme.link()
        };
        let from = column;
        push(&mut spans, &mut column, names[index].clone(), style);
        regions.push(target(index, from, column - from));
        if !seen[index].model_saw() {
            push(&mut spans, &mut column, "°".to_owned(), theme.muted_text());
        }
    }
    if hidden > 0 && !summary.live {
        push(
            &mut spans,
            &mut column,
            format!("  {count}"),
            theme.muted_text(),
        );
    }
    if link {
        push(&mut spans, &mut column, "  ".to_owned(), theme.muted_text());
        let from = column;
        push(
            &mut spans,
            &mut column,
            files::OPEN_LINK.to_owned(),
            theme.link(),
        );
        regions.push(target(0, from, column - from));
    }
    let line = Line::from(spans);
    let lines = if panel_margin(width) {
        margin_rows(line, width, theme, None).0
    } else {
        assistant_body_line(line, width, theme)
    };
    let rows = lines.len();
    for region in &mut regions {
        region.end_line = rows.max(1);
    }
    ItemLayout {
        regions,
        lines,
        user_seq: None,
    }
}

/// Which of a work row's lines just changed.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub(super) struct WorkLinesFresh {
    pub(super) text: bool,
    pub(super) tool: bool,
    /// The newest name on its media line.
    pub(super) seen: bool,
}

/// `deferred` rows moved down by `start`.
fn shifted_deferred(
    deferred: &[DeferredRows],
    start: usize,
) -> impl Iterator<Item = DeferredRows> + '_ {
    deferred
        .iter()
        .map(move |(rows, highlight)| (rows.start + start..rows.end + start, highlight.clone()))
}

/// One tool row, from the tool-row cache unless the call, its expansion, or
/// (while it runs) the animation clock changed since it was rendered.
fn cached_tool_row(
    state: &SessionState,
    call_id: Option<cookie_agent_protocol::ToolCallId>,
    block_key: impl Into<BlockKey>,
    pending_name: Option<&str>,
    context: &mut TranscriptRenderContext<'_>,
) -> CachedToolLayout {
    let block_key = block_key.into();
    let block_id = match block_key {
        BlockKey::Call(call) => BlockId::Tool(call),
        BlockKey::CommittedTool {
            turn_seq,
            content_index,
        } => BlockId::CommittedTool {
            turn_seq,
            content_index,
        },
    };
    let tool = call_id.and_then(|call_id| state.tools.get(&call_id));
    let is_expanded = |id: BlockId| context.expanded.is_some_and(|blocks| blocks.contains(&id));
    let output_expanded = |section| {
        call_id.is_some_and(|call_id| is_expanded(BlockId::ToolOutput { call_id, section }))
    };
    let key = ToolLayoutKey {
        revision: tool.map(|tool| tool.revision),
        expanded: [
            is_expanded(block_id),
            output_expanded(ToolOutputSection::Detail),
            output_expanded(ToolOutputSection::Stdout),
            output_expanded(ToolOutputSection::Stderr),
        ],
        long_lines: long_lines(context, call_id),
        clock: if tool.is_some_and(|tool| tool.status == ToolStatus::Running) {
            context.clock_bucket
        } else {
            0
        },
        machines: context.machines.key(),
    };
    if let Some(cached) = context
        .tool_cache
        .get(&block_id)
        .filter(|cached| cached.key == key)
    {
        return cached.clone();
    }
    let layout = tool_child_layout(state, call_id, block_key, pending_name, context);
    let cached = CachedToolLayout {
        key,
        lines: layout.lines.into(),
        regions: layout.regions,
    };
    context.tool_cache.insert(block_id, cached.clone());
    cached
}

pub(super) fn assistant_part_layout_key(
    state: &SessionState,
    item_id: u64,
    child: &AssistantChild,
    context: &TranscriptRenderContext<'_>,
) -> AssistantPartLayoutKey {
    let silent = match child {
        AssistantChild::Text { id, markdown, .. } => {
            transcript_mode::no_reply_note(state, item_id, *id, markdown.as_str()).is_some()
        }
        _ => false,
    };
    let block_id = match child {
        AssistantChild::Thinking { id, .. } => Some(BlockId::Thinking(*id)),
        AssistantChild::Text { id, .. } if silent => Some(BlockId::NoReply(*id)),
        AssistantChild::Text { .. }
        | AssistantChild::Tool { .. }
        | AssistantChild::Attribution { .. }
        | AssistantChild::CommittedTool { .. }
        | AssistantChild::MediaFile { .. }
        | AssistantChild::Notice { .. } => None,
    };
    // A silent reply's row lays out again as its text ends, when its note
    // can be read.
    let streaming = matches!(child, AssistantChild::Thinking { id, .. } if state.is_open_thinking(item_id, *id))
        || matches!(child, AssistantChild::Text { id, .. } if silent && state.is_open_text(item_id, *id));
    let dots_streaming = matches!(child, AssistantChild::Thinking { .. }) && streaming;
    let duration = match child {
        AssistantChild::Thinking { id, .. } if !streaming => state
            .thinking_duration(item_id, *id)
            .filter(|duration| duration.as_secs() >= 1),
        _ => None,
    };
    AssistantPartLayoutKey {
        version: child.version(),
        expanded: block_id
            .is_some_and(|id| context.expanded.is_some_and(|blocks| blocks.contains(&id))),
        streaming,
        dots: if dots_streaming {
            context.clock_bucket
        } else {
            0
        },
        duration,
    }
}

/// A silent reply's row: `🤫 ▸ No reply · <the note's first line>`, and
/// once opened its note, muted, as a thinking row shows its text.
fn no_reply_layout(
    id: u64,
    note: Option<String>,
    expanded: bool,
    width: u16,
    theme: &Theme,
) -> ItemLayout {
    let chevron = if expanded { "▾" } else { "▸" };
    let head = format!("🤫 {chevron} No reply");
    let first = note
        .as_deref()
        .and_then(|note| note.lines().map(str::trim).find(|line| !line.is_empty()))
        .filter(|_| !expanded);
    let mut spans = vec![Span::styled(head.clone(), theme.muted_text())];
    if let Some(first) = first {
        // The row stays one line: the note's first line cut to the room
        // left beside the label and the margins.
        let room = usize::from(width)
            .saturating_sub(unicode_width::UnicodeWidthStr::width(head.as_str()) + 8);
        let first = crate::ui::app::truncate_with_ellipsis(first, room);
        if !first.is_empty() {
            spans.push(Span::styled(format!(" · {first}"), theme.muted()));
        }
    }
    let label = Line::from(spans);
    let (mut lines, header_gutter) = if panel_margin(width) {
        let (rows, gutter) = margin_rows(label, width, theme, None);
        (rows, (gutter > 0).then_some(2))
    } else {
        (assistant_body_line(label, width, theme), None)
    };
    let header_lines = lines.len();
    if expanded {
        let note = note.unwrap_or_else(|| "(no note)".to_owned());
        lines.extend(thinking_body_lines(&note, width, theme).0);
    }
    ItemLayout {
        regions: vec![BlockRegion {
            id: BlockId::NoReply(id),
            start_line: 0,
            end_line: lines.len(),
            header_lines: Some(header_lines),
            header_gutter,
        }],
        lines,
        user_seq: None,
    }
}

/// A reply's rows, one chunk per markdown block. A block rendered from the
/// same settled allocation as last time (`previous`, by position) keeps its
/// wrapped rows, so a streaming reply re-wraps only its open tail. With
/// `defer`, code not highlighted yet renders plain, and the rows of each such
/// block come back with its handle.
pub(super) fn text_part_lines(
    markdown: &crate::markdown::MarkdownDocument,
    previous: &[WrappedBlock],
    width: u16,
    theme: &Theme,
    highlighter: &dyn Highlighter,
    defer: bool,
) -> (LineChunks, Vec<WrappedBlock>, Vec<DeferredRows>) {
    let blocks = crate::markdown::render_markdown_blocks_width(
        markdown,
        theme,
        highlighter,
        markdown_body_width(width),
        defer,
    );
    let body_line = |line: MarkdownLine| markdown_body_line(line, width, theme.gutter());
    let mut lines = LineChunks::default();
    let mut wrapped_blocks = Vec::with_capacity(blocks.len());
    let mut separator: Option<Chunk> = None;
    let mut deferred_rows = Vec::new();
    for (index, (block, deferred)) in blocks.into_iter().enumerate() {
        if !lines.is_empty() {
            let separator =
                separator.get_or_insert_with(|| body_line(MarkdownLine::default()).into());
            lines.push_chunk(Chunk::clone(separator));
        }
        let wrapped = previous
            .get(index)
            .filter(|(source, _)| std::sync::Arc::ptr_eq(source, &block))
            .map(|(_, wrapped)| Chunk::clone(wrapped))
            .unwrap_or_else(|| {
                block
                    .iter()
                    .cloned()
                    .flat_map(body_line)
                    .collect::<Vec<_>>()
                    .into()
            });
        if let Some(deferred) = deferred {
            deferred_rows.push((lines.len()..lines.len() + wrapped.len(), deferred));
        }
        lines.push_chunk(Chunk::clone(&wrapped));
        wrapped_blocks.push((block, wrapped));
    }
    if lines.is_empty() {
        lines.push_lines(body_line(MarkdownLine::default()));
    }
    (lines, wrapped_blocks, deferred_rows)
}

pub(super) fn assistant_child_layout(
    child: &AssistantChild,
    key: AssistantPartLayoutKey,
    width: u16,
    theme: &Theme,
    highlighter: &dyn Highlighter,
    thinking_rows: &mut ThinkingRows,
) -> ItemLayout {
    match child {
        AssistantChild::Text { markdown, .. } => ItemLayout {
            lines: text_part_lines(markdown, &[], width, theme, highlighter, false)
                .0
                .to_vec(),
            regions: Vec::new(),
            user_seq: None,
        },
        AssistantChild::Thinking { id, text, .. } => {
            let block_id = BlockId::Thinking(*id);
            // Collapsed, only the row count shows: count incrementally
            // instead of wrapping the whole trace on every streamed delta.
            let body = key
                .expanded
                .then(|| thinking_body_lines(text, width, theme).0);
            let hidden_lines = thinking_rows.count(text, width, theme).max(1);
            // While thinking streams the header animates an ellipsis; once
            // sealed it reads "thought", with the durable elapsed time when
            // the projection recorded one. Exactly one chevron per thinking
            // row: `▸` collapsed, `▾` expanded, after the thinking emoji.
            let status = if key.streaming {
                format!("thinking{}", ".".repeat(usize::from(key.dots)))
            } else {
                cookie_agent_client_state::reply::thought_label(key.duration)
            };
            let label = if key.expanded {
                format!("💭 ▾ {status}")
            } else {
                let noun = if hidden_lines == 1 { "line" } else { "lines" };
                format!("💭 ▸ {status} ({hidden_lines} {noun} hidden)")
            };
            // Thinking is secondary to the reply: its row reads as muted body
            // text whether collapsed or expanded. Expanded, it heads a panel
            // like an expanded tool's, on the title band.
            // Collapsed, the title keeps the same margin, so it does not
            // shift a column when it expands.
            let label = Line::from(Span::styled(label, theme.muted_text()));
            let (mut lines, header_gutter) = if panel_margin(width) {
                let title_band = theme.tool_title_background().filter(|_| key.expanded);
                let (mut rows, gutter) = margin_rows(label, width, theme, title_band);
                if key.expanded {
                    for row in &mut rows {
                        paint_band(row, gutter.min(1), width, title_band, None, true);
                    }
                }
                // Hover starts on the margin, as on a tool title, so the
                // highlight covers the padding too.
                (rows, (gutter > 0).then_some(2))
            } else {
                (assistant_body_line(label, width, theme), None)
            };
            let header_lines = lines.len();
            if let Some(body) = body {
                lines.extend(body);
            }
            ItemLayout {
                regions: vec![BlockRegion {
                    id: block_id,
                    start_line: 0,
                    end_line: lines.len(),
                    header_lines: Some(header_lines),
                    header_gutter,
                }],
                lines,
                user_seq: None,
            }
        }
        AssistantChild::Tool { .. }
        | AssistantChild::Attribution { .. }
        | AssistantChild::CommittedTool { .. }
        | AssistantChild::MediaFile { .. }
        | AssistantChild::Notice { .. } => {
            unreachable!("tool children use tool_child_layout")
        }
    }
}

pub(super) fn assistant_header(attribution: &str, width: u16, theme: &Theme) -> Vec<Line<'static>> {
    // The frozen `Agent • Model` attribution wraps at tiny widths and is
    // never reduced to a tag: it is the sole producer identity. The agent
    // leads in the bold role style; the model trails muted so the header
    // reads as one name, not two competing labels.
    let (agent, model) = attribution
        .split_once(" • ")
        .map_or((attribution, None), |(agent, model)| (agent, Some(model)));
    let text = if width >= 8 {
        format!("╭─ {agent}")
    } else {
        agent.to_owned()
    };
    let gutter = (width >= 4).then_some("│ ");
    let gutter_width = gutter.map_or(0, unicode_width::UnicodeWidthStr::width);
    // The continuation gutter's width is reserved before wrapping, so every
    // rendered row including its prefix fits the panel width.
    let wrap_width = u16::try_from(
        usize::from(width.max(1))
            .saturating_sub(gutter_width)
            .max(1),
    )
    .unwrap_or(u16::MAX);
    let mut spans = vec![Span::styled(text, theme.assistant())];
    if let Some(model) = model {
        spans.push(Span::styled(format!(" • {model}"), theme.muted()));
    }
    spans.push(Span::raw(" "));
    wrapped_line(Line::from(spans), wrap_width)
        .into_iter()
        .enumerate()
        .map(|(index, mut line)| {
            if index > 0
                && let Some(gutter) = gutter
            {
                line.spans
                    .insert(0, Span::styled(gutter, theme.assistant()));
            }
            line
        })
        .collect()
}

/// The mid-block `├─ now using <Model Name> • <variant>` row, labelled
/// exactly like the assistant header's model part.
pub(super) fn attribution_line(
    resolved_model: &cookie_agent_protocol::ResolvedModelRef,
    model_names: &ModelDisplayNames,
    width: u16,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let prefix = (width >= 4).then(|| vec![Span::styled("├─ ", theme.muted())]);
    repeated_prefixed_wrapped_line(
        prefix.unwrap_or_default(),
        Line::from(Span::styled(
            format!(
                "now using {}",
                model_names.selection_label(&resolved_model.selection)
            ),
            theme.muted(),
        )),
        width,
    )
}

/// The assistant block's closing footer:
/// `╰─ ⚡ 42.1 tps · 12.5K ctx · $0.0040` in
/// muted styling — visually subordinate to the body, closing the block's
/// gutter tree. Its text is the shared
/// [`cookie_agent_client_state::reply::assistant_footer`]; with `menu` it
/// ends in the `⋯` of the reply's menu, and shows even without that text.
pub(super) fn assistant_footer_line(
    state: &SessionState,
    item_id: u64,
    menu: bool,
    width: u16,
    theme: &Theme,
) -> Option<Vec<Line<'static>>> {
    // The speed shows on hover only ([`reply_footer_with_speed`]).
    let footer = cookie_agent_client_state::reply::assistant_quiet_footer(state, item_id);
    let footer = match (footer, menu) {
        (Some(footer), true) => format!("{footer} · {REPLY_MENU_MARKER}"),
        (Some(footer), false) => footer,
        (None, true) => REPLY_MENU_MARKER.to_owned(),
        (None, false) => return None,
    };
    let prefix = (width >= 4).then(|| vec![Span::styled("╰─ ", theme.muted())]);
    Some(repeated_prefixed_wrapped_line(
        prefix.unwrap_or_default(),
        Line::from(Span::styled(footer, theme.muted())),
        width,
    ))
}

/// The text of the footer of the menu-ending reply `item_id` while it is
/// hovered: its speed leads, `⚡ 42.1 tps · 12.5K ctx · ⋯`. `None` without a
/// speed.
pub(in crate::ui) fn reply_footer_with_speed(state: &SessionState, item_id: u64) -> Option<String> {
    let speed = cookie_agent_client_state::reply::assistant_speed(state, item_id)?;
    Some(
        match cookie_agent_client_state::reply::assistant_quiet_footer(state, item_id) {
            Some(rest) => format!("{speed} · {rest} · {REPLY_MENU_MARKER}"),
            None => format!("{speed} · {REPLY_MENU_MARKER}"),
        },
    )
}

/// What ends the footer of a reply that has a revert/fork menu.
pub(super) const REPLY_MENU_MARKER: &str = "⋯";

pub(super) fn assistant_body_line(
    line: Line<'static>,
    width: u16,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let prefix = (width >= 3).then(|| vec![Span::styled("│ ", theme.gutter())]);
    repeated_prefixed_wrapped_line(prefix.unwrap_or_default(), line, width)
}

/// The text width a markdown body gets once [`markdown_body_line`] spends two
/// columns on its gutter.
pub(super) fn markdown_body_width(width: u16) -> u16 {
    width.saturating_sub(u16::from(width >= 3) * 2)
}

/// One rendered markdown line behind a `│ ` gutter in `gutter_style`,
/// wrapped by its kind: prose wraps, list items hang, code and tables clip.
pub(super) fn markdown_body_line(
    line: MarkdownLine,
    width: u16,
    gutter_style: Style,
) -> Vec<Line<'static>> {
    let prefix = (width >= 3).then(|| vec![Span::styled("│ ", gutter_style)]);
    let prefix = prefix.unwrap_or_default();
    match line.kind {
        MarkdownLineKind::Prose => repeated_prefixed_wrapped_line(prefix, line.line, width),
        MarkdownLineKind::Hanging {
            continuation_indent,
            quote_columns,
        } => repeated_prefixed_quoted_hanging_line(
            prefix,
            line.line,
            width,
            continuation_indent,
            quote_columns,
        ),
        MarkdownLineKind::Code => vec![prefixed_unwrapped_line(prefix, line.line, width)],
        MarkdownLineKind::Table => vec![prefixed_unwrapped_line(prefix, line.line, width)],
    }
}

/// Expanded thinking, with the number of rows its text wraps to: muted
/// italic text on the output band, padded like a tool panel's and followed
/// by a clear row. Blocks too narrow to pad mark each row with a muted `│`
/// instead; a dashed `┆` renders as slanted strokes in some fonts (macOS
/// Terminal).
pub(super) fn thinking_body_lines(
    text: &str,
    width: u16,
    theme: &Theme,
) -> (Vec<Line<'static>>, usize) {
    let mut text_rows = text
        .split('\n')
        .flat_map(|text| thinking_text_rows(text, width, theme))
        .collect::<Vec<_>>();
    let rows = text_rows.len();
    // Blank rows a trace starts or ends with would only pad the panel.
    let blank = |line: &Line<'_>| {
        line.spans.iter().all(|span| {
            span.content
                .chars()
                .all(|character| character == ' ' || character == '│')
        })
    };
    while text_rows.last().is_some_and(blank) {
        text_rows.pop();
    }
    let leading = text_rows.iter().take_while(|line| blank(line)).count();
    text_rows.drain(..leading);
    if panel_margin(width) {
        let background = theme.terminal_background();
        let blank = || padded_band_rows(Line::default(), width, theme, background);
        let mut lines = blank();
        lines.extend(text_rows);
        lines.extend(blank());
        lines.extend(assistant_body_line(Line::default(), width, theme));
        return (lines, rows);
    }
    (text_rows, rows)
}

/// The rows one source line of thinking wraps to.
fn thinking_text_rows(text: &str, width: u16, theme: &Theme) -> Vec<Line<'static>> {
    let style = theme
        .muted_text()
        .add_modifier(ratatui::style::Modifier::ITALIC);
    let line = Line::styled(text.to_owned(), style);
    if panel_margin(width) {
        return padded_band_rows(line, width, theme, theme.terminal_background());
    }
    let prefix = if width >= 5 {
        vec![
            Span::styled("│ ", theme.gutter()),
            Span::styled("│ ", style),
        ]
    } else if width >= 3 {
        vec![Span::styled("│ ", style)]
    } else {
        Vec::new()
    };
    repeated_prefixed_wrapped_line(prefix, line, width)
}

/// The wrapped row count of a thinking trace's complete lines, carried
/// between renders of one part: thinking only grows, so a re-render counts
/// just the lines that arrived since.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ThinkingRows {
    /// Bytes of the trace through its last counted newline.
    counted: usize,
    /// The counted bytes' tail, to tell the same trace from another.
    tail: [u8; 16],
    rows: usize,
}

impl ThinkingRows {
    /// The rows all of `text` wraps to, remembering its complete lines.
    fn count(&mut self, text: &str, width: u16, theme: &Theme) -> usize {
        let extends = text.len() >= self.counted && Self::tail(text, self.counted) == self.tail;
        if !extends {
            *self = Self::default();
        }
        let rest = &text[self.counted..];
        let (complete, open) = match rest.rfind('\n') {
            Some(newline) => (&rest[..=newline], &rest[newline + 1..]),
            None => ("", rest),
        };
        for line in complete.split_terminator('\n') {
            self.rows += thinking_text_rows(line, width, theme).len();
        }
        self.counted += complete.len();
        self.tail = Self::tail(text, self.counted);
        self.rows + thinking_text_rows(open, width, theme).len()
    }

    fn tail(text: &str, end: usize) -> [u8; 16] {
        let bytes = &text.as_bytes()[end.saturating_sub(16)..end];
        let mut tail = [0; 16];
        tail[16 - bytes.len()..].copy_from_slice(bytes);
        tail
    }
}

/// One line behind the assistant `│ ` gutter on a padded band: a band column
/// on each side of the text, which wraps between them.
fn padded_band_rows(
    line: Line<'static>,
    width: u16,
    theme: &Theme,
    background: Option<ratatui::style::Color>,
) -> Vec<Line<'static>> {
    let (mut rows, gutter) = margin_rows(line, width, theme, background);
    for row in &mut rows {
        paint_band(row, gutter.min(1), width, background, None, true);
    }
    rows
}

/// One line behind the assistant `│ ` gutter and its one-column margin
/// (on `background` when the row sits on a band), wrapped one column short
/// of `width` so the right side keeps its margin too, with the number of
/// chrome spans each row starts with (none when the gutter did not fit).
fn margin_rows(
    line: Line<'static>,
    width: u16,
    theme: &Theme,
    background: Option<ratatui::style::Color>,
) -> (Vec<Line<'static>>, usize) {
    let prefix = vec![
        Span::styled("│ ", theme.gutter()),
        margin_span(theme, background),
    ];
    let wrap_width = width - 1;
    let gutter = if gutter_fits(&prefix, &line, wrap_width) {
        prefix.len()
    } else {
        0
    };
    (
        repeated_prefixed_wrapped_line(prefix, line, wrap_width),
        gutter,
    )
}

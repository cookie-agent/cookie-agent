//! Per-transcript-item layout, block identity, and interaction probes.

use cookie_agent_client_state::transcript_mode::{ChildFold, ItemFold};

use super::*;

pub(super) fn item_layout_key(
    state: &SessionState,
    item: &TranscriptItem,
    expanded: Option<&HashSet<BlockId>>,
    clock_bucket: u8,
    model_names: &ModelDisplayNames,
    transcript: TranscriptMode,
    fold: u64,
) -> ItemLayoutKey {
    ItemLayoutKey {
        id: item.id(),
        version: item.version(),
        fold,
        interaction: item_interaction(item, expanded),
        clock: if item_is_live(state, item, transcript) {
            clock_bucket
        } else {
            0
        },
        model_names: item_model_names_revision(state, item, model_names),
    }
}

// Each argument is an independent input of the cached layout, as for
// `ensure_cached_transcript_layout_in`.
#[allow(clippy::too_many_arguments)]
pub(super) fn item_layout_key_matches(
    key: &ItemLayoutKey,
    state: &SessionState,
    item: &TranscriptItem,
    expanded: Option<&HashSet<BlockId>>,
    clock_bucket: u8,
    model_names: &ModelDisplayNames,
    transcript: TranscriptMode,
    fold: u64,
) -> bool {
    key.id == item.id()
        && key.version == item.version()
        && key.fold == fold
        && key.model_names == item_model_names_revision(state, item, model_names)
        && key.clock
            == if item_is_live(state, item, transcript) {
                clock_bucket
            } else {
                0
            }
        && item_interaction_matches(&key.interaction, item, expanded)
}

/// What an item's layout reads of the reduced mode's folds: where it stands
/// in one, whether the fold is open, and on a fold's first block what its
/// work row says. Zero outside the folds.
pub(super) fn item_fold_key(
    folds: &FoldPlan,
    work_rows: &WorkRows,
    item: &TranscriptItem,
    expanded: Option<&HashSet<BlockId>>,
) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let Some((fold, placed)) = folds.placed(item.id()) else {
        return 0;
    };
    // The plan hashed the place and its settled rows; what is left is
    // which folds are open and the rows still working, mixed in only where
    // there are any, so the key stands while there are none.
    let expanded = expanded.filter(|blocks| !blocks.is_empty());
    if expanded.is_none() && !work_rows.any_live() {
        return placed;
    }
    let mut hasher = std::hash::DefaultHasher::new();
    let mut mixed = false;
    let mut hash_key = |key: WorkKey, starts: bool| {
        let open = expanded.is_some_and(|blocks| blocks.contains(&BlockId::work(key)));
        let live = starts.then(|| work_rows.live(&key)).flatten();
        if !open && live.is_none() {
            return;
        }
        mixed = true;
        (key, open).hash(&mut hasher);
        if let Some((row, fresh)) = live {
            row.hash_shown(&mut hasher);
            fresh.hash(&mut hasher);
        }
    };
    match fold {
        ItemFold::Row { key } => hash_key(*key, false),
        ItemFold::Block(block) => {
            // A fold's children follow one another: each fold once.
            let mut last = None;
            for child in &block.children {
                if let ChildFold::Work { key, starts } = child
                    && (*starts || last != Some(*key))
                {
                    last = Some(*key);
                    hash_key(*key, *starts);
                }
            }
        }
    }
    if mixed {
        placed.hash(&mut hasher);
        hasher.finish()
    } else {
        placed
    }
}

/// What of the names and the session an item's layout reads beyond the
/// item: assistant items render model labels (their headers and "now
/// using" rows), so they relayout when display names change, their cached
/// prose and thinking parts reused; a compaction's divider names models
/// and providers, and says what the session's current model continues
/// from; a failed one offers to compact again while that is offered.
fn item_model_names_revision(
    state: &SessionState,
    item: &TranscriptItem,
    model_names: &ModelDisplayNames,
) -> u64 {
    use std::hash::{Hash, Hasher};
    match item {
        TranscriptItem::Assistant { .. } | TranscriptItem::Compacting { .. } => {
            model_names.revision()
        }
        TranscriptItem::Compaction { .. } => {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            model_names.revision().hash(&mut hasher);
            state.current_model().hash(&mut hasher);
            hasher.finish()
        }
        TranscriptItem::CompactionFailed { id, .. } => {
            u64::from(state.compaction_retry_offered(*id))
        }
        _ => 0,
    }
}

#[derive(Clone, Copy)]
pub(super) enum Role {
    User,
    Action,
    Goal,
    /// An ACP agent's plan.
    Plan,
    /// An ACP agent's notice.
    Notice,
    ToolRunning,
    ToolSuccess,
    ToolFailure,
    Debug,
    Warning,
    Error,
    Internal,
}

pub(super) fn for_each_item_block_id(
    item: &TranscriptItem,
    mut visit: impl FnMut(BlockId) -> bool,
) -> bool {
    match item {
        TranscriptItem::Assistant { children, .. } => {
            for child in children {
                let id = match child {
                    AssistantChild::Thinking { id, .. } => Some(BlockId::Thinking(*id)),
                    AssistantChild::Tool { call_id } => Some(BlockId::Tool(*call_id)),
                    AssistantChild::MediaFile {
                        turn_seq,
                        content_index,
                        ..
                    } => Some(BlockId::MediaFile {
                        turn_seq: *turn_seq,
                        content_index: *content_index,
                    }),
                    AssistantChild::Text { id, markdown, .. }
                        if cookie_agent_protocol::no_reply::parse(markdown.as_str()).is_some() =>
                    {
                        Some(BlockId::NoReply(*id))
                    }
                    AssistantChild::Text { .. }
                    | AssistantChild::Attribution { .. }
                    | AssistantChild::CommittedTool { .. }
                    | AssistantChild::Notice { .. } => None,
                };
                let Some(id) = id else {
                    continue;
                };
                if !visit(id) {
                    return false;
                }
                if let BlockId::Tool(call_id) = id {
                    for section in [
                        ToolOutputSection::Detail,
                        ToolOutputSection::Stdout,
                        ToolOutputSection::Stderr,
                    ] {
                        if !visit(BlockId::ToolOutput { call_id, section }) {
                            return false;
                        }
                    }
                    if !visit(BlockId::ToolWrap(call_id)) {
                        return false;
                    }
                }
            }
            true
        }
        TranscriptItem::Compacting { seq, .. } => visit(BlockId::Compacting(*seq)),
        TranscriptItem::Compaction { seq, .. } | TranscriptItem::AgentCompaction { seq, .. } => {
            visit(BlockId::Compaction(*seq))
        }
        TranscriptItem::CompactionFailed { seq, .. } => visit(BlockId::CompactionFailed(*seq)),
        TranscriptItem::AgentSessionMessage { seq, .. } => {
            visit(BlockId::AgentSessionMessage(*seq))
        }
        TranscriptItem::AgentBackgroundEnded { seq, .. } => {
            visit(BlockId::AgentBackgroundEnded(*seq))
        }
        TranscriptItem::PluginMessage { seq, .. } => visit(BlockId::PluginMessage(*seq)),
        TranscriptItem::AgentMd { seq, .. } => visit(BlockId::AgentMd(*seq)),
        TranscriptItem::SkillLoaded { seq, .. } => visit(BlockId::SkillLoaded(*seq)),
        TranscriptItem::ModelInput { seq, .. } => visit(BlockId::ModelInput(*seq)),
        TranscriptItem::MemoryChange { seq, .. } => visit(BlockId::MemoryChange(*seq)),
        TranscriptItem::ProducerMessage { message_id, .. } => {
            visit(BlockId::ProducerMessage(*message_id))
        }
        TranscriptItem::Event { id, .. } => visit(BlockId::Event(*id)),
        TranscriptItem::History { before, .. } => visit(BlockId::History(*before)),
        TranscriptItem::User { seq, .. } => {
            visit(BlockId::UserMore(*seq)) && visit(BlockId::DelegatedTask(*seq))
        }
        TranscriptItem::Goal { .. }
        | TranscriptItem::Plan { .. }
        | TranscriptItem::AcpNotice { .. } => true,
    }
}

/// Rows a user message shows before it folds the rest away, behind a row
/// that shows it.
const USER_MESSAGE_ROWS: usize = 12;

/// Rows a fold hides at least: a message only a little longer than
/// [`USER_MESSAGE_ROWS`] shows whole.
const USER_MESSAGE_MIN_FOLDED: usize = 4;

pub(super) fn item_interaction_matches(
    expected: &[(BlockId, bool)],
    item: &TranscriptItem,
    expanded: Option<&HashSet<BlockId>>,
) -> bool {
    let mut index = 0;
    let complete = for_each_item_block_id(item, |id| {
        let matches = expected.get(index).is_some_and(|entry| {
            *entry == (id, expanded.is_some_and(|blocks| blocks.contains(&id)))
        });
        index += 1;
        matches
    });
    complete && index == expected.len()
}

#[cfg(test)]
pub(super) fn item_block_ids(item: &TranscriptItem) -> Vec<BlockId> {
    let mut ids = Vec::new();
    for_each_item_block_id(item, |id| {
        ids.push(id);
        true
    });
    ids
}

pub(super) fn item_interaction(
    item: &TranscriptItem,
    expanded: Option<&HashSet<BlockId>>,
) -> Vec<(BlockId, bool)> {
    let mut interaction = Vec::new();
    for_each_item_block_id(item, |id| {
        interaction.push((id, expanded.is_some_and(|blocks| blocks.contains(&id))));
        true
    });
    interaction
}

/// Whether one transcript item owns live content — a still-streaming
/// thinking part, a running tool row, or in the reduced mode a work row
/// whose time ticks — and so re-renders on each animation clock bucket.
pub(super) fn item_is_live(
    state: &SessionState,
    item: &TranscriptItem,
    transcript: TranscriptMode,
) -> bool {
    match item {
        TranscriptItem::Assistant { id, .. }
            if transcript == TranscriptMode::Reduced && state.assistant_live(*id) =>
        {
            true
        }
        TranscriptItem::Assistant { id, children, .. } => {
            children.iter().any(|child| match child {
                AssistantChild::Thinking { id: part_id, .. } => {
                    state.is_open_thinking(*id, *part_id)
                }
                AssistantChild::Tool { call_id } => state
                    .tools
                    .get(call_id)
                    .is_some_and(|tool| tool.status == ToolStatus::Running),
                AssistantChild::Text { .. }
                | AssistantChild::Attribution { .. }
                | AssistantChild::CommittedTool { .. }
                | AssistantChild::MediaFile { .. }
                | AssistantChild::Notice { .. } => false,
            })
        }
        TranscriptItem::Compacting { .. } => true,
        TranscriptItem::User { .. }
        | TranscriptItem::Event { .. }
        | TranscriptItem::Compaction { .. }
        | TranscriptItem::CompactionFailed { .. }
        | TranscriptItem::PluginMessage { .. }
        | TranscriptItem::AgentMd { .. }
        | TranscriptItem::SkillLoaded { .. }
        | TranscriptItem::ModelInput { .. }
        | TranscriptItem::MemoryChange { .. }
        | TranscriptItem::Goal { .. }
        | TranscriptItem::Plan { .. }
        | TranscriptItem::AcpNotice { .. }
        | TranscriptItem::AgentCompaction { .. }
        | TranscriptItem::AgentSessionMessage { .. }
        | TranscriptItem::AgentBackgroundEnded { .. }
        | TranscriptItem::ProducerMessage { .. }
        | TranscriptItem::History { .. } => false,
    }
}

/// One item's layout over shared chunks, for the layout cache: an assistant
/// item reuses its unchanged parts and tool rows by reference.
pub(super) fn chunked_item_layout(
    state: &SessionState,
    item: &TranscriptItem,
    context: &mut TranscriptRenderContext<'_>,
) -> ChunkedItem {
    match item {
        TranscriptItem::Assistant {
            id,
            attribution,
            children,
            ..
        } => assistant_item_layout(state, *id, attribution, children, context),
        _ => {
            let mut layout = transcript_item_layout(state, item, context);
            // A background row an open fold shows is part of its work.
            if let Some(ItemFold::Row { key }) = context.folds.get(item.id())
                && !layout.lines.is_empty()
                && context
                    .expanded
                    .is_some_and(|blocks| blocks.contains(&BlockId::work(*key)))
            {
                layout.regions.push(BlockRegion {
                    id: BlockId::work_span(*key),
                    start_line: 0,
                    end_line: layout.lines.len(),
                    header_lines: Some(0),
                    header_gutter: None,
                });
            }
            layout.into()
        }
    }
}

pub(super) fn transcript_item_layout(
    state: &SessionState,
    item: &TranscriptItem,
    context: &mut TranscriptRenderContext<'_>,
) -> ItemLayout {
    // A background row inside a folded run's work shows when it opens.
    // A gap's row that also stands for older history shows that history
    // while the fold hides the gap.
    if let Some(ItemFold::Row { key }) = context.folds.get(item.id())
        && !context
            .expanded
            .is_some_and(|blocks| blocks.contains(&BlockId::work(*key)))
    {
        return match item {
            TranscriptItem::History {
                older: Some(older),
                loading,
                failed,
                ..
            } => super::events::history_layout(*older, None, *loading, failed.as_deref(), context),
            _ => ItemLayout::default(),
        };
    }
    match item {
        TranscriptItem::History {
            before,
            skipped,
            loading,
            failed,
            ..
        } => super::events::history_layout(*before, *skipped, *loading, failed.as_deref(), context),
        TranscriptItem::User {
            id, markdown, seq, ..
        } => {
            // The task an agent delegated the session with is its parent's
            // first message, and shows as every later one does.
            if let Some((prompt, text)) = state.delegated_tasks.get(seq) {
                return agent_bubble_layout(
                    *id,
                    BlockId::DelegatedTask(*seq),
                    prompt,
                    text,
                    context,
                );
            }
            let mut regions = Vec::new();
            let lines = {
                let width = context.width;
                let theme = context.theme;
                let mut lines = role_block(Role::User, Vec::new(), width, theme);
                if let Some(label) = state.guest_labels.get(seq) {
                    lines.push(Line::from(Span::styled(
                        format!("{label} · via link"),
                        theme.muted(),
                    )));
                }
                // A thread prompt is its cron job's or webhook's, not yours.
                if let Some(label) = state.thread_prompt_origins.get(seq).and_then(|origin| {
                    cookie_agent_client_state::webhook::thread_prompt_label(origin, |_| None)
                }) {
                    lines.push(Line::from(Span::styled(label, theme.muted())));
                }
                let mut body = crate::markdown::render_markdown_lines_width(
                    markdown,
                    theme,
                    context.highlighter,
                    markdown_body_width(width),
                )
                .into_iter()
                .flat_map(|line| markdown_body_line(line, width, theme.user()))
                .collect::<Vec<_>>();
                // A long message, a pasted log or file, folds after its
                // first rows, as a call's long output does.
                let hidden = body.len().saturating_sub(USER_MESSAGE_ROWS);
                if hidden >= USER_MESSAGE_MIN_FOLDED {
                    let id = BlockId::UserMore(*seq);
                    let expanded = context.expanded.is_some_and(|blocks| blocks.contains(&id));
                    if !expanded {
                        body.truncate(USER_MESSAGE_ROWS);
                    }
                    lines.extend(body);
                    let notice = if expanded {
                        "▴ click to collapse".to_owned()
                    } else {
                        format!("… {hidden} more lines (click to expand)")
                    };
                    let start_line = lines.len();
                    let gutter = if width >= 3 {
                        vec![Span::styled("│ ", theme.user())]
                    } else {
                        Vec::new()
                    };
                    lines.extend(repeated_prefixed_wrapped_line(
                        gutter,
                        Line::from(Span::styled(notice, theme.muted())),
                        width,
                    ));
                    regions.push(BlockRegion {
                        id,
                        start_line,
                        end_line: lines.len(),
                        header_lines: None,
                        header_gutter: Some(u16::from(width >= 3) * 2),
                    });
                } else {
                    lines.extend(body);
                }
                // Its files, a line each (the markdown leaves them out).
                let link = context.figure_links.linkable();
                for (index, file) in state.user_files.get(seq).into_iter().flatten().enumerate() {
                    let label = FileLabel {
                        name: file.display_name(),
                        media_type: &file.media_type,
                        byte_length: Some(file.byte_length),
                        name_only: cookie_agent_client_state::stored_as_file(file),
                        alt: None,
                        link,
                    };
                    let start_line = lines.len();
                    let gutter = if width >= 3 {
                        vec![Span::styled("│ ", theme.user())]
                    } else {
                        Vec::new()
                    };
                    lines.extend(repeated_prefixed_wrapped_line(
                        gutter,
                        file_line("", &label, theme),
                        width,
                    ));
                    if link {
                        regions.push(BlockRegion {
                            id: BlockId::UserFile {
                                seq: *seq,
                                index: u32::try_from(index).unwrap_or(u32::MAX),
                            },
                            start_line,
                            end_line: lines.len(),
                            header_lines: None,
                            header_gutter: Some(u16::from(width >= 3) * 2),
                        });
                    }
                }
                lines
            };
            ItemLayout {
                lines,
                regions,
                user_seq: Some(*seq),
            }
        }
        TranscriptItem::Assistant {
            id,
            attribution,
            children,
            ..
        } => assistant_item_layout(state, *id, attribution, children, context).flatten(),
        TranscriptItem::Event {
            id,
            level,
            text,
            repeat,
            ..
        } => {
            // Level filtering is a pure view concern: the row stays in the
            // session projection and reappears when the threshold is lowered.
            if *level < context.minimum_event_level {
                return ItemLayout::default();
            }
            event_row_layout(
                BlockId::Event(*id),
                *level,
                text,
                *repeat,
                context.expanded,
                context.width,
                context.theme,
            )
        }
        TranscriptItem::Compacting {
            id,
            seq,
            source,
            native,
            tokens,
            ..
        } => compacting_layout(
            *seq,
            source,
            &cookie_agent_client_state::rows::compacting_jobs(
                source,
                native.as_ref(),
                state.compaction_summary_landed(*id),
            ),
            *tokens,
            state.compacting_for(*id, context.now),
            context,
        ),
        TranscriptItem::Compaction {
            seq,
            commit,
            failed_native,
            ..
        } => compaction_layout(
            *seq,
            commit,
            failed_native.as_ref(),
            state.current_model(),
            context,
        ),
        TranscriptItem::CompactionFailed {
            id,
            seq,
            reason,
            tokens,
        } => compaction_failed_layout(
            *seq,
            reason,
            *tokens,
            state.compaction_retry_offered(*id),
            context,
        ),
        TranscriptItem::AgentCompaction { seq, summary, .. } => {
            agent_compaction_layout(*seq, summary.as_deref(), context)
        }
        TranscriptItem::AgentSessionMessage {
            id, seq, message, ..
        } => match cookie_agent_client_state::rows::session_message_bubble(
            message,
            state.parent_session,
        ) {
            Some(prompt) => agent_bubble_layout(
                *id,
                BlockId::AgentSessionMessage(*seq),
                &prompt,
                &message.text,
                context,
            ),
            None => match cookie_agent_client_state::rows::session_message_block(
                message,
                state.parent_session,
            ) {
                Some(block) => {
                    message_block_layout(BlockId::AgentSessionMessage(*seq), &block, None, context)
                }
                None => agent_session_message_layout(*seq, message, context),
            },
        },
        TranscriptItem::AgentBackgroundEnded {
            seq,
            ended_at,
            ended,
            ..
        } => agent_background_ended_layout(
            *seq,
            *ended_at,
            ended,
            state.background_settling(*seq, *ended_at, context.now),
            context,
        ),
        TranscriptItem::PluginMessage {
            seq, role, input, ..
        } => plugin_message_layout(*seq, *role, input, context),
        TranscriptItem::AgentMd {
            seq, entries, text, ..
        } => agent_md_layout(*seq, entries, text, context),
        TranscriptItem::SkillLoaded {
            seq,
            name,
            source_path,
            args,
            rendered_body,
            ..
        } => skill_loaded_layout(*seq, name, source_path, args, rendered_body, context),
        TranscriptItem::ModelInput {
            seq,
            kind,
            header,
            text,
            ..
        } => model_input_layout(*seq, *kind, header, text, context),
        TranscriptItem::MemoryChange {
            seq, change, url, ..
        } => memory_change_layout(*seq, *change, url, context),
        TranscriptItem::Plan { entries, .. } => ItemLayout {
            lines: plan_layout(entries, context.width, context.theme),
            regions: Vec::new(),
            user_seq: None,
        },
        TranscriptItem::AcpNotice { notice, .. } => ItemLayout {
            lines: acp_notice_layout(notice, context.width, context.theme),
            regions: Vec::new(),
            user_seq: None,
        },
        TranscriptItem::Goal {
            goal, activation, ..
        } => ItemLayout {
            lines: if *activation {
                goal_activation_layout(goal, context.width, context.theme)
            } else {
                goal_layout(goal, context.width, context.theme)
            },
            regions: Vec::new(),
            user_seq: None,
        },
        TranscriptItem::ProducerMessage {
            id,
            message_id,
            producer_owner,
            mode,
            body,
            summary,
            status,
            ..
        } => match status {
            // A claim means the running request already carries the message,
            // so it shows before the response streams in, not after the turn
            // commits. Claims leave the queue before the request starts, and
            // the reducer anchored the row at admission, so it lands above
            // the response and never shows twice.
            crate::state::ProducerMessageStatus::Pending
            | crate::state::ProducerMessageStatus::Admitted => ItemLayout::default(),
            crate::state::ProducerMessageStatus::Claimed
            | crate::state::ProducerMessageStatus::Consumed => {
                if let Some(prompt) = cookie_agent_client_state::rows::producer_bubble(
                    producer_owner,
                    summary.as_deref(),
                    state.parent_session,
                ) {
                    // Another agent's message shows as the user message it is
                    // to the model, sent via that agent.
                    agent_bubble_layout(
                        *id,
                        BlockId::ProducerMessage(*message_id),
                        &prompt,
                        body,
                        context,
                    )
                } else if let Some(block) = cookie_agent_client_state::rows::received_message(
                    producer_owner,
                    summary.as_deref(),
                    state.parent_session,
                    body,
                ) {
                    // Any other agent's message is a block of its own.
                    message_block_layout(
                        BlockId::ProducerMessage(*message_id),
                        &block,
                        None,
                        context,
                    )
                } else {
                    producer_message_layout(
                        *message_id,
                        producer_owner,
                        *mode,
                        body,
                        &producer_summary(producer_owner, *mode, summary.as_deref()),
                        *status,
                        context,
                    )
                }
            }
            crate::state::ProducerMessageStatus::Discarded
                if context.minimum_event_level == crate::state::EventLevel::Debug =>
            {
                discarded_producer_message_layout(
                    producer_owner,
                    *mode,
                    context.width,
                    context.theme,
                )
            }
            crate::state::ProducerMessageStatus::Discarded => ItemLayout::default(),
        },
    }
}

/// A message another agent sent the session, `text` as the model reads it,
/// tags and all: a user message under the label of the agent it came via,
/// whose `↗ open` opens that agent's session when the client knows it.
fn agent_bubble_layout(
    item: u64,
    hint_block: BlockId,
    prompt: &cookie_agent_client_state::rows::MessageBubble,
    text: &str,
    context: &mut TranscriptRenderContext<'_>,
) -> ItemLayout {
    let width = context.width;
    let theme = context.theme;
    let mut lines = role_block(Role::User, Vec::new(), width, theme);
    let mut regions = Vec::new();
    let label = Span::styled(prompt.label.clone(), theme.muted());
    match prompt.sender {
        Some(session) => {
            let start_line = lines.len();
            lines.push(Line::from(vec![
                label,
                Span::raw("  "),
                Span::styled(super::files::OPEN_LINK, theme.link()),
            ]));
            regions.push(BlockRegion {
                id: BlockId::SenderSession { item, session },
                start_line,
                end_line: lines.len(),
                header_lines: None,
                header_gutter: None,
            });
        }
        None => lines.push(Line::from(label)),
    }
    // What the message says, without its `<agent_message>` element; the
    // hint on how to reply that closes it folds under it.
    let (body, hint) = cookie_agent_client_state::rows::agent_message_parts(text);
    let markdown =
        cookie_agent_client_state::markdown::MarkdownDocument::new(body.to_owned()).finished();
    lines.extend(
        crate::markdown::render_markdown_lines_width(
            &markdown,
            theme,
            context.highlighter,
            markdown_body_width(width),
        )
        .into_iter()
        .flat_map(|line| markdown_body_line(line, width, theme.user())),
    );
    if let Some(hint) = hint {
        let open = context
            .expanded
            .is_some_and(|blocks| blocks.contains(&hint_block));
        let start_line = lines.len();
        lines.push(Line::styled(
            if open {
                "▾ how to reply"
            } else {
                "▸ how to reply"
            },
            theme.muted(),
        ));
        if open {
            let hint = cookie_agent_client_state::markdown::MarkdownDocument::new(hint.to_owned())
                .finished();
            lines.extend(
                crate::markdown::render_markdown_lines_width(
                    &hint,
                    theme,
                    context.highlighter,
                    markdown_body_width(width),
                )
                .into_iter()
                .flat_map(|line| markdown_body_line(line, width, theme.muted())),
            );
        }
        regions.push(BlockRegion {
            id: hint_block,
            start_line,
            end_line: lines.len(),
            header_lines: Some(1),
            header_gutter: None,
        });
    }
    ItemLayout {
        lines,
        regions,
        user_seq: None,
    }
}

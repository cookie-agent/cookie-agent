//! Transcript layout, collapse state, wrapping, scrolling, and hit testing.

mod approval_preview;
mod assistant;
mod blocks;
mod diff;
mod events;
mod files;
mod items;
mod outgoing;
mod output;
mod sgr;
mod tool_rows;
mod wrap;

pub(super) use approval_preview::{ApprovalPreviewRow, approval_presentation_rows};
pub(super) use assistant::reply_footer_with_speed;
use assistant::*;
use blocks::*;
use diff::*;
pub(super) use events::producer_summary;
use events::*;
pub(in crate::ui) use events::{EmptyConversation, empty_conversation_lines};
use files::*;
use items::*;
use output::*;
use tool_rows::*;
pub(super) use tool_rows::{header_argument, hint_icon, waited_for};
pub(super) use wrap::extract_selection;
pub(super) use wrap::leading_gutter_columns;
pub(super) use wrap::wrapped_line;
use wrap::*;

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    time::Duration,
};

use cookie_agent_client_state::transcript_mode::{
    FoldPlan, TranscriptMode, WorkKey, WorkLines, WorkRow,
};

/// Each fold's work row and which of its lines just changed, by its lead.
/// Each fold's work row and which of its lines just changed, by lead: the
/// plan's settled rows as they are, and the live ones worked out for the
/// frame.
struct WorkRows<'a> {
    folds: &'a FoldPlan,
    live: HashMap<WorkKey, (WorkRow, WorkLinesFresh)>,
}

impl WorkRows<'_> {
    /// Whether any fold still works.
    fn any_live(&self) -> bool {
        !self.live.is_empty()
    }

    /// The row of the fold `key` while it works.
    fn live(&self, key: &WorkKey) -> Option<(&WorkRow, WorkLinesFresh)> {
        self.live.get(key).map(|(row, fresh)| (row, *fresh))
    }

    fn get(&self, key: &WorkKey) -> Option<(&WorkRow, WorkLinesFresh)> {
        match self.live.get(key) {
            Some((row, fresh)) => Some((row, *fresh)),
            None => self
                .folds
                .settled_row(*key)
                .map(|row| (row, WorkLinesFresh::default())),
        }
    }
}
#[cfg(test)]
use cookie_agent_protocol::GoalStatus;
use cookie_agent_protocol::{
    AgentId, GoalState, ProducerDeliveryMode, ProducerMessageId, ProducerOwner, SessionId,
};
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::{
    markdown::{Highlighter, MarkdownLine, MarkdownLineKind},
    state::{
        AssistantChild, ModelDisplayNames, ProducerMessageStatus, SessionState, ToolStatus,
        TranscriptItem,
    },
    theme::{Theme, ThemeKey},
};

use super::app::{App, DescendantEvent, TextSelection, UserMessageHit};

/// Scrollbar geometry over the total rendered line height.
///
/// Thumb **height** is strictly a function of the total content height and
/// the viewport (track) height — `ceil(viewport² / content)`, clamped to
/// `[1, track]` — and never of the scroll offset, position, or follow state.
/// Thumb **top** is the only position-dependent value: offset 0 maps to the
/// first track row and the maximum valid top offset maps the thumb flush
/// against the last track row, so top/bottom are exact. One helper is shared
/// by render, hit testing, and drag math; no ratatui `ScrollbarState`
/// position/content-length folding is involved.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ScrollbarGeometry {
    pub(super) track: Rect,
    pub(super) thumb: Rect,
    pub(super) content_height: usize,
    pub(super) viewport_height: usize,
    pub(super) max_offset: usize,
}

impl ScrollbarGeometry {
    pub(super) fn resolve(track: Rect, content_height: usize) -> Option<Self> {
        if track.height == 0 || content_height <= usize::from(track.height) {
            return None;
        }
        let viewport_height = usize::from(track.height);
        let max_offset = content_height - viewport_height;
        Some(Self {
            track,
            thumb: Rect::default(),
            content_height,
            viewport_height,
            max_offset,
        })
    }

    /// Clamp any top offset into the valid range for this geometry.
    pub(super) fn clamp_offset(&self, offset: usize) -> usize {
        offset.min(self.max_offset)
    }

    /// Thumb height in rows: the exact visible fraction of the track,
    /// independent of scroll offset/position/following.
    pub(super) fn thumb_size(&self) -> usize {
        let track = usize::from(self.track.height);
        (self.viewport_height * track)
            .div_ceil(self.content_height)
            .clamp(1, track)
    }

    /// Thumb top row within the track for a top offset. Linear over the
    /// available travel `track − thumb_size`, so the thumb sits flush at the
    /// track top at offset 0 and flush at the track bottom at max offset,
    /// always at full height.
    pub(super) fn thumb_top(&self, offset: usize) -> usize {
        let travel = usize::from(self.track.height) - self.thumb_size();
        if travel == 0 || self.max_offset == 0 {
            return 0;
        }
        (self.clamp_offset(offset) * travel + self.max_offset / 2) / self.max_offset
    }

    pub(super) fn with_thumb(mut self, offset: usize) -> Self {
        let top = self.thumb_top(offset);
        let size = self.thumb_size();
        self.thumb = Rect::new(
            self.track.x,
            self.track.y + u16::try_from(top).unwrap_or(u16::MAX),
            self.track.width,
            u16::try_from(size).unwrap_or(u16::MAX),
        );
        self
    }

    /// Offset for a thumb dragged so its grab anchor sits at `row`. Exact
    /// inverse of `thumb_top`, clamped to the valid range.
    pub(super) fn offset_for_thumb_anchor(&self, row: u16, grab: u16) -> usize {
        let travel = usize::from(self.track.height) - self.thumb_size();
        if travel == 0 {
            return 0;
        }
        let row = usize::from(row.saturating_sub(self.track.y).min(self.track.height - 1));
        let top = row.saturating_sub(usize::from(grab));
        (top * self.max_offset + travel / 2) / travel
    }

    /// Offset whose viewport is centered on the track position of `row`.
    pub(super) fn offset_for_track_row(&self, row: u16) -> usize {
        self.offset_for_thumb_anchor(row, (self.thumb_size() / 2) as u16)
    }
}

/// Columns every scrollable pane keeps free at the right edge of its
/// interior: [`SCROLLBAR_MARGIN`] blank columns, then the
/// [`SCROLLBAR_TRACK_COLUMNS`] track flush against the right border.
///
/// The reservation is **constant** — it never depends on whether content
/// actually overflows. Wrap width is part of [`LayoutCacheKey`], so a
/// conditional reservation re-wrapped the whole transcript the moment the
/// "can this overflow?" heuristic flipped: a phantom reflow with no content
/// change. Only the *thumb* stays conditional on real overflow; reserving is
/// about width, drawing is about need.
pub(super) const SCROLLBAR_RESERVE: u16 = 2;

/// Track columns inside [`SCROLLBAR_RESERVE`].
pub(super) const SCROLLBAR_TRACK_COLUMNS: u16 = 1;

/// Blank columns between a pane's text and its scrollbar track.
pub(super) const SCROLLBAR_MARGIN: u16 = SCROLLBAR_RESERVE - SCROLLBAR_TRACK_COLUMNS;

/// Text width of a bordered pane: both borders, then the constant scrollbar
/// reservation. Shared by the conversation pane and the message composer so
/// both lay out, wrap, highlight and hit-test on the same columns.
pub(super) fn pane_text_width(outer_width: u16) -> u16 {
    outer_width
        .saturating_sub(2)
        .saturating_sub(SCROLLBAR_RESERVE)
}

/// The reserved scrollbar track of a bordered pane, given the pane `area` and
/// the text `viewport` carved out of it: the rightmost reserved column, one
/// blank margin away from the text. Collapses to zero width when the pane is
/// too narrow to hold both the margin and the track.
pub(super) fn pane_scrollbar_track(area: Rect, viewport: Rect) -> Rect {
    Rect::new(
        viewport
            .x
            .saturating_add(viewport.width)
            .saturating_add(SCROLLBAR_MARGIN),
        viewport.y,
        SCROLLBAR_TRACK_COLUMNS.min(
            area.width
                .saturating_sub(2)
                .saturating_sub(viewport.width)
                .saturating_sub(SCROLLBAR_MARGIN),
        ),
        viewport.height,
    )
}

/// Where the conversation viewport rests, and whether it follows live output.
///
/// Following pins the view to the bottom on every frame. Any scroll the user
/// makes away from the bottom stops it at once, and it stays stopped, however
/// output streams in or content changes under the view, until the user's own
/// scrolling (wheel, keys, the scrollbar) or a block they fold brings the view
/// back to the bottom.
#[derive(Debug)]
pub struct ConversationScroll {
    pub(super) offset: usize,
    pub(super) following: bool,
    max_offset: Option<usize>,
    /// The user moved the view, or folded or opened a block, since the last
    /// clamp: resting on the bottom then means they came back to it, while
    /// content shrinking under a scrolled-up view only pushes it there.
    moved: bool,
    /// Rows below the viewport, and the width they were laid out at, as of
    /// the last frame: more of them at the same width, without the user
    /// moving, is output that arrived below a scrolled-up view.
    seen_below: Option<(usize, u16)>,
    /// Output arrived below the scrolled-up view since the user last
    /// followed the tail: the pane's bottom edge says so.
    pub(super) new_below: bool,
}

impl Default for ConversationScroll {
    fn default() -> Self {
        let mut scroll = Self {
            offset: 0,
            following: false,
            max_offset: None,
            moved: false,
            seen_below: None,
            new_below: false,
        };
        scroll.bottom();
        scroll
    }
}

impl ConversationScroll {
    pub(super) fn max_offset(total_lines: usize, viewport_height: u16) -> usize {
        total_lines.saturating_sub(usize::from(viewport_height))
    }

    pub(super) fn clamp(&mut self, total_lines: usize, viewport_height: u16) {
        let max_offset = Self::max_offset(total_lines, viewport_height);
        self.max_offset = Some(max_offset);
        // Content that shrank below a scrolled-up view pushes it onto the new
        // bottom without the user coming back there.
        let pushed = !self.moved && self.offset > max_offset;
        self.moved = false;
        self.offset = if self.following {
            max_offset
        } else {
            self.offset.min(max_offset)
        };
        // A non-following view the user brought exactly onto the last valid
        // top offset is the live bottom; following resumes from there.
        if self.offset == max_offset && !pushed {
            self.following = true;
        }
    }

    /// Notes how many rows lie below the viewport after a frame's clamp.
    /// `user_moved` is whether the user scrolled, folded, or opened
    /// something in it, which changes that count without new output; so
    /// does a resize, and history loading above the view does not change it.
    fn track_below(&mut self, rows_below: usize, width: u16, user_moved: bool) {
        if self.following {
            self.new_below = false;
        } else if !user_moved
            && self
                .seen_below
                .is_some_and(|(seen, seen_width)| seen_width == width && rows_below > seen)
        {
            self.new_below = true;
        }
        self.seen_below = Some((rows_below, width));
    }

    pub(super) fn up(&mut self, lines: usize) {
        let target = self.offset.saturating_sub(lines);
        self.reveal(
            BlockRegion {
                id: BlockId::Thinking(0),
                start_line: target,
                end_line: target,
                header_lines: None,
                header_gutter: None,
            },
            1,
        );
    }
    pub(super) fn down(&mut self, lines: usize) {
        self.scroll_to(self.offset.saturating_add(lines));
    }
    #[cfg(test)]
    pub fn top(&mut self) {
        self.following = false;
        self.moved = true;
        self.offset = 0;
    }
    pub fn bottom(&mut self) {
        self.following = true;
    }

    /// Keeps the view where it is while the user folds or opens a block:
    /// what they read stays put instead of following the tail.
    pub(super) fn hold(&mut self) {
        self.following = false;
        self.moved = true;
    }

    /// Absolute top offset from a scrollbar thumb/track gesture.
    pub(super) fn scroll_to(&mut self, offset: usize) {
        // Resolve the gesture against the last rendered content, before an
        // output append can move the bottom on the next frame.
        self.offset = offset;
        self.moved = true;
        self.following = self.max_offset.is_some_and(|max| offset >= max);
    }

    pub fn reveal(&mut self, region: BlockRegion, viewport_height: u16) {
        let height = usize::from(viewport_height.max(1));
        self.following = false;
        self.moved = true;
        if region.start_line < self.offset {
            self.offset = region.start_line;
        } else if region.end_line > self.offset.saturating_add(height) {
            self.offset = region.end_line.saturating_sub(height);
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum BlockId {
    SystemPrompt,
    ModelTools,
    /// A multi-line diagnostic row of the viewed session.
    Event(u64),
    /// A descendant's multi-line diagnostic row spliced into this view.
    DescendantEvent {
        session: SessionId,
        item: u64,
    },
    /// A compaction still producing its summary, by its start sequence.
    Compacting(u64),
    Compaction(u64),
    /// A compaction whose summary failed, by the failure's sequence.
    CompactionFailed(u64),
    PluginMessage(u64),
    AgentMd(u64),
    SkillLoaded(u64),
    /// Input the engine added to the model's, such as the memory
    /// snapshot turn, by its event's sequence.
    ModelInput(u64),
    /// A model's memory change, by its event's sequence: a click opens the
    /// Memory panel at the memory.
    MemoryChange(u64),
    ProducerMessage(ProducerMessageId),
    /// A message between the ACP agent's sessions, by its event's sequence.
    AgentSessionMessage(u64),
    /// A command of the ACP agent's that ended after running in the
    /// background, by its event's sequence.
    AgentBackgroundEnded(u64),
    MediaFile {
        turn_seq: u64,
        content_index: u32,
    },
    Thinking(u64),
    /// A silent reply's row, by its text part's ID: a click opens its note
    /// (`docs/site/specs/silent-replies.md` section 5).
    NoReply(u64),
    /// The footer that closes the reply of the assistant block with this
    /// item ID: a click opens its revert/fork menu.
    ReplyEnd(u64),
    /// The reduced mode's work row of the fold that starts at this block's
    /// child.
    Work {
        item: u64,
        child: u32,
    },
    /// The lines an open fold shows, its work row through its work, in one
    /// item: never a click target, it tells the pane how long to pin the
    /// row (`render_conversation`). A fold across items has one in each.
    WorkSpan {
        item: u64,
        child: u32,
    },
    Tool(cookie_agent_protocol::ToolCallId),
    ToolOutput {
        call_id: cookie_agent_protocol::ToolCallId,
        section: ToolOutputSection,
    },
    /// A row of history the display view has not loaded, which reads it:
    /// the history before this sequence.
    History(u64),
    /// The row that reads a call's result the display view cut, whole.
    ToolCut(cookie_agent_protocol::ToolCallId),
    /// A call whose long output lines the compact profile cuts at the
    /// right edge, opened: its lines wrap whole.
    ToolWrap(cookie_agent_protocol::ToolCallId),
    /// The row that loads, or puts away, the complete content of a call's
    /// cut display block.
    ToolFull {
        call_id: cookie_agent_protocol::ToolCallId,
        block: u32,
    },
    /// The label of a message another agent sent, item `item`, that opens
    /// the sending agent's session.
    SenderSession {
        item: u64,
        session: SessionId,
    },
    /// A row of a call's display that opens the session it refers to.
    ToolSession {
        call_id: cookie_agent_protocol::ToolCallId,
        session: SessionId,
    },
    /// A row of a call's display, the `link` block at this index, that
    /// opens the memory it names in the Memory panel.
    ToolMemory {
        call_id: cookie_agent_protocol::ToolCallId,
        block: u32,
    },
    /// An attachment's line, whose `↗ open` opens it in the web page.
    AttachmentOpen(AttachmentKey),
    /// The row under a long user message, input `seq`, that shows the rest
    /// of it or folds it again.
    UserMore(u64),
    /// The fold under the task an agent delegated the session with, input
    /// `seq`, that shows how to reply to it.
    DelegatedTask(u64),
    /// The line of the file at `index` of the user message `seq`, whose
    /// `↗ open` opens it in the web page.
    UserFile {
        seq: u64,
        index: u32,
    },
    /// The line of a call's `media` display block at this index, whose
    /// `↗ open` opens it in the web page.
    ToolMedia {
        call_id: cookie_agent_protocol::ToolCallId,
        block: u32,
    },
    /// A name, or the `↗ open`, on a folded work row's line of the media
    /// its calls returned (`docs/site/specs/folded-media.md` section 5):
    /// the fold `item`/`child`, the file's `index` in the row's list, and
    /// where the target stands after the line's lead, `from` and `columns`
    /// wide.
    SeenMedia {
        item: u64,
        child: u32,
        index: u32,
        from: u16,
        columns: u16,
    },
    /// *Allow* and *Deny* of an attachment that waits for the user.
    AttachmentAllow(AttachmentKey),
    AttachmentDeny(AttachmentKey),
    CommittedTool {
        turn_seq: u64,
        content_index: u32,
    },
}

/// Whether the region `id` is a file's line, whose `↗ open` opens the file
/// in the web page.
pub(super) fn opens_file(id: BlockId) -> bool {
    matches!(
        id,
        BlockId::AttachmentOpen(_)
            | BlockId::UserFile { .. }
            | BlockId::ToolMedia { .. }
            | BlockId::MediaFile { .. }
    )
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum ToolOutputSection {
    Detail,
    Stdout,
    Stderr,
}

/// A contiguous logical-line range owned by one collapsible transcript block.
/// Stage 4 mouse handling can translate a y coordinate to a logical line by
/// adding the conversation scroll offset, then find the containing region.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BlockRegion {
    pub(super) id: BlockId,
    pub(super) start_line: usize,
    pub(super) end_line: usize,
    /// Item header height before viewport clipping; None retains single-row hover.
    pub(super) header_lines: Option<usize>,
    /// Columns of chrome the builder hung in front of this block's header
    /// rows, counted from the spans it created them with (`chrome` in the tool
    /// layout). Provenance, not inference: the same glyphs arriving later in
    /// the row are command output — a tree listing really does start with
    /// `"│ "` — and must stay inside the highlight. `None` for blocks whose
    /// builder does not count its gutters, where `block_hit` falls back to
    /// reading the row.
    pub(super) header_gutter: Option<u16>,
}

/// The logical-line range of one user message row, paired with the physical
/// sequence of its `UserInputSubmitted` event. Clicking the range opens the
/// copy/revert/fork menu, which targets the sequence with `through_seq`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct UserRegion {
    pub(super) seq: u64,
    pub(super) start_line: usize,
    pub(super) end_line: usize,
}

/// Width-resolved transcript output and its stage-4 block hit map.
#[derive(Clone, Default)]
pub(super) struct TranscriptLayout {
    pub(super) lines: Vec<Line<'static>>,
    pub(super) regions: Vec<BlockRegion>,
    pub(super) user_regions: Vec<UserRegion>,
}

/// Rendered rows shared by reference: a part, tool row, or item renders its
/// rows once and every cache and assembled view above it holds the same
/// allocation.
pub(super) type Chunk = std::sync::Arc<[Line<'static>]>;

/// The one blank row between transcript items.
fn blank_chunk() -> Chunk {
    static BLANK: std::sync::LazyLock<Chunk> =
        std::sync::LazyLock::new(|| std::sync::Arc::from(vec![Line::default()]));
    Chunk::clone(&BLANK)
}

/// A line sequence assembled from shared [`Chunk`]s: appending an unchanged
/// item, part, or tool row costs a pointer, never a copy of its rows.
#[derive(Clone, Default)]
pub(super) struct LineChunks {
    chunks: Vec<Chunk>,
    /// The line index each chunk starts at.
    starts: Vec<usize>,
    len: usize,
}

impl LineChunks {
    pub(super) fn len(&self) -> usize {
        self.len
    }

    pub(super) fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub(super) fn push_chunk(&mut self, chunk: Chunk) {
        if chunk.is_empty() {
            return;
        }
        self.starts.push(self.len);
        self.len += chunk.len();
        self.chunks.push(chunk);
    }

    fn push_lines(&mut self, lines: Vec<Line<'static>>) {
        if !lines.is_empty() {
            self.push_chunk(lines.into());
        }
    }

    pub(super) fn get(&self, index: usize) -> Option<&Line<'static>> {
        if index >= self.len {
            return None;
        }
        let chunk = self.starts.partition_point(|start| *start <= index) - 1;
        self.chunks[chunk].get(index - self.starts[chunk])
    }

    /// Keep the first `len` lines.
    fn truncate(&mut self, len: usize) {
        if len >= self.len {
            return;
        }
        let kept = self.starts.partition_point(|start| *start < len);
        self.chunks.truncate(kept);
        self.starts.truncate(kept);
        self.len = len;
        if let (Some(last), Some(start)) = (self.chunks.last_mut(), self.starts.last())
            && start + last.len() > len
        {
            *last = last[..len - start].into();
        }
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &Line<'static>> {
        self.chunks.iter().flat_map(|chunk| chunk.iter())
    }

    pub(super) fn to_vec(&self) -> Vec<Line<'static>> {
        self.iter().cloned().collect()
    }

    #[cfg(test)]
    pub(super) fn chunks(&self) -> &[Chunk] {
        &self.chunks
    }
}

impl std::ops::Index<usize> for LineChunks {
    type Output = Line<'static>;

    fn index(&self, index: usize) -> &Line<'static> {
        self.get(index).expect("line index in range")
    }
}

/// Indexed read access to rendered lines, whether one slice or chunks.
pub(super) trait LineSource {
    fn line_count(&self) -> usize;
    fn line_at(&self, index: usize) -> Option<&Line<'static>>;
}

impl LineSource for [Line<'static>] {
    fn line_count(&self) -> usize {
        self.len()
    }

    fn line_at(&self, index: usize) -> Option<&Line<'static>> {
        self.get(index)
    }
}

impl LineSource for Vec<Line<'static>> {
    fn line_count(&self) -> usize {
        self.len()
    }

    fn line_at(&self, index: usize) -> Option<&Line<'static>> {
        self.get(index)
    }
}

impl LineSource for LineChunks {
    fn line_count(&self) -> usize {
        self.len
    }

    fn line_at(&self, index: usize) -> Option<&Line<'static>> {
        self.get(index)
    }
}

/// The cached, assembled transcript: [`TranscriptLayout`] over shared
/// chunks.
#[derive(Clone, Default)]
pub(super) struct ChunkedLayout {
    pub(super) lines: LineChunks,
    pub(super) regions: Vec<BlockRegion>,
    pub(super) user_regions: Vec<UserRegion>,
}

impl From<TranscriptLayout> for ChunkedLayout {
    fn from(layout: TranscriptLayout) -> Self {
        let mut lines = LineChunks::default();
        lines.push_lines(layout.lines);
        Self {
            lines,
            regions: layout.regions,
            user_regions: layout.user_regions,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct LayoutCacheKey {
    pub(super) session_id: SessionId,
    pub(super) session_generation: u64,
    /// The machines' labels' fingerprint, which tool and work rows show.
    pub(super) machines: u64,
    pub(super) width: u16,
    pub(super) theme: ThemeKey,
    pub(super) highlighter: usize,
    pub(super) minimum_event_level: crate::state::EventLevel,
    pub(super) transcript: TranscriptMode,
}

#[derive(Default)]
pub(super) struct LayoutCache {
    pub(super) key: Option<LayoutCacheKey>,
    /// Bumped whenever `layout` changes, so views derived from it (the
    /// descendant splice) know when to rebuild.
    pub(super) revision: u64,
    pub(super) layout: ChunkedLayout,
    items: Vec<CachedItemLayout>,
    item_offsets: Vec<ItemAssemblyOffset>,
    assistant_parts: HashMap<u64, CachedAssistantPartLayout>,
    tool_rows: HashMap<BlockId, CachedToolLayout>,
    system_prompt: Option<CachedSystemPromptLayout>,
    /// Each live work row's lines, by its fold's lead and line (0 the
    /// text, 1 the call), with when each was first drawn.
    work_lines: HashMap<(WorkKey, u8), (String, jiff::Timestamp)>,
    #[cfg(test)]
    pub(super) item_layout_passes: u64,
    #[cfg(test)]
    pub(super) item_assembly_passes: u64,
    pub(super) assistant_part_layout_passes: u64,
}

/// What `item`'s layout key reads of the time: whether it is an ended
/// background command that settles at `now`.
fn settling_key(state: &SessionState, item: &TranscriptItem, now: jiff::Timestamp) -> u64 {
    match item {
        TranscriptItem::AgentBackgroundEnded { seq, ended_at, .. } => {
            u64::from(state.background_settling(*seq, *ended_at, now))
        }
        _ => 0,
    }
}

/// A hash of what the attach tags of `item`'s texts resolved to, for its
/// layout key; 0 for none.
fn attachments_key(state: &SessionState, item: &TranscriptItem) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let TranscriptItem::Assistant { children, .. } = item else {
        return 0;
    };
    let mut hasher = std::hash::DefaultHasher::new();
    let mut any = false;
    for child in children {
        if let AssistantChild::Text { id, .. } = child
            && let Some(attachments) = state.attachments_of(*id)
        {
            any = true;
            id.hash(&mut hasher);
            cookie_agent_client_state::hash_debug(attachments, &mut hasher);
        }
    }
    if any { hasher.finish() } else { 0 }
}

/// Where an `<attach …/>` tag stands: its turn, its text part, and its
/// order there.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) struct AttachmentKey {
    pub(super) model_turn_seq: u64,
    pub(super) content_index: u32,
    pub(super) ordinal: u32,
}

/// Where a session's conversation was scrolled when the user switched away
/// from it: restored when they come back. A view following the tail parks
/// nothing and comes back at the tail.
#[derive(Clone, Copy, Debug)]
pub(in crate::ui) struct ParkedScroll {
    anchor: ScrollAnchorPoint,
    row_offset: usize,
}

#[derive(Clone, Copy, Debug)]
enum ScrollAnchorPoint {
    Item(u64),
    /// This many rows above an item's start.
    AboveItem(u64, usize),
    BlockStart(BlockId),
    BlockEnd(BlockId),
}

impl BlockId {
    /// The work row of the fold `key`.
    pub(super) fn work(key: WorkKey) -> Self {
        Self::Work {
            item: key.item,
            child: key.child,
        }
    }

    /// The lines the open fold `key` shows in one item.
    pub(super) fn work_span(key: WorkKey) -> Self {
        Self::WorkSpan {
            item: key.item,
            child: key.child,
        }
    }

    /// The work row a span belongs to.
    fn span_row(self) -> Option<Self> {
        match self {
            Self::WorkSpan { item, child } => Some(Self::Work { item, child }),
            _ => None,
        }
    }
}

/// How long a work row's new line draws dim: one animation step.
const FRESH_WORK_LINE: std::time::Duration = std::time::Duration::from_millis(350);

impl LayoutCache {
    /// Notes the lines the work row of the fold `lead` shows at `now`, and
    /// the newest file its media line names (by digest), and which of them
    /// first showed less than [`FRESH_WORK_LINE`] ago.
    fn note_work_lines(
        &mut self,
        lead: WorkKey,
        lines: Option<&WorkLines>,
        newest_seen: Option<&String>,
        now: jiff::Timestamp,
    ) -> WorkLinesFresh {
        let mut note = |slot: u8, line: Option<&String>| {
            let Some(line) = line else {
                self.work_lines.remove(&(lead, slot));
                return false;
            };
            let (seen, at) = self
                .work_lines
                .entry((lead, slot))
                .or_insert_with(|| (line.clone(), now));
            if seen != line {
                *seen = line.clone();
                *at = now;
            }
            std::time::Duration::try_from(now.duration_since(*at))
                .is_ok_and(|age| age < FRESH_WORK_LINE)
        };
        WorkLinesFresh {
            text: note(0, lines.and_then(|lines| lines.text.as_ref())),
            tool: note(1, lines.and_then(|lines| lines.tool.as_ref())),
            seen: note(2, newest_seen),
        }
    }

    /// The closest stable boundary before the viewport, plus its row offset.
    /// Block ends also anchor text following a tool within one assistant item.
    /// A row of history not loaded is never one: the history it loads takes
    /// its place. While one shows in the `height` rows of the viewport, the
    /// first item after it anchors instead, so loaded history arrives above
    /// what the user reads.
    fn scroll_anchor(&self, offset: usize, height: usize) -> Option<(ScrollAnchorPoint, usize)> {
        let history = |item: &CachedItemLayout| {
            item.key
                .interaction
                .iter()
                .any(|(id, _)| matches!(id, BlockId::History(_)))
        };
        let shown_history = self
            .items
            .iter()
            .zip(&self.item_offsets)
            .find(|(item, start)| {
                history(item) && start.lines >= offset && start.lines < offset + height
            })
            .map(|(_, start)| start.lines);
        if let Some(history_start) = shown_history
            && let Some((item, start)) = self
                .items
                .iter()
                .zip(&self.item_offsets)
                .find(|(item, start)| !history(item) && start.lines > history_start)
        {
            return Some((
                ScrollAnchorPoint::AboveItem(item.key.id, start.lines - offset),
                0,
            ));
        }
        self.items
            .iter()
            .zip(&self.item_offsets)
            .filter(|(item, _)| !history(item))
            .map(|(item, start)| (ScrollAnchorPoint::Item(item.key.id), start.lines))
            .chain(
                self.layout
                    .regions
                    .iter()
                    // Output notices move after the newly revealed lines;
                    // anchor their containing tool's content instead.
                    .filter(|region| {
                        !matches!(
                            region.id,
                            BlockId::ToolOutput { .. }
                                | BlockId::ToolFull { .. }
                                | BlockId::ToolCut(_)
                                | BlockId::ToolWrap(_)
                                | BlockId::History(_)
                                | BlockId::ToolSession { .. }
                                | BlockId::SenderSession { .. }
                                | BlockId::ToolMemory { .. }
                                | BlockId::AttachmentOpen(_)
                                | BlockId::UserFile { .. }
                                | BlockId::ToolMedia { .. }
                                | BlockId::SeenMedia { .. }
                                | BlockId::AttachmentAllow(_)
                                | BlockId::AttachmentDeny(_)
                        )
                    })
                    .flat_map(|region| {
                        [
                            (ScrollAnchorPoint::BlockStart(region.id), region.start_line),
                            (ScrollAnchorPoint::BlockEnd(region.id), region.end_line),
                        ]
                    }),
            )
            .filter(|(_, line)| *line <= offset)
            .max_by_key(|(_, line)| *line)
            .map(|(point, line)| (point, offset - line))
    }

    /// Ask for the code rendered plain on `lines` (of the assembled layout)
    /// to be highlighted, marking each item holding some for its next
    /// layout. True when any was asked for.
    fn request_highlights(&mut self, lines: std::ops::Range<usize>) -> bool {
        let total = self.layout.lines.len();
        let first = self
            .item_offsets
            .partition_point(|offset| offset.lines <= lines.start)
            .saturating_sub(1);
        let mut requested = false;
        for index in first..self.items.len().min(self.item_offsets.len()) {
            let start = self.item_offsets[index].lines;
            if start >= lines.end {
                break;
            }
            let item = &mut self.items[index];
            if item.deferred.is_empty() {
                continue;
            }
            let end = self
                .item_offsets
                .get(index + 1)
                .map_or(total, |next| next.lines);
            // The item's rows end the span its separator opens.
            let body = end.saturating_sub(item.layout.lines.len());
            for (rows, highlight) in &item.deferred {
                if body + rows.start < lines.end && body + rows.end > lines.start {
                    highlight.request();
                    item.highlight_requested = true;
                    requested = true;
                }
            }
        }
        requested
    }

    fn anchor_line(&self, point: ScrollAnchorPoint) -> Option<usize> {
        match point {
            ScrollAnchorPoint::Item(id) => self
                .items
                .iter()
                .zip(&self.item_offsets)
                .find_map(|(item, start)| (item.key.id == id).then_some(start.lines)),
            ScrollAnchorPoint::AboveItem(id, rows) => self
                .items
                .iter()
                .zip(&self.item_offsets)
                .find_map(|(item, start)| {
                    (item.key.id == id).then_some(start.lines.saturating_sub(rows))
                }),
            ScrollAnchorPoint::BlockStart(id) | ScrollAnchorPoint::BlockEnd(id) => self
                .layout
                .regions
                .iter()
                .find(|region| region.id == id)
                .map(|region| match point {
                    ScrollAnchorPoint::BlockStart(_) => region.start_line,
                    _ => region.end_line,
                }),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct ItemAssemblyOffset {
    /// Boundary before this item's optional separator and rendered lines.
    lines: usize,
    regions: usize,
    user_regions: usize,
}

impl ItemAssemblyOffset {
    fn at_end(layout: &ChunkedLayout) -> Self {
        Self {
            lines: layout.lines.len(),
            regions: layout.regions.len(),
            user_regions: layout.user_regions.len(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SystemPromptLayoutKey {
    fingerprint: cookie_agent_protocol::Sha256Digest,
    snapshot_agent: AgentId,
    draft_agent: Option<AgentId>,
    expanded: bool,
    /// The pinned tools block renders with the system prompt.
    model_tools: Option<std::sync::Arc<[String]>>,
    model_deferred_tools: std::sync::Arc<[String]>,
    model_tools_expanded: bool,
    /// Whose bridge the tools are, which the block's title names.
    acp_agent: Option<AgentId>,
    /// What the ACP agent's session was given, which the system prompt
    /// block shows in place of the snapshot's prompt.
    acp_system_prompt: Option<cookie_agent_client_state::AcpSystemPrompt>,
}

struct CachedSystemPromptLayout {
    key: SystemPromptLayoutKey,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ItemLayoutKey {
    id: u64,
    version: u64,
    interaction: Vec<(BlockId, bool)>,
    /// Animation bucket for items with a streaming thinking part (0 otherwise),
    /// so the "thinking…" ellipsis advances without a transcript mutation.
    clock: u8,
    /// Display-name revision for assistant items (0 otherwise), so headers
    /// relabel when a name arrives after the item was first laid out.
    model_names: u64,
    /// What the item's layout reads of the reduced mode's folds
    /// (`item_fold_key`).
    fold: u64,
}

#[derive(Clone, Default)]
struct ItemLayout {
    lines: Vec<Line<'static>>,
    regions: Vec<BlockRegion>,
    /// Physical event sequence when this item is a user message row.
    user_seq: Option<u64>,
}

/// [`ItemLayout`] over shared chunks: an assistant item holds one chunk per
/// child, so re-laying it out after one child changed reuses every other
/// child's rows by reference.
#[derive(Clone, Default)]
struct ChunkedItem {
    lines: LineChunks,
    regions: Vec<BlockRegion>,
    user_seq: Option<u64>,
}

impl ChunkedItem {
    /// Append one child's rows and its regions, shifted to where they land.
    fn push(&mut self, lines: &Chunk, regions: &[BlockRegion]) {
        let start = self.lines.len();
        self.regions
            .extend(regions.iter().map(|region| BlockRegion {
                start_line: start + region.start_line,
                end_line: start + region.end_line,
                ..*region
            }));
        self.lines.push_chunk(Chunk::clone(lines));
    }

    /// [`Self::push`] for a multi-chunk child.
    fn push_chunks(&mut self, lines: &LineChunks, regions: &[BlockRegion]) {
        let start = self.lines.len();
        self.regions
            .extend(regions.iter().map(|region| BlockRegion {
                start_line: start + region.start_line,
                end_line: start + region.end_line,
                ..*region
            }));
        for chunk in &lines.chunks {
            self.lines.push_chunk(Chunk::clone(chunk));
        }
    }

    fn push_layout(&mut self, layout: ItemLayout) {
        let start = self.lines.len();
        self.regions
            .extend(layout.regions.into_iter().map(|region| BlockRegion {
                start_line: start + region.start_line,
                end_line: start + region.end_line,
                ..region
            }));
        self.lines.push_lines(layout.lines);
    }

    fn flatten(self) -> ItemLayout {
        ItemLayout {
            lines: self.lines.to_vec(),
            regions: self.regions,
            user_seq: self.user_seq,
        }
    }
}

impl From<ItemLayout> for ChunkedItem {
    fn from(layout: ItemLayout) -> Self {
        let mut lines = LineChunks::default();
        lines.push_lines(layout.lines);
        Self {
            lines,
            regions: layout.regions,
            user_seq: layout.user_seq,
        }
    }
}

#[derive(Clone)]
struct CachedItemLayout {
    key: ItemLayoutKey,
    /// The layout asked for some of `deferred`: render the item again.
    highlight_requested: bool,
    /// Rows of `layout` whose code renders plain, highlighting deferred.
    deferred: Vec<DeferredRows>,
    layout: ChunkedItem,
    /// For an assistant item, one line per child: where that child's rows
    /// (with the gutter row separating it from a different kind) begin in
    /// `layout.lines`. Descendant rows splice between children there.
    child_lines: Vec<usize>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct AssistantPartLayoutKey {
    version: u64,
    expanded: bool,
    streaming: bool,
    /// Animated ellipsis bucket while thinking streams (0 when settled).
    dots: u8,
    /// Sealed thinking duration shown as "thought for Ns" when known.
    duration: Option<Duration>,
}

#[derive(Clone)]
struct CachedAssistantPartLayout {
    key: AssistantPartLayoutKey,
    lines: LineChunks,
    regions: Vec<BlockRegion>,
    /// A reply's rendered markdown blocks and the rows each wrapped to, so
    /// the next render of this part re-wraps only blocks that changed.
    blocks: Vec<WrappedBlock>,
    /// A thinking part's counted rows, carried to its next render.
    thinking_rows: ThinkingRows,
    /// Rows rendering code plain, highlighting deferred.
    deferred: Vec<DeferredRows>,
}

/// One rendered markdown block and the rows it wrapped to.
type WrappedBlock = (std::sync::Arc<[MarkdownLine]>, Chunk);

/// Rows of a part or item rendering a block's code plain, and the handle
/// that asks for it highlighted.
type DeferredRows = (std::ops::Range<usize>, crate::markdown::DeferredHighlight);

/// Everything one tool row renders from beyond the cache-wide inputs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ToolLayoutKey {
    /// The call's [`crate::state::ToolCallState::revision`]; `None` while
    /// the row is a placeholder.
    revision: Option<u64>,
    /// Expansion of the row, then of its detail, stdout and stderr output.
    expanded: [bool; 4],
    /// How its long code and output lines show.
    long_lines: LongLines,
    /// Animation bucket while the call runs (0 otherwise).
    clock: u8,
    /// The machines' labels' fingerprint.
    machines: u64,
}

#[derive(Clone)]
struct CachedToolLayout {
    key: ToolLayoutKey,
    lines: Chunk,
    regions: Vec<BlockRegion>,
}

struct TranscriptRenderContext<'a> {
    /// The time a row that changes with it, a settling background command's,
    /// is laid out at.
    now: jiff::Timestamp,
    expanded: Option<&'a HashSet<BlockId>>,
    width: u16,
    /// The compact profile: tool output lines are cut at the right edge
    /// rather than wrapped mid-word, until the call is opened.
    compact: bool,
    theme: &'a Theme,
    highlighter: &'a dyn Highlighter,
    minimum_event_level: crate::state::EventLevel,
    /// The reduced mode's folds; none in the full mode.
    folds: &'a FoldPlan,
    /// Each fold's work row and which of its lines just changed, by lead.
    work_rows: &'a WorkRows<'a>,
    /// Animation bucket (0–3) driving the streaming "thinking…" ellipsis.
    clock_bucket: u8,
    /// How many of the user's messages wait behind a compaction in
    /// progress, which its row says.
    compaction_waits: usize,
    model_names: &'a ModelDisplayNames,
    /// The machines' labels of this session's calls.
    machines: &'a cookie_agent_client_state::call_machines::MachineLabels,
    assistant_part_cache: &'a mut HashMap<u64, CachedAssistantPartLayout>,
    assistant_part_layout_passes: &'a mut u64,
    tool_cache: &'a mut HashMap<BlockId, CachedToolLayout>,
    assistant_child_lines: &'a mut Vec<usize>,
    /// Render settled code plain unless its highlighting is at hand; the
    /// cached layout highlights what comes into view.
    defer_highlights: bool,
    /// The item's rows rendering code plain.
    deferred_highlights: &'a mut Vec<DeferredRows>,
    /// Where a figure's link points.
    figure_links: FigureLinks<'a>,
}

/// How many of the user's messages wait behind `state`'s compaction: those
/// queued for its next run and those steered into its run.
fn compaction_waits(state: &SessionState) -> usize {
    if state.is_compacting() {
        state.queued_inputs.entries().len() + state.pending_inputs.len()
    } else {
        0
    }
}

/// What a figure's link into the web page is made of: the page's address,
/// when the TUI knows one, and the session shown.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct FigureLinks<'a> {
    pub(super) page_url: Option<&'a str>,
    pub(super) session: Option<SessionId>,
}

impl FigureLinks<'_> {
    /// Whether a file can be linked: the TUI knows the page and the
    /// session.
    pub(super) fn linkable(&self) -> bool {
        self.page_url.is_some() && self.session.is_some()
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct BlockHit {
    pub(super) rect: Rect,
    pub(super) id: BlockId,
    pub(super) hover_rect: Option<Rect>,
    pub(super) toggle_rect: Option<Rect>,
    /// The background button of a running call's title row, when shown.
    pub(super) action_rect: Option<Rect>,
    /// The memory URL a call's title row names, which opens the memory in
    /// the Memory panel, or the expanded tools row's link to the deferred
    /// tools prompt.
    pub(super) link_rect: Option<Rect>,
}

impl BlockHit {
    /// The cells a hover paints: the block's header content rect, clipped to
    /// its hit rect and to `viewport` (which already stops before the
    /// reserved scrollbar columns), minus a background button with the blank
    /// column before it and the rest of its row, and minus a memory link
    /// with a blank column on each side. The header highlight leaves out
    /// what hovers on its own, so the highlights never touch.
    pub(super) fn hover_cells(&self, viewport: Option<Rect>) -> Vec<Rect> {
        let Some(rect) = self.hover_rect.map(|rect| rect.intersection(self.rect)) else {
            return Vec::new();
        };
        let rect = viewport.map_or(rect, |viewport| rect.intersection(viewport));
        let on_header = |button: &Rect| button.y >= rect.y && button.y < rect.bottom();
        // Each target on the title row takes the columns `[start, end)`.
        let mut taken = self
            .action_rect
            .filter(on_header)
            .map(|button| (button.y, button.x.saturating_sub(1), rect.right()))
            .into_iter()
            .chain(self.link_rect.filter(on_header).map(|link| {
                (
                    link.y,
                    link.x.saturating_sub(1),
                    link.right().saturating_add(1),
                )
            }))
            .collect::<Vec<_>>();
        let Some(&(row, _, _)) = taken.first() else {
            return vec![rect];
        };
        taken.retain(|(y, _, _)| *y == row);
        taken.sort_by_key(|(_, start, _)| *start);
        let mut cells = vec![Rect::new(rect.x, rect.y, rect.width, row - rect.y)];
        let mut x = rect.x;
        for (_, start, end) in taken {
            let start = start.clamp(x, rect.right());
            cells.push(Rect::new(x, row, start - x, 1));
            x = end.clamp(x, rect.right());
        }
        cells.push(Rect::new(x, row, rect.right() - x, 1));
        cells.push(Rect::new(
            rect.x,
            row + 1,
            rect.width,
            rect.bottom() - row - 1,
        ));
        cells.retain(|rect| !rect.is_empty());
        cells
    }
}

// Layout cache validity depends on each independent render input; grouping them
// would obscure invalidation semantics without reducing call-site complexity.
#[allow(clippy::too_many_arguments)]
#[cfg(test)]
pub(super) fn ensure_cached_transcript_layout(
    cache: &mut LayoutCache,
    session_id: SessionId,
    state: &SessionState,
    draft_agent: Option<&AgentId>,
    expanded: Option<&HashSet<BlockId>>,
    width: u16,
    theme: &Theme,
    highlighter: &dyn Highlighter,
    minimum_event_level: crate::state::EventLevel,
    clock_bucket: u8,
    model_names: &ModelDisplayNames,
) -> bool {
    ensure_cached_transcript_layout_in(
        cache,
        session_id,
        state,
        draft_agent,
        expanded,
        width,
        theme,
        highlighter,
        TranscriptView::full(minimum_event_level),
        clock_bucket,
        model_names,
        None,
    )
}

/// What the cached transcript layout shows apart from the session: the
/// diagnostics filter, the transcript mode, and the time live work rows
/// count to.
#[derive(Clone, Copy, Debug)]
pub(super) struct TranscriptView<'a> {
    pub(super) minimum_event_level: crate::state::EventLevel,
    pub(super) transcript: TranscriptMode,
    pub(super) now: jiff::Timestamp,
    /// Each runtime's machine, once a listing answered.
    pub(super) machines: Option<&'a cookie_agent_client_state::call_machines::RuntimeMachines>,
    /// The compact profile: long tool output lines are cut at the right
    /// edge until the call is opened.
    pub(super) compact: bool,
}

impl TranscriptView<'_> {
    /// The reduced mode's folds of `state`; none in the full mode.
    pub(super) fn folds(&self, state: &SessionState) -> std::sync::Arc<FoldPlan> {
        match self.transcript {
            TranscriptMode::Reduced => state.fold_plan(),
            TranscriptMode::Full => std::sync::Arc::default(),
        }
    }

    /// The full mode at a fixed time, as tests of the full transcript lay
    /// it out.
    #[cfg(test)]
    pub(super) fn full(minimum_event_level: crate::state::EventLevel) -> Self {
        Self {
            minimum_event_level,
            transcript: TranscriptMode::Full,
            now: jiff::Timestamp::UNIX_EPOCH,
            machines: None,
            compact: false,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn ensure_cached_transcript_layout_in(
    cache: &mut LayoutCache,
    session_id: SessionId,
    state: &SessionState,
    draft_agent: Option<&AgentId>,
    expanded: Option<&HashSet<BlockId>>,
    width: u16,
    theme: &Theme,
    highlighter: &dyn Highlighter,
    view: TranscriptView<'_>,
    clock_bucket: u8,
    model_names: &ModelDisplayNames,
    page_url: Option<&str>,
) -> bool {
    let TranscriptView {
        minimum_event_level,
        transcript,
        now,
        machines,
        compact,
    } = view;
    let machines =
        cookie_agent_client_state::call_machines::MachineLabels::of_session(state, machines);
    let folds = view.folds(state);
    let room = work_line_room(width);
    // Only the rows still working change with the clock; the plan holds
    // the rest.
    let live = folds
        .live_keys()
        .filter_map(|lead| {
            let row = folds.work_row(state, lead, now, room)?;
            let newest = row.summary.seen.last().map(|seen| &seen.artifact.sha256);
            let fresh = cache.note_work_lines(lead, row.lines.as_ref(), newest, now);
            Some((lead, (row, fresh)))
        })
        .collect::<HashMap<_, _>>();
    cache
        .work_lines
        .retain(|(lead, _), _| live.contains_key(lead));
    let work_rows = WorkRows {
        folds: &folds,
        live,
    };
    let fold_key = |item: &TranscriptItem| {
        item_fold_key(&folds, &work_rows, item, expanded)
            ^ attachments_key(state, item)
            ^ machines.key()
            ^ settling_key(state, item, now)
    };
    let key = LayoutCacheKey {
        session_id,
        session_generation: state.generation,
        machines: machines.key(),
        width,
        theme: theme.key(),
        highlighter: highlighter as *const dyn Highlighter as *const () as usize,
        minimum_event_level,
        transcript,
    };
    let full_rebuild = cache.key != Some(key);
    if full_rebuild {
        cache.key = Some(key);
        cache.layout = ChunkedLayout::default();
        cache.items.clear();
        cache.item_offsets.clear();
        cache.assistant_parts.clear();
        cache.tool_rows.clear();
        cache.system_prompt = None;
    }

    let prompt_key = cookie_agent_client_state::rows::run_system_prompt(state).map(|snapshot| {
        SystemPromptLayoutKey {
            fingerprint: snapshot.prompt_fingerprint.clone(),
            snapshot_agent: snapshot.agent.clone(),
            draft_agent: draft_agent.cloned(),
            expanded: expanded.is_some_and(|blocks| blocks.contains(&BlockId::SystemPrompt)),
            model_tools: state.model_tools.clone(),
            model_deferred_tools: state.model_deferred_tools.clone(),
            model_tools_expanded: expanded
                .is_some_and(|blocks| blocks.contains(&BlockId::ModelTools)),
            acp_agent: state.acp.agent.clone(),
            acp_system_prompt: state.acp.system_prompt.clone(),
        }
    });
    let system_prompt_changed =
        cache.system_prompt.as_ref().map(|cached| &cached.key) != prompt_key.as_ref();
    if system_prompt_changed {
        cache.layout = ChunkedLayout::default();
        cache.item_offsets.clear();
        cache.system_prompt = if let (Some(snapshot), Some(prompt_key)) = (
            cookie_agent_client_state::rows::run_system_prompt(state),
            prompt_key,
        ) {
            if cookie_agent_client_state::rows::shows_system_prompt(state) {
                let layout =
                    system_prompt_layout(state, snapshot, draft_agent, expanded, width, theme);
                append_chunked_item(&mut cache.layout, &layout.into());
            }
            if let Some(tools) = state.model_tools.as_deref() {
                append_chunked_item(
                    &mut cache.layout,
                    &model_tools_layout(state, tools, expanded, width, theme).into(),
                );
            }
            Some(CachedSystemPromptLayout { key: prompt_key })
        } else {
            None
        };
    }

    let first_dirty = if full_rebuild || system_prompt_changed {
        Some(0)
    } else {
        state
            .transcript
            .iter()
            .enumerate()
            .find_map(|(index, item)| {
                (!cache.items.get(index).is_some_and(|cached| {
                    !cached.highlight_requested
                        && item_layout_key_matches(
                            &cached.key,
                            state,
                            item,
                            expanded,
                            clock_bucket,
                            model_names,
                            transcript,
                            fold_key(item),
                        )
                }))
                .then_some(index)
            })
            .or_else(|| {
                (cache.items.len() != state.transcript.len()).then_some(state.transcript.len())
            })
    };
    let Some(first_dirty) = first_dirty else {
        return true;
    };

    if !full_rebuild && !system_prompt_changed {
        let offset = cache
            .item_offsets
            .get(first_dirty)
            .copied()
            .unwrap_or_else(|| ItemAssemblyOffset::at_end(&cache.layout));
        cache.layout.lines.truncate(offset.lines);
        cache.layout.regions.truncate(offset.regions);
        cache.layout.user_regions.truncate(offset.user_regions);
        cache.item_offsets.truncate(first_dirty);
    }

    // Items from the first dirty one on are matched by id, not position: a
    // row moved to the end (a folded warning) shifts every later item by
    // one, and each of them is still exactly what it was.
    let mut previous = cache
        .items
        .drain(first_dirty.min(cache.items.len())..)
        .map(|cached| (cached.key.id, cached))
        .collect::<HashMap<_, _>>();
    for item in state.transcript.iter().skip(first_dirty) {
        cache
            .item_offsets
            .push(ItemAssemblyOffset::at_end(&cache.layout));
        let reusable = previous.remove(&item.id()).filter(|cached| {
            !cached.highlight_requested
                && item_layout_key_matches(
                    &cached.key,
                    state,
                    item,
                    expanded,
                    clock_bucket,
                    model_names,
                    transcript,
                    fold_key(item),
                )
        });
        if let Some(cached) = reusable {
            cache.items.push(cached);
        } else {
            let item_key = item_layout_key(
                state,
                item,
                expanded,
                clock_bucket,
                model_names,
                transcript,
                fold_key(item),
            );
            let mut assistant_child_lines = Vec::new();
            let mut deferred = Vec::new();
            let mut context = TranscriptRenderContext {
                now,
                expanded,
                width,
                compact,
                theme,
                highlighter,
                minimum_event_level,
                folds: &folds,
                work_rows: &work_rows,
                clock_bucket,
                compaction_waits: compaction_waits(state),
                model_names,
                machines: &machines,
                assistant_part_cache: &mut cache.assistant_parts,
                assistant_part_layout_passes: &mut cache.assistant_part_layout_passes,
                tool_cache: &mut cache.tool_rows,
                assistant_child_lines: &mut assistant_child_lines,
                defer_highlights: true,
                deferred_highlights: &mut deferred,
                figure_links: FigureLinks {
                    page_url,
                    session: Some(session_id),
                },
            };
            // Unchanged parts and tool rows come back from their caches by
            // reference, so this re-renders only what changed.
            let layout = chunked_item_layout(state, item, &mut context);
            let cached = CachedItemLayout {
                key: item_key,
                highlight_requested: false,
                deferred,
                layout,
                child_lines: assistant_child_lines,
            };
            cache.items.push(cached);
            #[cfg(test)]
            {
                cache.item_layout_passes = cache.item_layout_passes.wrapping_add(1);
            }
        }
        let cached = cache.items.last().expect("item pushed");
        append_chunked_item(&mut cache.layout, &cached.layout);
        #[cfg(test)]
        {
            cache.item_assembly_passes = cache.item_assembly_passes.wrapping_add(1);
        }
    }
    if !previous.is_empty() {
        // Rows are gone, such as the oldest ones of a session watched for
        // long: what is cached of their parts and calls goes with them.
        let parts = state
            .transcript
            .iter()
            .filter_map(|item| match item {
                TranscriptItem::Assistant { children, .. } => Some(children),
                _ => None,
            })
            .flatten()
            .map(AssistantChild::id)
            .collect::<HashSet<_>>();
        cache.assistant_parts.retain(|id, _| parts.contains(id));
        cache.tool_rows.retain(|id, _| match id {
            BlockId::Tool(call) => state.tools.contains_key(call),
            BlockId::CommittedTool { turn_seq, .. } => state.turn_items.contains_key(turn_seq),
            _ => false,
        });
    }
    cache.items.truncate(state.transcript.len());
    cache.item_offsets.truncate(state.transcript.len());
    cache.revision = next_layout_revision();
    false
}

/// A fresh layout revision, unique across every [`LayoutCache`], so a view
/// derived from one cache never mistakes another (parked) cache's layout
/// for the one it was built from.
fn next_layout_revision() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// How long a terminal resize burst must pause before the transcript is
/// laid out at the width it reached.
pub(super) const RESIZE_SETTLE: Duration = Duration::from_millis(120);

/// A drag-resize sends a burst of resize events, and a width change lays
/// the whole transcript out again (about 5 ms per thousand rows). The first
/// resize of a burst lays out at once; the ones after it keep the layout
/// they found, clipped or narrower than the pane, until the burst pauses
/// for [`RESIZE_SETTLE`], and then the final width is laid out once.
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::ui) struct ResizeSettle {
    /// The last resize event.
    last: Option<std::time::Instant>,
    /// Whether the burst's later resizes wait to lay out.
    holding: bool,
}

impl ResizeSettle {
    /// A terminal resize event at `now`.
    pub(in crate::ui) fn resized(&mut self, now: std::time::Instant) {
        self.holding = self
            .last
            .is_some_and(|last| now.saturating_duration_since(last) < RESIZE_SETTLE);
        self.last = Some(now);
    }

    /// The width to lay the transcript out at, at `now`, when the pane
    /// wants `wanted` and the layout has `laid_out`.
    pub(in crate::ui) fn width(
        &mut self,
        wanted: u16,
        laid_out: Option<u16>,
        now: std::time::Instant,
    ) -> u16 {
        if self.holding && self.settles_in(now).is_none() {
            self.holding = false;
        }
        match laid_out {
            Some(laid_out) if self.holding => laid_out,
            _ => wanted,
        }
    }

    /// How long until a held burst settles; `None` when none is held.
    pub(in crate::ui) fn settles_in(&self, now: std::time::Instant) -> Option<Duration> {
        let last = self.last.filter(|_| self.holding)?;
        RESIZE_SETTLE
            .checked_sub(now.saturating_duration_since(last))
            .filter(|left| !left.is_zero())
    }
}

/// Layout caches kept for recently viewed sessions besides the current one...
const PARKED_LAYOUT_CACHES: usize = 4;

/// ...holding at most this many rows together: a parked row costs a few
/// hundred bytes, and laying out a session again costs about 5 ms per
/// thousand rows.
const PARKED_LAYOUT_LINES: usize = 40_000;

/// Descendant rows spliced into a rendered transcript, kept apart from the
/// transcript's own lines: the view reads through both, so no frame copies
/// the transcript to show a handful of rows.
#[derive(Clone, Debug, Default)]
pub(super) struct SplicedRows {
    /// Every inserted row, in order.
    rows: Vec<Line<'static>>,
    /// Per splice point, ascending: its original-line position and the
    /// number of rows inserted there.
    pub(super) shifts: Vec<(usize, usize)>,
    /// Per splice point: the spliced-line index of its first row.
    starts: Vec<usize>,
    /// The inserted rows' own collapsible regions, in spliced coordinates.
    pub(super) regions: Vec<BlockRegion>,
}

impl SplicedRows {
    fn is_empty(&self) -> bool {
        self.shifts.is_empty()
    }

    /// Spliced line count over `base_len` original lines.
    fn len(&self, base_len: usize) -> usize {
        base_len + self.rows.len()
    }

    /// Spliced line `index` over the original `base` lines.
    pub(super) fn line<'a, L: LineSource + ?Sized>(
        &'a self,
        base: &'a L,
        index: usize,
    ) -> Option<&'a Line<'static>> {
        let splice = self.starts.partition_point(|start| *start <= index);
        let Some(splice) = splice.checked_sub(1) else {
            return base.line_at(index);
        };
        let start = self.starts[splice];
        let (position, inserted) = self.shifts[splice];
        let inserted_before = start - position;
        if index < start + inserted {
            self.rows.get(inserted_before + index - start)
        } else {
            base.line_at(index - inserted_before - inserted)
        }
    }

    /// Shift one original line coordinate by the rows spliced in before it;
    /// see [`splice_shifted`].
    fn shift(&self, line: usize, inclusive: bool) -> usize {
        let splices = self
            .shifts
            .partition_point(|(position, _)| *position < line || (inclusive && *position == line));
        let Some(last) = splices.checked_sub(1) else {
            return line;
        };
        let (position, inserted) = self.shifts[last];
        line + (self.starts[last] - position) + inserted
    }

    fn shift_region(&self, mut region: BlockRegion) -> BlockRegion {
        let start = self.shift(region.start_line, true);
        region.end_line = self.shift(region.end_line, false).max(start);
        region.start_line = start;
        region
    }

    fn shift_user_region(&self, mut region: UserRegion) -> UserRegion {
        let start = self.shift(region.start_line, true);
        region.end_line = self.shift(region.end_line, false).max(start);
        region.start_line = start;
        region
    }

    /// Every spliced line, copied out.
    #[cfg(test)]
    pub(super) fn materialize<L: LineSource + ?Sized>(&self, base: &L) -> Vec<Line<'static>> {
        (0..self.len(base.line_count()))
            .filter_map(|index| self.line(base, index).cloned())
            .collect()
    }
}

/// The descendant splice over the cached layout, rebuilt only when the
/// layout, the descendant rows, or their presentation changed.
#[derive(Default)]
pub(in crate::ui) struct SpliceCache {
    key: Option<SpliceKey>,
    /// The aggregated descendant rows and the state they were read from.
    events_key: Option<u64>,
    events: Vec<DescendantEvent>,
    /// Each descendant row rendered apart from where it lands.
    row_layouts: EventRowLayouts,
    rows: SplicedRows,
    /// The layout's regions shifted into spliced coordinates, then the
    /// spliced rows' own.
    block_regions: Vec<BlockRegion>,
    user_regions: Vec<UserRegion>,
}

/// Descendant rows rendered apart from where they land, by owning session
/// and item, so a splice over a changed layout places rows again without
/// rendering them again.
pub(super) type EventRowLayouts = HashMap<(SessionId, u64), CachedEventRow>;

/// One descendant row's layout and everything it renders from.
pub(super) struct CachedEventRow {
    key: EventRowKey,
    text: String,
    layout: ItemLayout,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct EventRowKey {
    level: crate::state::EventLevel,
    repeat: u32,
    expanded: bool,
    width: u16,
    theme: ThemeKey,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SpliceKey {
    layout_revision: u64,
    events_key: u64,
    /// Expansion of each descendant row, in row order.
    expanded: Vec<bool>,
    width: u16,
    theme: ThemeKey,
    model_names: u64,
}

/// One descendant row's splice point in the unspliced layout, and the
/// assistant block it breaks, as (item index, child index), when the row
/// lands between two of that block's children.
type Placement<'a> = (usize, &'a DescendantEvent, Option<(usize, usize)>);

/// Shift one unspliced line coordinate by the rows spliced in before it. A
/// region start (`inclusive`) moves with rows inserted exactly at it; an
/// exclusive region end does not, so a region ending where rows are
/// inserted never grows over them.
fn splice_shifted(line: usize, splice_shifts: &[(usize, usize)], inclusive: bool) -> usize {
    splice_shifts
        .iter()
        .filter(|(position, _)| *position < line || (inclusive && *position == line))
        .map(|(_, inserted)| *inserted)
        .sum::<usize>()
        .saturating_add(line)
}

/// Map a spliced line back to the unspliced layout. A line inside spliced-in
/// rows maps to their splice point, with its depth into them.
fn unsplice_line(line: usize, splice_shifts: &[(usize, usize)]) -> (usize, Option<usize>) {
    let mut inserted_before = 0;
    for (position, inserted) in splice_shifts {
        let start = position + inserted_before;
        if line < start {
            break;
        }
        if line < start + inserted {
            return (*position, Some(line - start));
        }
        inserted_before += inserted;
    }
    (line - inserted_before, None)
}

/// The header that resumes an assistant block below descendant rows spliced
/// in before child `child`: the block's producer with the model in effect at
/// that point, exactly as a block split by an in-session row would read.
fn continuation_header(
    item: &TranscriptItem,
    child: usize,
    width: u16,
    theme: &Theme,
    model_names: &ModelDisplayNames,
) -> Vec<Line<'static>> {
    let TranscriptItem::Assistant {
        attribution,
        children,
        ..
    } = item
    else {
        return Vec::new();
    };
    let resolved_model = children[..child.min(children.len())]
        .iter()
        .rev()
        .find_map(|child| match child {
            AssistantChild::Attribution { resolved_model } => Some(resolved_model),
            _ => None,
        })
        .unwrap_or(&attribution.resolved_model);
    let attribution = crate::state::FrozenAssistantAttribution {
        agent: attribution.agent.clone(),
        resolved_model: resolved_model.clone(),
        // A model change within a reply; an ACP agent's model is one model.
        acp_model: None,
    };
    assistant_header(attribution.header(model_names).as_str(), width, theme)
}

impl App {
    /// The transient notice rows rendered after the transcript (transient
    /// notices and goal notices), exactly as [`Self::render_conversation`]
    /// appends them. Descendant warnings and errors are spliced into the
    /// transcript body instead; see [`Self::spliced_conversation_rows`].
    /// Selection extraction consumes the same chain so copied text matches
    /// what is on screen.
    pub(super) fn notice_lines(&self, width: u16) -> Vec<Line<'static>> {
        self.notice_lines_with_spots(width).0
    }

    /// The rows after the transcript: the viewed conversation's pending
    /// messages, then the notices; and where the pending messages'
    /// actions sit among them.
    fn notice_lines_with_spots(
        &self,
        width: u16,
    ) -> (Vec<Line<'static>>, Vec<crate::ui::app::OutgoingSpot>) {
        let mut notice_lines = Vec::new();
        let mut spots = Vec::new();
        self.outgoing_lines(width, &mut notice_lines, &mut spots);
        let mut first_notice = true;
        let goal_notices = self
            .viewed_session()
            .and_then(|session_id| self.goal_notices.get(&session_id));
        for notice in self
            .transient_notices
            .iter()
            .chain(goal_notices.into_iter().flatten())
        {
            // Multiline notices (e.g. /help) keep their structure: the
            // NOTICE badge leads, continuation lines align beneath it.
            let lines = notice
                .lines()
                .enumerate()
                .map(|(index, line)| {
                    if index == 0 {
                        Line::from(format!("NOTICE: {line}"))
                    } else {
                        Line::from(format!("        {line}"))
                    }
                })
                .collect::<Vec<_>>();
            if first_notice && !notice_lines.is_empty() {
                notice_lines.push(Line::default());
            }
            first_notice = false;
            notice_lines.extend(role_block(Role::Internal, lines, width, &self.theme));
        }
        (notice_lines, spots)
    }

    /// Descendant warning and error rows for the viewed session, at or
    /// above the event-level filter.
    fn viewed_descendant_events(&self) -> Vec<DescendantEvent> {
        self.viewed_session()
            .map(|selected| self.descendant_events(selected, self.tui_config.minimum_event_level))
            .unwrap_or_default()
    }

    /// The viewed session's descendant rows spliced into `layout_lines`; see
    /// [`Self::splice_descendant_events`]. `None` when there is nothing to
    /// splice.
    fn spliced_conversation_rows(
        &self,
        width: u16,
        layout_lines: &(impl LineSource + ?Sized),
        events: &[DescendantEvent],
        row_layouts: &mut EventRowLayouts,
    ) -> Option<SplicedRows> {
        let state = self
            .selected
            .and_then(|session_id| self.store.sessions.get(&session_id))
            .filter(|_| !events.is_empty())?;
        Some(Self::splice_descendant_events(
            layout_lines,
            &self.layout_cache.items,
            &self.layout_cache.item_offsets,
            state,
            events,
            self.selected
                .and_then(|session_id| self.expanded_blocks.get(&session_id)),
            width,
            &self.theme,
            self.runtime.model_names(),
            row_layouts,
        ))
    }

    /// Refresh the cached descendant rows when any descendant projection,
    /// its label, or the filter changed since they were aggregated.
    fn refresh_descendant_events(&self, cache: &mut SpliceCache) {
        let key = self
            .viewed_session()
            .map(|viewed| self.descendant_events_key(viewed, self.tui_config.minimum_event_level));
        if cache.events_key == key && key.is_some() {
            return;
        }
        cache.events = self.viewed_descendant_events();
        cache.events_key = key;
    }

    /// Bring `cache` up to date for this frame's layout. `base` is the
    /// layout being drawn; only the cached transcript layout (`cacheable`)
    /// is worth keeping a splice for.
    fn refresh_splice(
        &self,
        cache: &mut SpliceCache,
        base: &ChunkedLayout,
        cacheable: bool,
        width: u16,
    ) {
        self.refresh_descendant_events(cache);
        let expanded = self
            .selected
            .and_then(|session_id| self.expanded_blocks.get(&session_id));
        let key = cache.events_key.map(|events_key| SpliceKey {
            layout_revision: self.layout_cache.revision,
            events_key,
            expanded: cache
                .events
                .iter()
                .map(|row| {
                    expanded.is_some_and(|blocks| {
                        blocks.contains(&BlockId::DescendantEvent {
                            session: row.session,
                            item: row.item,
                        })
                    })
                })
                .collect(),
            width,
            theme: self.theme.key(),
            model_names: self.runtime.model_names().revision(),
        });
        if cacheable && key.is_some() && cache.key == key {
            return;
        }
        cache.key = key.filter(|_| cacheable);
        cache.rows = self
            .spliced_conversation_rows(width, &base.lines, &cache.events, &mut cache.row_layouts)
            .unwrap_or_default();
        if cache.row_layouts.len() > cache.events.len() {
            let shown = cache
                .events
                .iter()
                .map(|row| (row.session, row.item))
                .collect::<HashSet<_>>();
            cache.row_layouts.retain(|row, _| shown.contains(row));
        }
        cache.block_regions.clear();
        cache.user_regions.clear();
        if !cache.rows.is_empty() {
            cache.block_regions.extend(
                base.regions
                    .iter()
                    .map(|region| cache.rows.shift_region(*region))
                    .chain(cache.rows.regions.iter().copied()),
            );
            cache.user_regions.extend(
                base.user_regions
                    .iter()
                    .map(|region| cache.rows.shift_user_region(*region)),
            );
        }
    }

    /// Splice aggregated descendant warning and error blocks into a rendered
    /// transcript at their chronological position.
    ///
    /// The viewed transcript is a sequence of timed segments in render
    /// order: each item at its durable insertion time, except that an
    /// assistant block contributes one segment per child at the child's own
    /// time (one run's turns and tool calls share a block, so the block's
    /// start time alone would push a row that happened mid-run below
    /// everything the run did afterwards). Each row lands just before the
    /// first segment that happened after it, so nothing rendered above a row
    /// happened later than the row; rows newer than every segment (or when
    /// nothing is timed) land at the bottom.
    ///
    /// Before an item, a row takes that item's separator slot. Between two
    /// children of an assistant block, it breaks the block: the rows render
    /// below the earlier children and a continuation header resumes the
    /// block, as an in-session row splitting a block would.
    ///
    /// `item_offsets` holds one [`ItemAssemblyOffset`] per transcript item
    /// and `items` the cached layouts they were assembled from. One pass
    /// walks the segments against the time-ordered rows.
    ///
    /// Returns the spliced lines plus, for each splice point, the
    /// original-line position and the number of lines inserted there, so
    /// callers can shift scroll anchors and hit regions that address the
    /// unspliced layout.
    // Each input is independent render state (layout, projection, rows,
    // width, theme, display names); bundling them would only add a type.
    #[allow(clippy::too_many_arguments)]
    fn splice_descendant_events(
        lines: &(impl LineSource + ?Sized),
        items: &[CachedItemLayout],
        item_offsets: &[ItemAssemblyOffset],
        state: &SessionState,
        events: &[DescendantEvent],
        expanded: Option<&HashSet<BlockId>>,
        width: u16,
        theme: &Theme,
        model_names: &ModelDisplayNames,
        row_layouts: &mut EventRowLayouts,
    ) -> SplicedRows {
        let mut placements: Vec<Placement<'_>> = Vec::with_capacity(events.len());
        let mut next = 0;
        for (index, item) in state.transcript.iter().enumerate() {
            if next == events.len() {
                break;
            }
            let Some(offset) = item_offsets.get(index) else {
                break;
            };
            let item_end = item_offsets
                .get(index + 1)
                .map_or(lines.line_count(), |next| next.lines);
            let child_segments = match (item, items.get(index)) {
                (
                    TranscriptItem::Assistant {
                        children,
                        child_times,
                        ..
                    },
                    Some(cached),
                ) if !children.is_empty()
                    && child_times.len() == children.len()
                    && cached.child_lines.len() == children.len()
                    && cached.key.id == item.id()
                    && cached.key.version == item.version() =>
                {
                    Some((
                        child_times,
                        &cached.child_lines,
                        item_end.saturating_sub(cached.layout.lines.line_count()),
                    ))
                }
                _ => None,
            };
            if let Some((child_times, child_lines, body_start)) = child_segments {
                for (child, time) in child_times.iter().enumerate() {
                    while next < events.len() && events[next].time < *time {
                        let placement = if child == 0 {
                            (offset.lines, &events[next], None)
                        } else {
                            (
                                body_start + child_lines[child],
                                &events[next],
                                Some((index, child)),
                            )
                        };
                        placements.push(placement);
                        next += 1;
                    }
                }
            } else if let Some(time) = state.item_time(item.id()) {
                while next < events.len() && events[next].time < time {
                    placements.push((offset.lines, &events[next], None));
                    next += 1;
                }
            }
        }
        placements.extend(
            events[next..]
                .iter()
                .map(|event| (lines.line_count(), event, None)),
        );
        // Positions already ascend with segment order; the stable sort only
        // guards stale cached offsets.
        placements.sort_by_key(|(position, _, _)| *position);

        let mut spliced = SplicedRows::default();
        let mut placements = placements.into_iter().peekable();
        while let Some((position, event, resume)) = placements.next() {
            let position = position.min(lines.line_count());
            let before = spliced.rows.len();
            let mut resume = resume;
            let mut event = Some(event);
            while let Some(row) = event.take() {
                // The line above: this splice's previous row, else the
                // transcript line before the splice point.
                let above = if spliced.rows.len() > before {
                    spliced.rows.last()
                } else {
                    position.checked_sub(1).and_then(|line| lines.line_at(line))
                };
                let needs_separator = above.is_some_and(|line| {
                    line.spans
                        .iter()
                        .any(|span| !span.content.trim().is_empty())
                });
                if needs_separator {
                    spliced.rows.push(Line::default());
                }
                let block_id = BlockId::DescendantEvent {
                    session: row.session,
                    item: row.item,
                };
                let key = EventRowKey {
                    level: row.level,
                    repeat: row.repeat,
                    expanded: expanded.is_some_and(|blocks| blocks.contains(&block_id)),
                    width,
                    theme: theme.key(),
                };
                let cached = match row_layouts.entry((row.session, row.item)) {
                    std::collections::hash_map::Entry::Occupied(entry)
                        if entry.get().key == key && entry.get().text == row.text =>
                    {
                        entry.into_mut()
                    }
                    entry => entry
                        .insert_entry(CachedEventRow {
                            key,
                            text: row.text.clone(),
                            layout: event_row_layout(
                                block_id, row.level, &row.text, row.repeat, expanded, width, theme,
                            ),
                        })
                        .into_mut(),
                };
                let row_layout = &cached.layout;
                let row_start = position + spliced.rows.len();
                spliced
                    .regions
                    .extend(row_layout.regions.iter().map(|region| BlockRegion {
                        start_line: row_start + region.start_line,
                        end_line: row_start + region.end_line,
                        ..*region
                    }));
                spliced.rows.extend(row_layout.lines.iter().cloned());
                if let Some((_, row, row_resume)) =
                    placements.next_if(|(next, _, _)| (*next).min(lines.line_count()) == position)
                {
                    resume = resume.or(row_resume);
                    event = Some(row);
                }
            }
            if let Some((item, child)) = resume
                && let Some(item) = state.transcript.get(item)
            {
                spliced.rows.push(Line::default());
                spliced
                    .rows
                    .extend(continuation_header(item, child, width, theme, model_names));
            }
            let inserted = spliced.rows.len() - before;
            if inserted > 0 {
                spliced.shifts.push((position, inserted));
                spliced.starts.push(position + before);
            }
        }
        spliced
    }

    /// What the pane shows while it has no transcript: a new session's
    /// draft or an empty session is fresh, a session whose history is on
    /// its way is loading, and nothing open is the start screen.
    pub(in crate::ui) fn empty_conversation(&self) -> EmptyConversation {
        if self.new_session_draft.is_some() {
            return EmptyConversation::Fresh;
        }
        let Some(viewed) = self.viewed_session() else {
            return EmptyConversation::NoSession;
        };
        let state = self.store.sessions.get(&viewed);
        let shown = state.is_some_and(|state| {
            !state.transcript.is_empty()
                || cookie_agent_client_state::rows::run_system_prompt(state).is_some()
        });
        match self.store.session_loading(viewed) {
            Some(loading) if !shown => EmptyConversation::Loading(loading, self.clock_bucket()),
            _ if state.is_some() => EmptyConversation::Fresh,
            _ => EmptyConversation::NoSession,
        }
    }

    /// Walk the same logical lines for find and copy without duplicating
    /// the cached transcript's strings and spans.
    pub(super) fn visit_conversation_lines(
        &self,
        width: u16,
        mut visit: impl FnMut(usize, &Line<'static>),
    ) {
        // A new-session draft shows the fresh session it will create, not the
        // conversation still selected behind it.
        let viewed = self.viewed_session();
        let session_present = self.new_session_draft.is_some()
            || viewed.is_some_and(|session_id| self.store.sessions.contains_key(&session_id));
        let transcript_empty = viewed
            .and_then(|session_id| self.store.sessions.get(&session_id))
            .is_none_or(|state| {
                state.transcript.is_empty()
                    && cookie_agent_client_state::rows::run_system_prompt(state).is_none()
            });
        let descendant_events = self.viewed_descendant_events();
        let empty;
        let base: &dyn LineSource = if session_present && !transcript_empty {
            &self.layout_cache.layout.lines
        } else {
            empty = empty_conversation_lines(self.empty_conversation(), width, &self.theme);
            &empty
        };
        let spliced = self
            .spliced_conversation_rows(width, base, &descendant_events, &mut EventRowLayouts::new())
            .unwrap_or_default();
        let len = spliced.len(base.line_count());
        for index in 0..len {
            if let Some(line) = spliced.line(base, index) {
                visit(index, line);
            }
        }
        let mut notices = self.notice_lines(width);
        if len > 0 && !notices.is_empty() {
            notices.insert(0, Line::default());
        }
        for (index, line) in notices.iter().enumerate() {
            visit(len + index, line);
        }
    }

    /// The currently selected text, mapped from content coordinates back to
    /// real text: chrome (gutters, bands, box-drawing headers) is stripped,
    /// code copies raw, and the composer leg slices the draft buffer.
    pub(super) fn selected_text(&self) -> Option<String> {
        let selection = self.selection?;
        Some(match selection {
            TextSelection::Conversation { .. } => {
                let (start, end) = selection.ordered();
                let width = self
                    .hit_map
                    .conversation
                    .map_or(0, |viewport| viewport.width);
                let mut lines = Vec::new();
                self.visit_conversation_lines(width, |index, line| {
                    if (start.0..=end.0).contains(&index) {
                        lines.push(line.clone());
                    }
                });
                extract_selection(&lines, (0, start.1), (end.0 - start.0, end.1), &self.theme)
            }
            TextSelection::Composer { .. } => {
                let (start, end) = selection.byte_range();
                self.input
                    .as_str()
                    .get(start..end)
                    .unwrap_or_default()
                    .to_owned()
            }
        })
    }

    pub(super) fn render_conversation(&mut self, frame: &mut ratatui::Frame, area: Rect) {
        // The two rightmost inner columns always belong to the scrollbar: a
        // blank margin and the track. Content layout, block hit regions and
        // highlight rects are built at that reduced width and never extend
        // into it, so the track can be grabbed without hitting blocks — and
        // because the reservation is constant, the wrap width (a
        // `LayoutCacheKey` input) never flips when content starts or stops
        // overflowing.
        let pane_width = pane_text_width(area.width);
        // A new-session draft shows the fresh session it will create, not the
        // conversation still selected behind it.
        let viewed = self.viewed_session();
        // Within a resize burst the transcript keeps the width it was laid
        // out at; the pane, its notices, and its scrollbar take the new one.
        let width = self.resize_settle.width(
            pane_width,
            viewed
                .and_then(|viewed| self.layout_cache.key.filter(|key| key.session_id == viewed))
                .map(|key| key.width),
            std::time::Instant::now(),
        );
        let empty_layout = ChunkedLayout::from(TranscriptLayout {
            lines: empty_conversation_lines(self.empty_conversation(), pane_width, &self.theme),
            regions: Vec::new(),
            user_regions: Vec::new(),
        });
        let clock_bucket = self.clock_bucket();
        let draft_agent = self.draft.as_ref().map(|draft| draft.agent.clone());
        let anchor_key = self.layout_cache.key;
        // The offset addresses the last drawn (spliced) lines; the anchor
        // addresses the cached layout, so map the offset back first.
        let (unspliced_offset, spliced_depth) = unsplice_line(
            self.conversation_scroll.offset,
            &self.conversation_splice_shifts,
        );
        let anchor = (!self.conversation_scroll.following)
            .then(|| {
                self.layout_cache
                    .scroll_anchor(unspliced_offset, usize::from(area.height))
            })
            .flatten();
        let mut layout_changed = false;
        let mut cached_layout = false;
        if let Some(session_id) = viewed {
            self.select_layout_cache(session_id);
        }
        if let Some((changed, cached)) =
            self.ensure_viewed_layout(viewed, width, clock_bucket, draft_agent.as_ref())
        {
            layout_changed = changed;
            cached_layout = cached;
        }
        let layout = if cached_layout {
            &self.layout_cache.layout
        } else {
            &empty_layout
        };
        // Descendant rows read through to the layout instead of copying it;
        // the splice itself is rebuilt only when its inputs change.
        let mut splice = std::mem::take(&mut self.splice_cache);
        self.refresh_splice(&mut splice, layout, cached_layout, width);
        let (mut notice_lines, outgoing_spots) = self.notice_lines_with_spots(pane_width);
        // Notices follow the same rhythm as transcript items: one blank row
        // between real content and the first notice block.
        let notice_gap = usize::from(!layout.lines.is_empty() && !notice_lines.is_empty());
        if notice_gap == 1 {
            notice_lines.insert(0, Line::default());
        }
        let spliced = &splice.rows;
        let splice_shifts = spliced.shifts.as_slice();
        let layout_len = spliced.len(layout.lines.len());
        let viewport = Rect::new(
            area.x.saturating_add(1),
            area.y.saturating_add(1),
            pane_width,
            area.height.saturating_sub(2),
        );
        let scrollbar_track = pane_scrollbar_track(area, viewport);
        let content_height = layout_len + notice_lines.len();
        if layout_changed
            && anchor_key == self.layout_cache.key
            && let Some((point, row_offset)) = anchor
            && let Some(line) = self.layout_cache.anchor_line(point)
        {
            // `line` addresses the unspliced layout; rows spliced in above
            // the anchored row shift it down by their count. A view resting
            // inside spliced rows keeps its depth into them.
            let line = line.saturating_add(row_offset);
            self.conversation_scroll.offset = match spliced_depth {
                Some(depth) => splice_shifted(line, splice_shifts, false).saturating_add(depth),
                None => splice_shifted(line, splice_shifts, true),
            };
        }
        if cached_layout && let Some(parked) = self.pending_scroll_restore.take() {
            // Back in a session the user left scrolled up: the row they
            // read is where it was, unless it is gone, then the tail.
            if let Some(line) = self.layout_cache.anchor_line(parked.anchor) {
                let line = line.saturating_add(parked.row_offset);
                self.conversation_scroll.offset = splice_shifted(line, splice_shifts, true);
                self.conversation_scroll.following = false;
                self.conversation_scroll.moved = true;
            }
        }
        self.conversation_splice_shifts.clear();
        self.conversation_splice_shifts
            .extend_from_slice(splice_shifts);
        let user_moved = self.conversation_scroll.moved;
        self.conversation_scroll
            .clamp(content_height, viewport.height);
        self.conversation_scroll.track_below(
            content_height.saturating_sub(
                self.conversation_scroll
                    .offset
                    .saturating_add(usize::from(viewport.height)),
            ),
            width,
            user_moved,
        );
        // Code rendered plain while out of view is highlighted as it comes
        // within a viewport of the visible rows, before this frame draws
        // it. Highlighting moves no row, so the scroll position holds.
        let (visible, _) = unsplice_line(
            self.conversation_scroll.offset,
            &self.conversation_splice_shifts,
        );
        let height = usize::from(viewport.height.max(1));
        if cached_layout
            && self
                .layout_cache
                .request_highlights(visible.saturating_sub(height)..visible + 2 * height)
        {
            self.ensure_viewed_layout(viewed, width, clock_bucket, draft_agent.as_ref());
            self.refresh_splice(&mut splice, &self.layout_cache.layout, true, width);
        }
        let layout = if cached_layout {
            &self.layout_cache.layout
        } else {
            &empty_layout
        };
        let spliced = &splice.rows;
        let line_at = |index: usize| spliced.line(&layout.lines, index);
        let layout_len = spliced.len(layout.lines.len());
        let content_height = layout_len + notice_lines.len();
        self.hit_map.conversation = Some(viewport);
        self.hit_map.scrollbar = (scrollbar_track.width > 0).then_some(scrollbar_track);
        self.hit_map.blocks.clear();
        self.hit_map.outgoing.clear();
        let (block_regions, user_regions) = if spliced.is_empty() {
            (&layout.regions, &layout.user_regions)
        } else {
            (&splice.block_regions, &splice.user_regions)
        };
        // A row a click asked to see, once laid out: a call in the fold a
        // work row's media line opened.
        if let Some(id) = self.reveal_block.take()
            && let Some(region) = block_regions.iter().find(|region| region.id == id)
        {
            self.conversation_scroll.reveal(*region, viewport.height);
            self.conversation_scroll
                .clamp(content_height, viewport.height);
        }
        let tools = viewed
            .and_then(|session_id| self.store.sessions.get(&session_id))
            .map(|state| &state.tools);
        let homes = &self.runtime_homes;
        self.hit_map.blocks.extend(
            block_regions
                .iter()
                .filter(|region| region.id.span_row().is_none())
                .filter_map(|region| {
                    let mut hit =
                        block_hit_at(*region, line_at, viewport, self.conversation_scroll.offset)?;
                    // The file a file tool's title row names opens `/files`
                    // at it.
                    if hit.link_rect.is_none()
                        && let BlockId::Tool(call_id) = &region.id
                        && let Some(tool) = tools.and_then(|tools| tools.get(call_id))
                    {
                        hit.link_rect = file_link_rect(
                            tool,
                            homes,
                            *region,
                            line_at,
                            viewport,
                            self.conversation_scroll.offset,
                        );
                    }
                    Some(hit)
                }),
        );
        self.history_in_view = viewed.and_then(|session_id| {
            self.hit_map.blocks.iter().find_map(|hit| match hit.id {
                BlockId::History(before) => Some((session_id, before)),
                _ => None,
            })
        });
        let open_work = work_spans(block_regions);
        self.hit_map.user_messages.clear();
        self.hit_map
            .user_messages
            .extend(user_regions.iter().filter_map(|region| {
                user_message_hit(*region, line_at, viewport, self.conversation_scroll.offset)
            }));
        self.hit_map.links = link_hits(
            line_at,
            layout_len,
            viewport,
            self.conversation_scroll.offset,
        );
        let filter = self.tui_config.minimum_event_level.name();
        // No frame: the pane's top row is its header, the session's title
        // on the left and on the right the events filter, behind a loud
        // note while the viewport no longer follows live output with the
        // truthful way back. The other edges are blank margin, so every
        // geometry below keeps its place.
        let title = if self.new_session_draft.is_some() {
            "New session".to_owned()
        } else {
            viewed
                .map(|session_id| self.current_session_title(session_id))
                .filter(|title| !title.is_empty())
                .unwrap_or_else(|| "cookie".to_owned())
        };
        let mut right = Vec::new();
        if !self.conversation_scroll.following {
            // The compact profile keeps the title in view with the short
            // form.
            right.push(Span::styled(
                if self.ux.compact {
                    "↑ ^End"
                } else {
                    "↑ scrolled · ctrl+end: bottom"
                },
                self.theme.warning(),
            ));
            right.push(Span::raw("   "));
        }
        // The diagnostic filter shows only once it is not the default, in
        // the warning colour: events are hidden or shown that otherwise
        // would not be. `/events` changes it either way.
        let filter_span = (self.tui_config.minimum_event_level
            != crate::state::EventLevel::DEFAULT_MINIMUM)
            .then(|| {
                right.push(Span::styled(
                    format!("events ≥ {filter}"),
                    self.theme.warning().add_modifier(Modifier::UNDERLINED),
                ));
                right.len() - 1
            });
        if filter_span.is_none() && right.last().is_some_and(|span| span.content == "   ") {
            right.pop();
        }
        let header = Rect::new(
            area.x.saturating_add(1),
            area.y,
            area.width.saturating_sub(2),
            u16::from(area.height > 0),
        );
        let right_width = right
            .iter()
            .map(|span| UnicodeWidthStr::width(span.content.as_ref()))
            .sum::<usize>()
            .min(usize::from(header.width)) as u16;
        let right_x = header
            .x
            .saturating_add(header.width)
            .saturating_sub(right_width.saturating_add(crate::ui::PANEL_TITLE_PAD));
        self.hit_map.event_level_filter = {
            let mut column = right_x;
            right.iter().enumerate().find_map(|(index, span)| {
                let width =
                    UnicodeWidthStr::width(span.content.as_ref()).min(usize::from(u16::MAX)) as u16;
                let hit = (Some(index) == filter_span).then(|| {
                    let visible = header
                        .x
                        .saturating_add(header.width)
                        .saturating_sub(column)
                        .min(width);
                    (visible > 0).then(|| Rect::new(column, header.y, visible, 1))
                });
                column = column.saturating_add(width);
                hit.flatten()
            })
        };
        if header.height > 0 {
            let left_room =
                right_x.saturating_sub(header.x.saturating_add(crate::ui::PANEL_TITLE_PAD));
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled("◆ ", self.theme.accent()),
                    Span::styled(title, self.theme.heading()),
                ])),
                Rect::new(
                    header.x.saturating_add(crate::ui::PANEL_TITLE_PAD),
                    header.y,
                    left_room.saturating_sub(1),
                    1,
                ),
            );
            frame.render_widget(
                Paragraph::new(Line::from(right)),
                Rect::new(right_x, header.y, right_width, 1),
            );
        }
        // Rendering borrowed Lines avoids viewport clones. Line::style paints
        // the full row, so future background or REVERSED line styles must be
        // reviewed as row-wide rather than span-local styling.
        for row in 0..viewport.height {
            let index = self.conversation_scroll.offset + usize::from(row);
            let line = if index < layout_len {
                line_at(index)
            } else {
                notice_lines.get(index - layout_len)
            };
            let Some(line) = line else {
                break;
            };
            frame.render_widget(
                line,
                Rect::new(viewport.x, viewport.y + row, viewport.width, 1),
            );
        }
        // The pending messages' actions, where this frame drew them.
        for spot in &outgoing_spots {
            let content_row = layout_len + notice_gap + spot.line;
            let Some(row) = content_row
                .checked_sub(self.conversation_scroll.offset)
                .filter(|row| *row < usize::from(viewport.height))
                .and_then(|row| u16::try_from(row).ok())
            else {
                continue;
            };
            let width = spot.width.min(viewport.width.saturating_sub(spot.x));
            if width == 0 {
                continue;
            }
            self.hit_map.outgoing.push(crate::ui::app::OutgoingHit {
                rect: Rect::new(viewport.x + spot.x, viewport.y + row, width, 1),
                index: spot.index,
                action: spot.action,
            });
        }
        self.pinned_work = None;
        for band in &open_work {
            if let Some(pinned) = paint_open_work(
                frame,
                band,
                viewport,
                self.conversation_scroll.offset,
                &self.theme,
                &mut self.hit_map.blocks,
                line_at,
            ) {
                self.pinned_work = Some(pinned);
            }
        }
        // Output that arrived below a scrolled-up view: a marker on the
        // pane's blank bottom edge, which a click follows to the tail.
        if self.conversation_scroll.new_below && !self.conversation_scroll.following {
            const MARKER: &str = "↓ new output";
            let marker_width = UnicodeWidthStr::width(MARKER) as u16;
            let bottom = viewport.bottom();
            if bottom < area.bottom() && viewport.width >= marker_width {
                let rect = Rect::new(
                    viewport
                        .x
                        .saturating_add((viewport.width - marker_width) / 2),
                    bottom,
                    marker_width,
                    1,
                );
                frame.render_widget(
                    Paragraph::new(Span::styled(MARKER, self.theme.warning())),
                    rect,
                );
                self.hit_map.new_output = Some(rect);
            }
        }
        // The reservation always exists; the thumb only does. A pane too tight
        // for the track, or content that fits the viewport, keeps its reserved
        // columns blank.
        self.scrollbar_geometry = (scrollbar_track.width > 0)
            .then(|| {
                ScrollbarGeometry::resolve(scrollbar_track, content_height)
                    .map(|geometry| geometry.with_thumb(self.conversation_scroll.offset))
            })
            .flatten();
        if let Some(geometry) = self.scrollbar_geometry {
            render_scrollbar_track(frame, geometry, &self.theme);
        }
        self.splice_cache = splice;
    }

    /// Lay out the viewed session in its layout cache: whether the layout
    /// changed, and whether it shows the cached layout rather than the
    /// empty-session guidance. `None` without a viewed session.
    fn ensure_viewed_layout(
        &mut self,
        viewed: Option<SessionId>,
        width: u16,
        clock_bucket: u8,
        draft_agent: Option<&AgentId>,
    ) -> Option<(bool, bool)> {
        let (session_id, state) = viewed.and_then(|session_id| {
            self.store
                .sessions
                .get(&session_id)
                .map(|state| (session_id, state))
        })?;
        let view = TranscriptView {
            minimum_event_level: self.tui_config.minimum_event_level,
            transcript: self.tui_config.transcript,
            now: self.transcript_now(),
            machines: self.runtime_machines.as_ref(),
            compact: self.ux.compact,
        };
        let changed = !ensure_cached_transcript_layout_in(
            &mut self.layout_cache,
            session_id,
            state,
            draft_agent,
            self.expanded_blocks.get(&session_id),
            width,
            &self.theme,
            self.highlighter.as_ref(),
            view,
            clock_bucket,
            self.runtime.model_names(),
            self.page_url.as_deref(),
        );
        // A fresh session greets with guidance instead of a blank pane; a
        // filtered-down transcript (lines hidden by the event level) keeps
        // its own rows, empty-looking or not.
        Some((
            changed,
            !(state.transcript.is_empty()
                && cookie_agent_client_state::rows::run_system_prompt(state).is_none()),
        ))
    }

    /// Remembers where the viewed session's conversation is scrolled, as the
    /// user switches away from it. One following its tail remembers
    /// nothing, so it comes back at the tail.
    pub(in crate::ui) fn park_conversation_scroll(&mut self) {
        let Some(session_id) = self.layout_cache.key.map(|key| key.session_id) else {
            return;
        };
        if self.selected != Some(session_id) || self.new_session_draft.is_some() {
            return;
        }
        let height = self
            .hit_map
            .conversation
            .map_or(0, |viewport| usize::from(viewport.height));
        let (offset, _) = unsplice_line(
            self.conversation_scroll.offset,
            &self.conversation_splice_shifts,
        );
        let parked = (!self.conversation_scroll.following)
            .then(|| self.layout_cache.scroll_anchor(offset, height))
            .flatten()
            .map(|(anchor, row_offset)| ParkedScroll { anchor, row_offset });
        match parked {
            Some(parked) => {
                self.parked_scrolls.insert(session_id, parked);
            }
            None => {
                self.parked_scrolls.remove(&session_id);
            }
        }
    }

    /// Starts `session_id`'s view where the user left it, once it is laid
    /// out, or at its live tail.
    pub(in crate::ui) fn restore_conversation_scroll(&mut self, session_id: SessionId) {
        self.conversation_scroll = ConversationScroll::default();
        self.pending_scroll_restore = self.parked_scrolls.remove(&session_id);
    }

    /// Make `session_id`'s layout cache current, parking the current one,
    /// so switching between a few sessions does not lay each out afresh.
    fn select_layout_cache(&mut self, session_id: SessionId) {
        let current = self.layout_cache.key.map(|key| key.session_id);
        if current.is_none_or(|current| current == session_id) {
            return;
        }
        let parked = self
            .parked_layout_caches
            .iter()
            .position(|cache| cache.key.is_some_and(|key| key.session_id == session_id))
            .map(|index| self.parked_layout_caches.remove(index))
            .unwrap_or_default();
        let previous = std::mem::replace(&mut self.layout_cache, parked);
        self.parked_layout_caches.push(previous);
        for evicted in evict_parked_layouts(
            &mut self.parked_layout_caches,
            PARKED_LAYOUT_CACHES,
            PARKED_LAYOUT_LINES,
        ) {
            // Its markdown keeps rendered blocks only for this layout to
            // reuse; they would outlive it in the session for good.
            if let Some(state) = evicted
                .key
                .and_then(|key| self.store.sessions.get(&key.session_id))
            {
                release_rendered_markdown(state);
            }
        }
    }

    /// Opens the file whose line is the region `id` ([`opens_file`]) in the
    /// web page, as its `↗ open` does.
    pub(super) fn open_file(&mut self, id: BlockId) {
        use cookie_agent_protocol::{
            AttachmentOutcome, DisplayBlock, Open, PersistedFilePart, PersistedFileSource,
        };
        let (Some(session_id), Some(page)) = (self.selected, self.page_url.as_deref()) else {
            return;
        };
        let Some(state) = self.store.sessions.get(&session_id) else {
            return;
        };
        let stored = |file: &PersistedFilePart| match &file.source {
            PersistedFileSource::Artifact { sha256, .. } => Some((
                file.filename
                    .clone()
                    .unwrap_or_else(|| "the file".to_owned()),
                sha256.as_str().to_owned(),
            )),
            _ => None,
        };
        let artifact = |file: &cookie_agent_protocol::ArtifactRef| {
            (file.display_name().to_owned(), file.sha256.clone())
        };
        let file = match id {
            BlockId::AttachmentOpen(key) => {
                match state
                    .attachments
                    .get(&(key.model_turn_seq, key.content_index))
                    .and_then(|attachments| attachments.get(&key.ordinal))
                    .map(|attachment| &attachment.outcome)
                {
                    Some(AttachmentOutcome::Shown { asset }) => {
                        let link = cookie_agent_client_state::assets::asset_link(
                            page,
                            session_id,
                            &asset.handle,
                        );
                        let name = asset.handle.to_string();
                        self.open_in_browser(&name, &link);
                        return;
                    }
                    Some(AttachmentOutcome::Forwarded { forward, .. }) => {
                        let link = cookie_agent_client_state::assets::forward_link(
                            page,
                            session_id,
                            &forward.handle,
                        );
                        let name = forward.handle.clone();
                        self.open_in_browser(&name, &link);
                        return;
                    }
                    Some(AttachmentOutcome::Attached { file }) => stored(file),
                    _ => None,
                }
            }
            BlockId::UserFile { seq, index } => state
                .user_files
                .get(&seq)
                .and_then(|files| files.get(index as usize))
                .map(artifact),
            BlockId::ToolMedia { call_id, block } => state.tools.get(&call_id).and_then(|tool| {
                match tool.shown_display().get(block as usize) {
                    Some(Open::Known(DisplayBlock::Media { artifact: file, .. })) => {
                        Some(artifact(file))
                    }
                    _ => None,
                }
            }),
            BlockId::MediaFile {
                turn_seq,
                content_index,
            } => state.transcript.iter().find_map(|item| match item {
                TranscriptItem::Assistant { children, .. } => {
                    children.iter().find_map(|child| match child {
                        AssistantChild::MediaFile {
                            turn_seq: at,
                            content_index: index,
                            file,
                        } if *at == turn_seq && *index == content_index => stored(file),
                        _ => None,
                    })
                }
                _ => None,
            }),
            _ => None,
        };
        if let Some((name, sha256)) = file {
            let link =
                cookie_agent_client_state::assets::attachment_link(page, session_id, &sha256);
            self.open_in_browser(&name, &link);
        }
    }

    /// Opens what a name, or the `↗ open`, on a folded work row's media
    /// line `id` stands for: the file in the web page when the TUI knows
    /// the page, else the fold at the call that returned it.
    pub(super) fn open_seen(&mut self, id: BlockId) {
        let BlockId::SeenMedia {
            item, child, index, ..
        } = id
        else {
            return;
        };
        let Some(session_id) = self.selected else {
            return;
        };
        let Some(state) = self.store.sessions.get(&session_id) else {
            return;
        };
        let key = WorkKey { item, child };
        let Some(seen) = state
            .fold_plan()
            .work_row(state, key, jiff::Timestamp::now(), usize::MAX)
            .and_then(|row| row.summary.seen.into_iter().nth(index as usize))
        else {
            return;
        };
        if let Some(page) = self.page_url.as_deref() {
            let link = cookie_agent_client_state::assets::attachment_link(
                page,
                session_id,
                &seen.artifact.sha256,
            );
            let name = seen
                .name
                .clone()
                .unwrap_or_else(|| seen.artifact.display_name().to_owned());
            self.open_in_browser(&name, &link);
            return;
        }
        self.conversation_scroll.hold();
        self.expanded_blocks
            .entry(session_id)
            .or_default()
            .insert(BlockId::work(key));
        self.reveal_block = Some(BlockId::Tool(seen.call_id));
    }

    /// Opens `link`, which shows `name`, in the browser, saying so.
    pub(in crate::ui) fn open_in_browser(&mut self, name: &str, link: &str) {
        self.status = match crate::ui::open_link::open(link) {
            Ok(()) => format!("Opened {name} in the browser"),
            Err(error) => format!("The browser did not open ({error}): {link}"),
        };
    }

    pub(super) fn toggle_block(&mut self, block_id: BlockId) {
        let Some(session_id) = self.selected else {
            return;
        };
        match block_id {
            BlockId::AttachmentOpen(_) | BlockId::UserFile { .. } | BlockId::ToolMedia { .. } => {
                self.open_file(block_id);
                return;
            }
            BlockId::SeenMedia { .. } => {
                self.open_seen(block_id);
                return;
            }
            BlockId::ToolFull { call_id, block } => {
                self.toggle_full_content(session_id, call_id, block as usize);
                return;
            }
            BlockId::ToolCut(call_id) => {
                self.load_cut_result(session_id, call_id);
                return;
            }
            BlockId::History(before) => {
                self.load_history(session_id, before);
                return;
            }
            BlockId::ToolSession { session, .. } | BlockId::SenderSession { session, .. } => {
                self.watch_session(session);
                return;
            }
            BlockId::AttachmentAllow(key) | BlockId::AttachmentDeny(key) => {
                let allow = matches!(block_id, BlockId::AttachmentAllow(_));
                self.decide_attachment(session_id, key, allow);
                return;
            }
            BlockId::ToolMemory { call_id, block } => {
                let url = self
                    .store
                    .sessions
                    .get(&session_id)
                    .and_then(|state| state.tools.get(&call_id))
                    .and_then(|tool| match tool.shown_display().get(block as usize) {
                        Some(cookie_agent_protocol::Open::Known(
                            cookie_agent_protocol::DisplayBlock::Link { url, .. },
                        )) => Some(url.clone()),
                        _ => None,
                    });
                if let Some(url) = url {
                    self.open_memory_panel_at(url);
                }
                return;
            }
            BlockId::ReplyEnd(item_id) => {
                self.open_reply_menu(item_id);
                return;
            }
            BlockId::MemoryChange(seq) => {
                let url = self.store.sessions.get(&session_id).and_then(|state| {
                    state.transcript.iter().rev().find_map(|item| match item {
                        TranscriptItem::MemoryChange { seq: at, url, .. } if *at == seq => {
                            Some(url.clone())
                        }
                        _ => None,
                    })
                });
                if let Some(url) = url {
                    self.open_memory_panel_at(url);
                }
                return;
            }
            _ => {}
        }
        // An explicit layout change preserves what the user is reading. Only
        // output received while already following should advance to the tail.
        // Folding the work row pinned over the top brings the row back there,
        // with what follows the work under it.
        match self.pinned_work.take() {
            Some((pinned, line)) if pinned == block_id => self.conversation_scroll.scroll_to(line),
            _ => self.conversation_scroll.hold(),
        }
        let expanded = self.expanded_blocks.entry(session_id).or_default();
        if !expanded.insert(block_id) {
            expanded.remove(&block_id);
        }
    }
}

impl App {
    /// Read the history a transcript row of history not loaded stands for
    /// with `event.page`, unless it is being read.
    pub(super) fn load_history(&mut self, session_id: SessionId, before: u64) {
        let Some((params, request)) =
            self.store
                .request_history(session_id, before, self.tui_config.transcript)
        else {
            return;
        };
        self.read_history_page(params, request);
    }

    /// Send the `event.page` read `params` asks for.
    fn read_history_page(
        &mut self,
        params: cookie_agent_protocol::EventsPageParams,
        request: cookie_agent_client_state::history::HistoryPageRead,
    ) {
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let page = client
                .events_page(params)
                .await
                .map_err(|error| error.to_string());
            let _ = updates.send(super::app::RpcUpdate::HistoryPageLoaded { request, page });
        });
    }

    /// Read a call's result the display view cut, whole, with `event.read`.
    pub(super) fn load_cut_result(
        &mut self,
        session_id: SessionId,
        call_id: cookie_agent_protocol::ToolCallId,
    ) {
        let Some((params, request)) = self.store.request_cut_result(session_id, call_id) else {
            return;
        };
        self.expanded_blocks
            .entry(session_id)
            .or_default()
            .insert(BlockId::ToolOutput {
                call_id,
                section: ToolOutputSection::Detail,
            });
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let read = client
                .read_event(params)
                .await
                .map(|read| read.map(Box::new))
                .map_err(|error| error.to_string());
            let _ = updates.send(super::app::RpcUpdate::CutResultLoaded { request, read });
        });
    }

    /// Reads the history whose row the last frame showed: the history the
    /// user scrolled up to.
    /// A row whose read failed waits for a click.
    pub(in crate::ui) fn load_history_in_view(&mut self) {
        // The reduced transcript reads on a page, a window's or a read's,
        // until it shows a page's rows.
        if let Some(session_id) = self.selected
            && let Some((params, request)) = self
                .store
                .continue_history(session_id, self.tui_config.transcript)
        {
            self.read_history_page(params, request);
            return;
        }
        if let Some((session_id, before)) = self.history_in_view.take()
            && self
                .store
                .sessions
                .get(&session_id)
                .is_some_and(|state| state.history.failed.is_none())
        {
            self.load_history(session_id, before);
        }
    }

    /// Load the complete content of a call's cut display block with
    /// `artifact.read`, or put loaded content away again. Loading expands
    /// the call's output, whose larger budget then shows it.
    pub(super) fn toggle_full_content(
        &mut self,
        session_id: SessionId,
        call_id: cookie_agent_protocol::ToolCallId,
        block: usize,
    ) {
        let Some(state) = self.store.sessions.get_mut(&session_id) else {
            return;
        };
        let Some(read) = state.toggle_full_content(call_id, block) else {
            return;
        };
        self.expanded_blocks
            .entry(session_id)
            .or_default()
            .insert(BlockId::ToolOutput {
                call_id,
                section: ToolOutputSection::Detail,
            });
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let result = crate::state::FullContentState::of_read(
                client
                    .read_artifact(cookie_agent_protocol::ArtifactReadParams {
                        session: session_id,
                        sha256: read.artifact.sha256.clone(),
                        offset: 0,
                        length: read.length,
                        path: None,
                    })
                    .await
                    .map_err(|error| error.to_string()),
            );
            let _ = updates.send(super::app::RpcUpdate::FullContentLoaded {
                session_id,
                call_id,
                block,
                state: result,
            });
        });
    }
}

/// Paints an open fold's work row in the hover's colour, so it is easy to
/// find and fold again. Once the row scrolled above the viewport while its
/// work still fills the top, a copy of the row is pinned there and takes
/// the row's clicks: then the pinned row and the line it starts at.
fn paint_open_work<'a>(
    frame: &mut ratatui::Frame,
    band: &WorkSpan,
    viewport: Rect,
    offset: usize,
    theme: &Theme,
    hits: &mut Vec<BlockHit>,
    line_at: impl Fn(usize) -> Option<&'a Line<'static>>,
) -> Option<(BlockId, usize)> {
    let style = theme.block_hover();
    let rows = usize::from(viewport.height);
    let gutter = band.gutter.min(viewport.width);
    let paint = |frame: &mut ratatui::Frame, row: usize, from: u16| {
        let area = Rect::new(
            viewport.x + from,
            viewport.y + u16::try_from(row).unwrap_or(u16::MAX),
            viewport.width.saturating_sub(from),
            1,
        );
        frame
            .buffer_mut()
            .set_style(area.intersection(viewport), style);
    };
    let header = band.header.len();
    let pinned = band.header.start < offset && band.end > offset + header && header < rows;
    for line in band.header.start.max(offset)..band.header.end.min(offset + rows) {
        let row = line - offset;
        if !(pinned && row < header) {
            paint(frame, row, gutter);
        }
    }
    if !pinned {
        return None;
    }
    let height = u16::try_from(header).unwrap_or(u16::MAX);
    let rect = Rect::new(viewport.x, viewport.y, viewport.width, height);
    frame.render_widget(ratatui::widgets::Clear, rect);
    for (row, line) in band.header.clone().enumerate() {
        if let Some(line) = line_at(line) {
            frame.render_widget(
                line,
                Rect::new(
                    viewport.x,
                    viewport.y + u16::try_from(row).unwrap_or(u16::MAX),
                    viewport.width,
                    1,
                ),
            );
        }
    }
    frame.buffer_mut().set_style(
        Rect::new(
            viewport.x + gutter,
            viewport.y,
            viewport.width.saturating_sub(gutter),
            height,
        ),
        style,
    );
    hits.retain(|hit| hit.id != band.row);
    hits.push(BlockHit {
        rect,
        id: band.row,
        hover_rect: Some(Rect::new(
            viewport.x + gutter,
            viewport.y,
            viewport.width.saturating_sub(gutter),
            height,
        )),
        toggle_rect: Some(rect),
        action_rect: None,
        link_rect: None,
    });
    Some((band.row, band.header.start))
}

/// An open fold as the pane paints it: its work row, the row's lines,
/// and the line after its work.
pub(super) struct WorkSpan {
    row: BlockId,
    header: std::ops::Range<usize>,
    /// The columns of the row's gutter.
    gutter: u16,
    end: usize,
}

/// Each open fold among `regions`, its spans across items merged.
fn work_spans(regions: &[BlockRegion]) -> Vec<WorkSpan> {
    let mut bands: Vec<WorkSpan> = Vec::new();
    for region in regions {
        let Some(row) = region.id.span_row() else {
            continue;
        };
        if let Some(band) = bands.iter_mut().find(|band| band.row == row) {
            band.end = band.end.max(region.end_line);
            continue;
        }
        let Some(head) = regions.iter().find(|head| head.id == row) else {
            continue;
        };
        bands.push(WorkSpan {
            row,
            header: head.start_line
                ..head.start_line
                    + head
                        .header_lines
                        .unwrap_or(1)
                        .min(head.end_line - head.start_line),
            gutter: head.header_gutter.unwrap_or(2),
            end: region.end_line,
        });
    }
    bands
}

/// Render the reserved scrollbar column: a subdued track with a distinct
/// thumb covering the exact visible fraction of the total rendered height.
/// Shared by the conversation pane and the overflowed message composer.
pub(super) fn render_scrollbar_track(
    frame: &mut ratatui::Frame,
    geometry: ScrollbarGeometry,
    theme: &Theme,
) {
    for row in 0..geometry.track.height {
        let y = geometry.track.y + row;
        if y >= geometry.track.y + geometry.track.height {
            break;
        }
        let cell = &mut frame.buffer_mut()[(geometry.track.x, y)];
        cell.set_symbol("│");
        cell.set_style(theme.muted());
    }
    for row in 0..geometry.thumb.height {
        let y = geometry.thumb.y + row;
        if y >= geometry.track.y + geometry.track.height {
            break;
        }
        let cell = &mut frame.buffer_mut()[(geometry.thumb.x, y)];
        cell.set_symbol("█");
        cell.set_style(theme.assistant());
    }
}

#[cfg(test)]
pub(super) fn transcript_layout(
    state: &SessionState,
    expanded: Option<&HashSet<BlockId>>,
    width: u16,
) -> TranscriptLayout {
    transcript_layout_with(
        state,
        expanded,
        width,
        &Theme::default(),
        &crate::markdown::SyntectHighlighter::default(),
    )
}

#[cfg(test)]
fn transcript_layout_with(
    state: &SessionState,
    expanded: Option<&HashSet<BlockId>>,
    width: u16,
    theme: &Theme,
    highlighter: &dyn Highlighter,
) -> TranscriptLayout {
    transcript_layout_with_level(
        state,
        expanded,
        width,
        theme,
        highlighter,
        crate::state::EventLevel::Debug,
    )
}

#[cfg(test)]
fn transcript_layout_with_level(
    state: &SessionState,
    expanded: Option<&HashSet<BlockId>>,
    width: u16,
    theme: &Theme,
    highlighter: &dyn Highlighter,
    minimum_event_level: crate::state::EventLevel,
) -> TranscriptLayout {
    transcript_layout_at_clock(
        state,
        expanded,
        width,
        theme,
        highlighter,
        minimum_event_level,
        0,
    )
}

/// Layout at an explicit animation bucket, so tests can pin every phase of the
/// running status marker (which changes the header's suffix width).
#[cfg(test)]
fn transcript_layout_at_clock(
    state: &SessionState,
    expanded: Option<&HashSet<BlockId>>,
    width: u16,
    theme: &Theme,
    highlighter: &dyn Highlighter,
    minimum_event_level: crate::state::EventLevel,
    clock_bucket: u8,
) -> TranscriptLayout {
    transcript_layout_viewed(
        state,
        expanded,
        width,
        theme,
        highlighter,
        TranscriptView::full(minimum_event_level),
        clock_bucket,
    )
}

/// The layout of `state` as `view` shows it, at an explicit animation
/// bucket.
#[cfg(test)]
pub(super) fn transcript_layout_viewed(
    state: &SessionState,
    expanded: Option<&HashSet<BlockId>>,
    width: u16,
    theme: &Theme,
    highlighter: &dyn Highlighter,
    view: TranscriptView<'_>,
    clock_bucket: u8,
) -> TranscriptLayout {
    let minimum_event_level = view.minimum_event_level;
    let folds = view.folds(state);
    let work_rows = WorkRows {
        folds: &folds,
        live: folds
            .live_keys()
            .filter_map(|lead| {
                let row = folds.work_row(state, lead, view.now, work_line_room(width))?;
                Some((lead, (row, WorkLinesFresh::default())))
            })
            .collect(),
    };
    let mut layout = TranscriptLayout::default();
    let mut assistant_parts = HashMap::new();
    let mut tool_rows = HashMap::new();
    let mut assistant_part_layout_passes = 0;
    let model_names = ModelDisplayNames::default();
    if let Some(snapshot) = cookie_agent_client_state::rows::run_system_prompt(state) {
        if cookie_agent_client_state::rows::shows_system_prompt(state) {
            append_item_layout(
                &mut layout,
                system_prompt_layout(
                    state,
                    snapshot,
                    Some(&snapshot.agent),
                    expanded,
                    width,
                    theme,
                ),
            );
        }
        if let Some(tools) = state.model_tools.as_deref() {
            append_item_layout(
                &mut layout,
                model_tools_layout(state, tools, expanded, width, theme),
            );
        }
    }
    let no_machines = cookie_agent_client_state::call_machines::MachineLabels::default();
    for item in &state.transcript {
        let mut assistant_child_lines = Vec::new();
        let mut deferred_highlights = Vec::new();
        let item_layout = transcript_item_layout(
            state,
            item,
            &mut TranscriptRenderContext {
                now: view.now,
                expanded,
                width,
                compact: view.compact,
                theme,
                highlighter,
                minimum_event_level,
                folds: &folds,
                work_rows: &work_rows,
                clock_bucket,
                compaction_waits: compaction_waits(state),
                model_names: &model_names,
                machines: &no_machines,
                assistant_part_cache: &mut assistant_parts,
                assistant_part_layout_passes: &mut assistant_part_layout_passes,
                tool_cache: &mut tool_rows,
                assistant_child_lines: &mut assistant_child_lines,
                defer_highlights: false,
                deferred_highlights: &mut deferred_highlights,
                figure_links: FigureLinks::default(),
            },
        );
        append_item_layout(&mut layout, item_layout);
    }
    layout
}

/// Remove the oldest of the `parked` layout caches (oldest first) until at
/// most `max_caches` remain holding at most `max_lines` rows together, and
/// return them.
fn evict_parked_layouts(
    parked: &mut Vec<LayoutCache>,
    max_caches: usize,
    max_lines: usize,
) -> Vec<LayoutCache> {
    let mut lines = parked
        .iter()
        .map(|cache| cache.layout.lines.len())
        .sum::<usize>();
    let mut evicted = 0;
    while evicted < parked.len() && (parked.len() - evicted > max_caches || lines > max_lines) {
        lines -= parked[evicted].layout.lines.len();
        evicted += 1;
    }
    parked.drain(..evicted).collect()
}

/// Drop the rendered blocks `state`'s markdown keeps for a layout, keeping
/// their highlighted code: once no layout cache of the session is left,
/// the next layout renders every block afresh anyway.
fn release_rendered_markdown(state: &SessionState) {
    for item in &state.transcript {
        match item {
            TranscriptItem::User { markdown, .. } => crate::markdown::release_rendered(markdown),
            TranscriptItem::Assistant { children, .. } => {
                for child in children {
                    if let AssistantChild::Text { markdown, .. } = child {
                        crate::markdown::release_rendered(markdown);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Append one item to the cached layout after the one-blank-row separator
/// (see `append_item_layout`); the item's chunks are shared, not copied.
fn append_chunked_item(assembled: &mut ChunkedLayout, item: &ChunkedItem) {
    if item.lines.is_empty() {
        return;
    }
    if !assembled.lines.is_empty() {
        assembled.lines.push_chunk(blank_chunk());
    }
    let start_line = assembled.lines.len();
    let end_line = start_line + item.lines.len();
    for chunk in &item.lines.chunks {
        assembled.lines.push_chunk(Chunk::clone(chunk));
    }
    assembled
        .regions
        .extend(item.regions.iter().map(|region| BlockRegion {
            start_line: start_line + region.start_line,
            end_line: start_line + region.end_line,
            ..*region
        }));
    if let Some(seq) = item.user_seq {
        assembled.user_regions.push(UserRegion {
            seq,
            start_line,
            end_line,
        });
    }
}

/// One blank row of breathing room between top-level transcript items, so
/// messages never butt against each other. Items that render nothing
/// (event rows below the level filter) contribute no lines and no spacer —
/// never a leading, trailing, or doubled blank row.
#[cfg(test)]
fn append_item_layout(assembled: &mut TranscriptLayout, item_layout: ItemLayout) {
    if item_layout.lines.is_empty() {
        return;
    }
    if !assembled.lines.is_empty() {
        assembled.lines.push(Line::default());
    }
    let start_line = assembled.lines.len();
    let end_line = start_line + item_layout.lines.len();
    assembled.lines.extend(item_layout.lines);
    for region in item_layout.regions {
        assembled.regions.push(BlockRegion {
            id: region.id,
            start_line: start_line + region.start_line,
            end_line: start_line + region.end_line,
            ..region
        });
    }
    if let Some(seq) = item_layout.user_seq {
        assembled.user_regions.push(UserRegion {
            seq,
            start_line,
            end_line,
        });
    }
}

/// A URL the conversation shows: where it opens, and the cells of each row
/// it takes, one row after another when it wraps.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::ui) struct LinkHit {
    pub(in crate::ui) url: String,
    pub(in crate::ui) rects: Vec<Rect>,
}

/// The URLs the rows in view show ([`find_urls`]): a URL the wrapper cut
/// at the end of a row goes on with the first word of the next row, past
/// that row's gutter and indentation.
///
/// [`find_urls`]: cookie_agent_client_state::markdown::find_urls
fn link_hits<'a>(
    line_at: impl Fn(usize) -> Option<&'a Line<'static>>,
    lines: usize,
    viewport: Rect,
    scroll_offset: usize,
) -> Vec<LinkHit> {
    let end = scroll_offset
        .saturating_add(usize::from(viewport.height))
        .min(lines);
    let row_text = |index: usize| {
        line_at(index).map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
    };
    let rect = |index: usize, column: usize, columns: usize| {
        Rect::new(
            viewport
                .x
                .saturating_add(u16::try_from(column).unwrap_or(u16::MAX)),
            viewport
                .y
                .saturating_add(u16::try_from(index - scroll_offset).unwrap_or(u16::MAX)),
            u16::try_from(columns).unwrap_or(u16::MAX),
            1,
        )
    };
    let mut links = Vec::new();
    // A row, and where it starts past a URL the row before went on with.
    let mut continued = (usize::MAX, 0);
    for index in scroll_offset..end {
        let Some(text) = row_text(index) else {
            break;
        };
        let skip = if continued.0 == index { continued.1 } else { 0 };
        let mut continued_at = (usize::MAX, 0);
        for range in cookie_agent_client_state::markdown::find_urls(&text) {
            if range.start < skip {
                continue;
            }
            let column = UnicodeWidthStr::width(&text[..range.start]);
            let mut url = text[range.clone()].to_owned();
            let mut rects = vec![rect(
                index,
                column,
                UnicodeWidthStr::width(&text[range.clone()]),
            )];
            // A URL that ends its row goes on on the next when the wrapper
            // cut it there (see `crate::soft_wrap`).
            let cut = |row: usize| {
                line_at(row)
                    .and_then(crate::soft_wrap::row_join)
                    .is_some_and(|(_, join)| join == crate::soft_wrap::SoftJoin::Direct)
            };
            let mut row = index;
            let mut row_full = text[range.end..].trim_end().is_empty();
            while row_full && cut(row) && row + 1 < end {
                let (Some(next), Some(next_line)) = (row_text(row + 1), line_at(row + 1)) else {
                    break;
                };
                let gutter = usize::from(wrap::leading_gutter_columns(next_line));
                let Some(start) = next
                    .char_indices()
                    .scan(0usize, |columns, (at, character)| {
                        let column = *columns;
                        *columns += unicode_width::UnicodeWidthChar::width(character).unwrap_or(0);
                        Some((at, column, character))
                    })
                    .find(|(_, column, character)| *column >= gutter && !character.is_whitespace())
                    .map(|(at, _, _)| at)
                else {
                    break;
                };
                let piece_end = next[start..]
                    .find(char::is_whitespace)
                    .map_or(next.len(), |length| start + length);
                let piece = &next[start..piece_end];
                if piece.starts_with("http") {
                    break;
                }
                let piece_length =
                    cookie_agent_client_state::markdown::find_urls(&format!("{url}{piece}"))
                        .first()
                        .map_or(0, |found| found.end.saturating_sub(url.len()));
                if piece_length == 0 {
                    break;
                }
                let piece = &piece[..piece_length.min(piece.len())];
                url.push_str(piece);
                row += 1;
                rects.push(rect(
                    row,
                    UnicodeWidthStr::width(&next[..start]),
                    UnicodeWidthStr::width(piece),
                ));
                continued_at = (row, start + piece.len());
                row_full = next[start + piece.len()..].trim_end().is_empty();
            }
            links.push(LinkHit { url, rects });
        }
        continued = continued_at;
    }
    links
}

/// Where a file tool's title row shows the path it works on, which links
/// to `/files` (`docs/site/specs/file-browsing.md` section 8): the path as
/// the row shows it, under the runtime's home or as the call gave it.
fn file_link_rect<'a>(
    tool: &cookie_agent_client_state::ToolCallState,
    homes: &cookie_agent_client_state::paths::RuntimeHomes,
    region: BlockRegion,
    line_at: impl Fn(usize) -> Option<&'a Line<'static>>,
    viewport: Rect,
    scroll_offset: usize,
) -> Option<Rect> {
    let end = scroll_offset.saturating_add(usize::from(viewport.height));
    if region.start_line < scroll_offset || region.start_line >= end {
        return None;
    }
    let path = tool.file_path()?;
    let runtime = cookie_agent_client_state::call_machines::call_runtime(tool)?;
    let text = line_at(region.start_line)?
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect::<String>();
    let shown = cookie_agent_client_state::paths::display_path(path, homes.get(runtime));
    let (at, found) = [shown.as_str(), path]
        .into_iter()
        .find_map(|candidate| text.find(candidate).map(|at| (at, candidate)))?;
    let column = UnicodeWidthStr::width(&text[..at]);
    Some(Rect::new(
        viewport
            .x
            .saturating_add(u16::try_from(column).unwrap_or(u16::MAX)),
        viewport.y + u16::try_from(region.start_line - scroll_offset).unwrap_or(u16::MAX),
        u16::try_from(UnicodeWidthStr::width(found)).unwrap_or(u16::MAX),
        1,
    ))
}

#[cfg(test)]
pub(super) fn block_hit(
    region: BlockRegion,
    lines: &[Line<'static>],
    viewport: Rect,
    scroll_offset: usize,
) -> Option<BlockHit> {
    block_hit_at(region, |index| lines.get(index), viewport, scroll_offset)
}

/// [`block_hit`] over lines read by index, so a spliced view need not be
/// copied into one slice.
pub(super) fn block_hit_at<'a>(
    region: BlockRegion,
    line_at: impl Fn(usize) -> Option<&'a Line<'static>>,
    viewport: Rect,
    scroll_offset: usize,
) -> Option<BlockHit> {
    let viewport_end = scroll_offset.saturating_add(usize::from(viewport.height));
    let start = region.start_line.max(scroll_offset);
    let end = region.end_line.min(viewport_end);
    let header_end = region
        .header_lines
        .map_or(start.saturating_add(1), |height| {
            region.start_line.saturating_add(height)
        })
        .min(end);
    // The block's own content columns: everything right of its leading gutter
    // and left of the viewport edge, which already stops before the reserved
    // scrollbar columns. Highlights share this rect with the band and the
    // selection so no painted row ever covers a `│` border or the track.
    // Hit rectangles stay viewport-wide on purpose: the gutter and the blank
    // tail of a row must still click, toggle and drag.
    //
    // The block's header rows stand behind their gutter, and only behind it:
    // a builder that counted its own spans says how wide that is, which is the
    // only reading that cannot mistake `"│ "` arriving as command output — a
    // tree listing, a diff body — for a second gutter and hide real columns.
    // Regions whose builders do not count fall back to reading the row; the
    // walk is bounded to header rows, which carry the block's own gutter, and
    // resolves the one case a bare line cannot settle — leading spaces that
    // could be a continuation indent or indentation inside the content — as
    // content, matching `extract_line` rather than hiding columns a reader
    // could have selected.
    let hovered = start..header_end.max(start);
    let gutter = region.header_gutter.unwrap_or_else(|| {
        hovered
            .filter_map(&line_at)
            .map(leading_gutter_columns)
            .max()
            .unwrap_or(0)
    });
    let content = Rect::new(
        viewport.x.saturating_add(gutter),
        viewport.y,
        viewport.width.saturating_sub(gutter),
        viewport.height,
    );
    let action_rect = match region.id {
        BlockId::Tool(_) if region.start_line >= scroll_offset && region.start_line < end => {
            line_at(region.start_line).and_then(|line| {
                let text = line
                    .spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>();
                let at = text
                    .trim_end()
                    .strip_suffix(tool_rows::BACKGROUND_BUTTON)?
                    .len();
                let column = UnicodeWidthStr::width(&text[..at]);
                Some(Rect::new(
                    viewport
                        .x
                        .saturating_add(u16::try_from(column).unwrap_or(u16::MAX)),
                    viewport.y
                        + u16::try_from(region.start_line - scroll_offset).unwrap_or(u16::MAX),
                    u16::try_from(UnicodeWidthStr::width(tool_rows::BACKGROUND_BUTTON))
                        .unwrap_or(u16::MAX),
                    1,
                ))
            })
        }
        // A compaction divider's button ends its first row: revert,
        // cancel, or retry.
        BlockId::Compaction(_) | BlockId::Compacting(_) | BlockId::CompactionFailed(_)
            if region.start_line >= scroll_offset && region.start_line < end =>
        {
            let button = match region.id {
                BlockId::Compaction(_) => events::COMPACTION_REVERT_BUTTON,
                BlockId::Compacting(_) => events::COMPACTION_CANCEL_BUTTON,
                _ => events::COMPACTION_RETRY_BUTTON,
            };
            line_at(region.start_line).and_then(|line| {
                let text = line
                    .spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>();
                let at = text.trim_end().strip_suffix(button)?.len();
                let column = UnicodeWidthStr::width(&text[..at]);
                Some(Rect::new(
                    viewport
                        .x
                        .saturating_add(u16::try_from(column).unwrap_or(u16::MAX)),
                    viewport.y
                        + u16::try_from(region.start_line - scroll_offset).unwrap_or(u16::MAX),
                    u16::try_from(UnicodeWidthStr::width(button)).unwrap_or(u16::MAX),
                    1,
                ))
            })
        }
        // A name on a work row's media line, or its `↗ open`: where the
        // layout placed it after the line's lead.
        BlockId::SeenMedia { from, columns, .. }
            if region.start_line >= scroll_offset && region.start_line < end =>
        {
            line_at(region.start_line).and_then(|line| {
                let text = line
                    .spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>();
                let at = text.find(assistant::SEEN_LEAD)? + assistant::SEEN_LEAD.len();
                let column = UnicodeWidthStr::width(&text[..at]) + usize::from(from);
                Some(Rect::new(
                    viewport
                        .x
                        .saturating_add(u16::try_from(column).unwrap_or(u16::MAX)),
                    viewport.y
                        + u16::try_from(region.start_line - scroll_offset).unwrap_or(u16::MAX),
                    columns,
                    1,
                ))
            })
        }
        // A file's `↗ open` ends its line: a produced file's header row, or
        // the line of a file that is nothing else.
        id if opens_file(id) => {
            let last = if matches!(id, BlockId::MediaFile { .. }) {
                header_end
            } else {
                end
            };
            (start..last).find_map(|index| {
                let text = line_at(index)?
                    .spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>();
                let at = open_link_at(&text)?;
                let column = UnicodeWidthStr::width(&text[..at]);
                Some(Rect::new(
                    viewport
                        .x
                        .saturating_add(u16::try_from(column).unwrap_or(u16::MAX)),
                    viewport.y + u16::try_from(index - scroll_offset).unwrap_or(u16::MAX),
                    u16::try_from(UnicodeWidthStr::width(OPEN_LINK)).unwrap_or(u16::MAX),
                    1,
                ))
            })
        }
        _ => None,
    };
    // A memory URL the title row names links to the Memory panel.
    let link_rect = match region.id {
        BlockId::Tool(_) if region.start_line >= scroll_offset && region.start_line < end => {
            line_at(region.start_line).and_then(|line| {
                let text = line
                    .spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>();
                let span = cookie_agent_client_state::tool_header::memory_url_span(&text)?;
                let column = UnicodeWidthStr::width(&text[..span.start]);
                Some(Rect::new(
                    viewport
                        .x
                        .saturating_add(u16::try_from(column).unwrap_or(u16::MAX)),
                    viewport.y
                        + u16::try_from(region.start_line - scroll_offset).unwrap_or(u16::MAX),
                    u16::try_from(UnicodeWidthStr::width(&text[span])).unwrap_or(u16::MAX),
                    1,
                ))
            })
        }
        // The expanded tools row's link to the deferred tools prompt.
        BlockId::ModelTools => (start..end).find_map(|index| {
            let text = line_at(index)?
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>();
            let at = text.find(events::DEFERRED_PROMPT_LINK)?;
            let column = UnicodeWidthStr::width(&text[..at]);
            Some(Rect::new(
                viewport
                    .x
                    .saturating_add(u16::try_from(column).unwrap_or(u16::MAX)),
                viewport.y + u16::try_from(index - scroll_offset).unwrap_or(u16::MAX),
                u16::try_from(UnicodeWidthStr::width(events::DEFERRED_PROMPT_LINK))
                    .unwrap_or(u16::MAX),
                1,
            ))
        }),
        _ => None,
    };
    (start < end).then(|| BlockHit {
        action_rect,
        link_rect,
        rect: Rect::new(
            viewport.x,
            viewport.y + u16::try_from(start - scroll_offset).unwrap_or(u16::MAX),
            viewport.width,
            u16::try_from(end - start).unwrap_or(u16::MAX),
        ),
        id: region.id,
        // A file's line opens only at its `↗ open`.
        toggle_rect: if matches!(
            region.id,
            BlockId::AttachmentOpen(_)
                | BlockId::UserFile { .. }
                | BlockId::ToolMedia { .. }
                | BlockId::SeenMedia { .. }
        ) {
            None
        } else if matches!(
            region.id,
            BlockId::ToolOutput { .. }
                | BlockId::ToolFull { .. }
                | BlockId::ToolCut(_)
                | BlockId::ToolWrap(_)
                | BlockId::History(_)
                | BlockId::ToolSession { .. }
                | BlockId::SenderSession { .. }
                | BlockId::ToolMemory { .. }
                | BlockId::AttachmentAllow(_)
                | BlockId::AttachmentDeny(_)
        ) {
            // Action regions are single clickable rows of a tool body.
            (region.start_line >= scroll_offset).then(|| {
                Rect::new(
                    viewport.x,
                    viewport.y + u16::try_from(start - scroll_offset).unwrap_or(u16::MAX),
                    viewport.width,
                    1,
                )
            })
        } else {
            (start < header_end).then(|| {
                Rect::new(
                    viewport.x,
                    viewport.y + u16::try_from(start - scroll_offset).unwrap_or(u16::MAX),
                    viewport.width,
                    u16::try_from(header_end - start).unwrap_or(u16::MAX),
                )
            })
        },
        hover_rect: (start < header_end).then(|| {
            Rect::new(
                content.x,
                viewport.y + u16::try_from(start - scroll_offset).unwrap_or(u16::MAX),
                content.width,
                u16::try_from(header_end - start).unwrap_or(u16::MAX),
            )
        }),
    })
}

/// The user-message analogue of [`block_hit`]: clip a message's logical-line
/// range to the visible window so its rows open the copy/revert/fork menu.
/// The hover paints the message's content columns only, right of the widest
/// leading gutter among its visible rows, like a block header's.
pub(super) fn user_message_hit<'a>(
    region: UserRegion,
    line_at: impl Fn(usize) -> Option<&'a Line<'static>>,
    viewport: Rect,
    scroll_offset: usize,
) -> Option<UserMessageHit> {
    let viewport_end = scroll_offset.saturating_add(usize::from(viewport.height));
    let start = region.start_line.max(scroll_offset);
    let end = region.end_line.min(viewport_end);
    let rect = Rect::new(
        viewport.x,
        viewport.y + u16::try_from(start.saturating_sub(scroll_offset)).unwrap_or(u16::MAX),
        viewport.width,
        u16::try_from(end.saturating_sub(start)).unwrap_or(u16::MAX),
    );
    let gutter = (start..end)
        .filter_map(line_at)
        .map(leading_gutter_columns)
        .max()
        .unwrap_or(0)
        .min(viewport.width);
    (start < end).then(|| UserMessageHit {
        rect,
        hover_rect: Rect {
            x: rect.x.saturating_add(gutter),
            width: rect.width - gutter,
            ..rect
        },
        seq: region.seq,
    })
}

#[cfg(test)]
mod tests;

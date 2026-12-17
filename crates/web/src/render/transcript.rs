//! A session's transcript items as HTML, from the shared reducer's
//! projection. Each item renders on its own, so the page re-renders only
//! the items whose [`item_key`] changed; an assistant reply renders part by
//! part ([`transcript_rows`]), so a streaming reply draws again only the
//! parts that changed, and its text only its open tail.

use std::{
    collections::{HashMap, HashSet},
    hash::{BuildHasher as _, Hash, Hasher as _},
    sync::Arc,
};

use cookie_agent_client_state::transcript_mode::{
    self, BlockFold, ChildFold, FoldPlan, ItemFold, TranscriptMode, WorkKey,
};
use cookie_agent_client_state::{
    AssistantChild, CompactingSource, EventLevel, ModelDisplayNames, ProducerMessageStatus,
    SessionState, ToolCallState, ToolStatus, TranscriptItem,
    rows::{
        AGENT_COMPACTION_HEADER, MAX_SYSTEM_PROMPT_BODY_BYTES, MAX_SYSTEM_PROMPT_BODY_LINES,
        agent_background_ended_details, agent_background_ended_summary,
        agent_session_message_summary, bounded_text, bounded_tools, display_line_count,
        goal_status_label, model_tool_groups, model_tools_summary, producer_mode_label,
        producer_owner_label, producer_summary, system_prompt_source, system_prompt_summary,
    },
};
use cookie_agent_protocol::{
    AcpMessageDirection, ContextCheckpoint, ExtensionMessageRole, PersistedFileSource, ToolCallId,
};

use super::{
    blocks::{BlockPlace, display_html},
    budget::{ALL_OUTPUT_LINES, OUTPUT_LINES, within_budget},
    escape,
    markdown::{block_html, document_html},
};
use cookie_agent_client_state::call_machines::{MachineLabel, MachineLabels};

use crate::icons::{self, Icon, svg};

/// What the page shows besides the projection itself.
pub struct TranscriptView<'a> {
    /// The session the projection is of: item IDs repeat across sessions.
    pub session_id: cookie_agent_protocol::SessionId,
    pub state: &'a SessionState,
    pub names: &'a ModelDisplayNames,
    /// Diagnostic rows below this level are hidden (`/events`).
    pub minimum_level: EventLevel,
    /// What the user opened.
    pub expanded: &'a Expanded,
    /// The subagents this session's delegate calls started, by call.
    pub delegates: &'a HashMap<ToolCallId, Delegate>,
    /// Every runtime's home: a tool row shows its runtime's paths as
    /// `~/…`.
    pub homes: &'a cookie_agent_client_state::paths::RuntimeHomes,
    /// The machines' labels of this session's calls.
    pub machines: &'a MachineLabels,
    /// The names of the cron jobs and webhooks a thread prompt can come
    /// from, which its message shows in place of the user's.
    pub thread_owners: &'a [(cookie_agent_protocol::ThreadOwnerRef, String)],
    /// How the transcript shows agent work.
    pub transcript: TranscriptMode,
    /// The time live work rows count their elapsed time to.
    pub now: jiff::Timestamp,
    /// How many of the user's messages wait behind a compaction in
    /// progress, which its row says.
    pub compaction_waits: usize,
}

/// The label of user message `seq` when it is a cron job's or webhook's
/// thread prompt: `from webhook <name>`, by the name the page knows.
fn thread_prompt_label(view: &TranscriptView<'_>, seq: u64) -> Option<String> {
    let origin = view.state.thread_prompt_origins.get(&seq)?;
    cookie_agent_client_state::webhook::thread_prompt_label(origin, |owner| {
        view.thread_owners
            .iter()
            .find(|(known, _)| known == owner)
            .map(|(_, name)| name.clone())
    })
}

/// A fingerprint of `homes`, which every cached row depends on.
pub fn homes_key(homes: &cookie_agent_client_state::paths::RuntimeHomes) -> u64 {
    use std::hash::{BuildHasher as _, Hasher as _};

    let mut hasher = foldhash::fast::FixedState::default().build_hasher();
    cookie_agent_client_state::hash_debug(homes, &mut hasher);
    hasher.finish()
}

/// What the user opened in one session's transcript: tool calls, the full
/// output of calls, thinking blocks, and other rows' blocks, each under its
/// own kind of key, so a pass looks a call up by its ID.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Expanded {
    tools: FastSet<ToolCallId>,
    all_output: FastSet<ToolCallId>,
    thinking: FastSet<u64>,
    blocks: FastSet<String>,
}

impl Expanded {
    /// Opens or closes what `key`, a row's `data-call` or
    /// `data-block-key`, names: a call, a call's full output (its ID and
    /// `:all`), a thinking block (`thinking:` and its segment), or another
    /// row's block.
    pub fn toggle(&mut self, key: &str) {
        fn flip<T: Eq + Hash>(set: &mut FastSet<T>, key: T) {
            if !set.remove(&key) {
                set.insert(key);
            }
        }
        if let Some(id) = key.strip_prefix("thinking:").and_then(|id| id.parse().ok()) {
            flip(&mut self.thinking, id);
        } else if let Some(call) = key.strip_suffix(":all").and_then(|call| call.parse().ok()) {
            flip(&mut self.all_output, call);
        } else if let Ok(call) = key.parse() {
            flip(&mut self.tools, call);
        } else {
            flip(&mut self.blocks, key.to_owned());
        }
    }

    /// Whether the call is open.
    pub fn tool(&self, call: &ToolCallId) -> bool {
        self.tools.contains(call)
    }

    /// Whether the call shows its output past the row budget.
    pub fn all_output(&self, call: &ToolCallId) -> bool {
        self.all_output.contains(call)
    }

    /// Whether the thinking segment that starts at `id` is open.
    pub fn thinking(&self, id: u64) -> bool {
        self.thinking.contains(&id)
    }

    /// Whether the row whose block key is `key` is open.
    pub fn block(&self, key: &str) -> bool {
        self.blocks.contains(key)
    }

    /// Whether the reduced mode's work row of the fold `key` is open.
    pub fn work(&self, key: WorkKey) -> bool {
        self.blocks.contains(&work_key(key))
    }

    /// Whether any of the reduced mode's work rows is open.
    pub fn any_work(&self) -> bool {
        self.blocks
            .iter()
            .any(|key| key.starts_with(WORK_KEY_PREFIX))
    }

    /// Folds every work row, as a switch to the reduced mode does.
    pub fn fold_work(&mut self) {
        self.blocks.retain(|key| !key.starts_with(WORK_KEY_PREFIX));
    }
}

const WORK_KEY_PREFIX: &str = "work:";

/// The block key of the work row of the fold `key`.
pub fn work_key(key: WorkKey) -> String {
    format!("{WORK_KEY_PREFIX}{}:{}", key.item, key.child)
}

/// The characters a live work row's line has before a streaming one shows
/// unfinished, and past which it is cut: more than a wide window's row
/// fits, so the line's CSS cut, not this one, ends it at the row's edge.
const WORK_LINE_ROOM: usize = 256;

/// The keys opened, each as [`Expanded::toggle`] takes it.
impl<S: AsRef<str>> FromIterator<S> for Expanded {
    fn from_iter<I: IntoIterator<Item = S>>(keys: I) -> Self {
        let mut expanded = Self::default();
        for key in keys {
            expanded.toggle(key.as_ref());
        }
        expanded
    }
}

/// What every key of one pass over the transcript depends on, worked out
/// once for the pass.
struct Pass<'a, 'v> {
    view: &'a TranscriptView<'v>,
    homes: u64,
    /// The calls waiting for the user's approval.
    waiting: FastSet<ToolCallId>,
    /// The calls the approval reviewer decides, and for how many whole
    /// seconds it has (`None` when the page does not know since when).
    reviewing: FastMap<ToolCallId, Option<i64>>,
    /// The reduced mode's folds; none in the full mode.
    folds: Arc<FoldPlan>,
    /// Every asset a reply showed, by handle, which the replies' chips
    /// name, and a hash of them.
    handles: HashMap<String, cookie_agent_protocol::AssetBlock>,
    handles_key: u64,
    /// The newest user message's sequence and the newest finished reply's
    /// block, whose icons always show.
    latest_user: Option<u64>,
    latest_reply: Option<u64>,
    /// The quiet diagnostic rows that stand in a run, by event ID.
    event_runs: FastMap<u64, EventRun>,
}

/// Where a quiet diagnostic row (info or debug) stands in a run of two or
/// more with nothing shown between them, which fold into one "N events"
/// row: the run's first event, which draws that row, its length, and the
/// row's place in it.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct EventRun {
    first: u64,
    len: usize,
    at: usize,
}

/// The block key of the run of quiet diagnostic rows that starts at the
/// event `first`.
fn event_run_key(first: u64) -> String {
    format!("events:{first}")
}

impl<'a, 'v> Pass<'a, 'v> {
    fn new(view: &'a TranscriptView<'v>) -> Self {
        Self {
            view,
            homes: homes_key(view.homes) ^ view.machines.key(),
            waiting: view
                .state
                .approvals
                .iter()
                .filter(|approval| approval.is_visible_user_escalation())
                .map(|approval| approval.tool_call_id)
                .collect(),
            reviewing: view
                .state
                .approvals
                .iter()
                .filter_map(|approval| {
                    let since = approval
                        .is_under_review()
                        .then_some(approval.requested_at)?;
                    Some((
                        approval.tool_call_id,
                        since.map(|at| reviewing_seconds(at, view.now)),
                    ))
                })
                .collect(),
            folds: match view.transcript {
                TranscriptMode::Reduced => view.state.fold_plan(),
                TranscriptMode::Full => Arc::default(),
            },
            handles: HashMap::new(),
            handles_key: 0,
            latest_user: view
                .state
                .transcript
                .iter()
                .rev()
                .find_map(|item| match item {
                    TranscriptItem::User { seq, .. } => Some(*seq),
                    _ => None,
                }),
            latest_reply: view
                .state
                .transcript
                .iter()
                .rev()
                .find_map(|item| match item {
                    TranscriptItem::Assistant { id, .. } if view.state.reply_cut(*id).is_some() => {
                        Some(*id)
                    }
                    _ => None,
                }),
            event_runs: FastMap::default(),
        }
        .with_handles()
        .with_event_runs()
    }

    /// Finds the runs of quiet diagnostic rows: rows the level filter or a
    /// closed fold hides do not end one, and rows a fold's work shows are
    /// not in one.
    fn with_event_runs(mut self) -> Self {
        fn close(run: &mut Vec<u64>, runs: &mut FastMap<u64, EventRun>) {
            if let [first, _, ..] = run[..] {
                let len = run.len();
                for (at, id) in run.drain(..).enumerate() {
                    runs.insert(id, EventRun { first, len, at });
                }
            }
            run.clear();
        }
        let view = self.view;
        let mut run = Vec::new();
        let mut runs = FastMap::default();
        for item in &view.state.transcript {
            if self.hidden(item) {
                continue;
            }
            match item {
                TranscriptItem::Event { level, .. } if *level < view.minimum_level => {}
                TranscriptItem::Event { id, level, .. }
                    if *level < EventLevel::Warning && self.folds.get(*id).is_none() =>
                {
                    run.push(*id);
                }
                _ => close(&mut run, &mut runs),
            }
        }
        close(&mut run, &mut runs);
        self.event_runs = runs;
        self
    }

    /// Where `item`, a quiet diagnostic row, stands in a run of them.
    fn event_run(&self, item: &TranscriptItem) -> Option<EventRun> {
        match item {
            TranscriptItem::Event { id, .. } => self.event_runs.get(id).copied(),
            _ => None,
        }
    }

    fn with_handles(mut self) -> Self {
        self.handles = cookie_agent_client_state::assets::shown_assets(self.view.state);
        let mut handles = self
            .handles
            .iter()
            .map(|(handle, block)| {
                (
                    handle.as_str(),
                    block.title.as_str(),
                    block.media_type.as_str(),
                )
            })
            .collect::<Vec<_>>();
        handles.sort_unstable();
        self.handles_key = foldhash::fast::FixedState::default().hash_one(handles);
        self
    }

    /// The text child `child_id`'s markdown blocks as HTML: each attach
    /// tag a card, as its attachment stands, and each handle of a shown
    /// asset it names a chip.
    fn text_html(
        &self,
        child_id: u64,
        markdown: &cookie_agent_client_state::markdown::MarkdownDocument,
    ) -> PartHtml {
        let state = self.view.state;
        let part = super::attachments::PartAttachments {
            attachments: state.attachments_of(child_id),
            place: state.text_part(child_id),
            tags: cookie_agent_protocol::attach_tags(markdown.as_str()),
        };
        let mut next = 0;
        // The blocks no text that follows can change.
        let settled = if markdown.is_finished() {
            usize::MAX
        } else {
            markdown.stable_blocks().len()
        };
        PartHtml::Markdown(
            markdown
                .blocks()
                .enumerate()
                .map(|(index, block)| {
                    let mut html = block_html(block, index < settled);
                    if let Some(cards) =
                        super::attachments::with_attachments(&html, &part, &mut next)
                    {
                        html = Arc::from(cards);
                    }
                    match super::attachments::with_chips(&html, &self.handles) {
                        Some(chips) => Arc::from(chips),
                        None => html,
                    }
                })
                .collect(),
        )
    }

    /// Hashes the attachments of the text child `child_id`, which its HTML
    /// shows.
    fn hash_attachments(&self, child_id: u64, hasher: &mut impl std::hash::Hasher) {
        if let Some(attachments) = self.view.state.attachments_of(child_id) {
            for (ordinal, attachment) in attachments {
                ordinal.hash(hasher);
                cookie_agent_client_state::hash_debug(attachment, hasher);
            }
            self.view.state.text_part(child_id).hash(hasher);
        }
    }

    /// Whether `markdown` may name a shown asset, so its HTML depends on
    /// them.
    fn names_assets(
        &self,
        markdown: &cookie_agent_client_state::markdown::MarkdownDocument,
    ) -> bool {
        !self.handles.is_empty() && markdown.as_str().contains("asset_")
    }

    /// Whether the work row of the fold `key` is open.
    fn open(&self, key: WorkKey) -> bool {
        self.view.expanded.work(key)
    }

    /// Where the assistant block `item_id` stands in a folded run.
    fn block_fold(&self, item_id: u64) -> Option<&BlockFold> {
        match self.folds.get(item_id)? {
            ItemFold::Block(fold) => Some(fold),
            ItemFold::Row { .. } => None,
        }
    }

    /// Whether a folded run's work hides all of `item`: a background row
    /// inside it, or a block between the run's first and last whose every
    /// child is folded work, no call waiting. A folded run of quiet
    /// diagnostic rows hides all but its first.
    fn hidden(&self, item: &TranscriptItem) -> bool {
        if let Some(run) = self.event_run(item)
            && run.at > 0
            && !self.view.expanded.block(&event_run_key(run.first))
        {
            return true;
        }
        match (self.folds.get(item.id()), item) {
            // A gap's row that also stands for older history shows that
            // history while the fold hides the gap.
            (
                Some(ItemFold::Row { .. }),
                TranscriptItem::History {
                    older: Some(_), ..
                },
            ) => false,
            (Some(ItemFold::Row { key }), _) => !self.open(*key),
            (Some(ItemFold::Block(fold)), TranscriptItem::Assistant { children, .. }) => {
                !fold.first
                    && !fold.last
                    && fold.children.iter().zip(children).all(|(place, child)| {
                        matches!(place, ChildFold::Work { key, starts: false } if !self.open(*key))
                            && !matches!(child, AssistantChild::Tool { call_id } if self.waiting.contains(call_id))
                    })
            }
            _ => false,
        }
    }

    /// The work row of the fold `key`.
    fn row(&self, key: WorkKey) -> Option<transcript_mode::WorkRow> {
        let view = self.view;
        self.folds
            .work_row(view.state, key, view.now, WORK_LINE_ROOM)
    }

    /// Hashes what a call's row shows besides the call's own revision.
    fn hash_tool(&self, call_id: &ToolCallId, hasher: &mut impl std::hash::Hasher) {
        let view = self.view;
        call_id.hash(hasher);
        view.expanded.tool(call_id).hash(hasher);
        view.expanded.all_output(call_id).hash(hasher);
        // Raw arguments show only at `info` and below.
        (view.minimum_level <= EventLevel::Info).hash(hasher);
        view.state
            .tools
            .get(call_id)
            .map(|tool| tool.revision)
            .hash(hasher);
        self.waiting.contains(call_id).hash(hasher);
        self.reviewing.get(call_id).hash(hasher);
        view.state.tool_reviews.get(call_id).hash(hasher);
        view.delegates.get(call_id).hash(hasher);
    }
}

/// The mark a call the approval reviewer decided keeps: its verdict's icon
/// and how long the review took, the verdict in words on hover.
fn review_html(review: &cookie_agent_client_state::ToolReview) -> String {
    use cookie_agent_client_state::ReviewVerdict;
    let took = review
        .took
        .map(cookie_agent_client_state::format::format_elapsed);
    let (icon, verdict) = match review.verdict {
        ReviewVerdict::Allowed => (icondata::LuShieldCheck, "Approved by the reviewer"),
        ReviewVerdict::Denied => (icondata::LuShieldBan, "Refused by the reviewer"),
        ReviewVerdict::Asked => (icondata::LuShieldQuestion, "Handed to you by the reviewer"),
        ReviewVerdict::Failed => (
            icondata::LuShieldAlert,
            "The reviewer failed and handed it to you",
        ),
    };
    let title = match &took {
        Some(took) => format!("{verdict} after {took}"),
        None => verdict.to_owned(),
    };
    format!(
        "<span class=\"mr-1 inline-flex min-h-7 shrink-0 items-center gap-1 self-center px-1 text-xs text-muted tabular-nums\" title=\"{title}\" aria-label=\"{title}\" data-reviewed>{}{}</span>",
        svg(icon, ""),
        escape(took.as_deref().unwrap_or_default())
    )
}

/// How many whole seconds the reviewer has decided a call requested at
/// `at`, as of `now`; never less than zero when the clocks disagree.
fn reviewing_seconds(at: jiff::Timestamp, now: jiff::Timestamp) -> i64 {
    now.duration_since(at).as_secs().max(0)
}

impl TranscriptView<'_> {
    /// Whether the approval reviewer decides `tool` now, and for how many
    /// whole seconds it has, when known.
    fn reviewing(&self, tool: &ToolCallState) -> Option<Option<i64>> {
        self.state.approvals.iter().find_map(|approval| {
            (approval.tool_call_id == tool.id)
                .then(|| approval.is_under_review().then_some(approval.requested_at))
                .flatten()
                .map(|since| since.map(|at| reviewing_seconds(at, self.now)))
        })
    }

    /// Whether `tool` waits for the user's approval.
    fn waiting_approval(&self, tool: &ToolCallState) -> bool {
        self.state.approvals.iter().any(|approval| {
            approval.tool_call_id == tool.id && approval.is_visible_user_escalation()
        })
    }
}

/// The subagent a delegate call started, as its row shows it.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Delegate {
    pub session_id: cookie_agent_protocol::SessionId,
    pub agent: String,
    pub handle: Option<String>,
    /// What it does while it runs or waits on background work.
    pub activity: Option<crate::tree::Activity>,
    /// Where it works, when that says more than the parent's own machine.
    pub machines: Vec<String>,
    /// The header of the call it runs now, while it runs one.
    pub step: Option<String>,
    /// How many calls it made so far.
    pub calls: usize,
}

const NOTE: &str = "text-xs text-muted";

/// The maps and sets a pass fills, under a fast fixed hash: their keys are
/// hashes and IDs already, and a pass looks up every part of every row.
pub type FastMap<K, V> = HashMap<K, V, foldhash::fast::FixedState>;
type FastSet<T> = HashSet<T, foldhash::fast::FixedState>;

fn fast_map<K, V>(capacity: usize) -> FastMap<K, V> {
    HashMap::with_capacity_and_hasher(capacity, foldhash::fast::FixedState::default())
}

fn fast_set<T>(capacity: usize) -> FastSet<T> {
    HashSet::with_capacity_and_hasher(capacity, foldhash::fast::FixedState::default())
}

/// A key that changes whenever the item's HTML would: its version, the
/// revisions of the tool calls it shows, and their expansion.
pub fn item_key(view: &TranscriptView<'_>, item: &TranscriptItem) -> u64 {
    item_key_in(&Pass::new(view), item)
}

fn item_key_in(pass: &Pass<'_, '_>, item: &TranscriptItem) -> u64 {
    let view = pass.view;
    let mut hasher = foldhash::fast::FixedState::default().build_hasher();
    view.session_id.hash(&mut hasher);
    pass.homes.hash(&mut hasher);
    item.id().hash(&mut hasher);
    item.version().hash(&mut hasher);
    std::mem::discriminant(item).hash(&mut hasher);
    // Where it stands in a fold, whether the fold is open, and on its first
    // block the work row, which says what the work does while it runs.
    if let Some(fold) = pass.folds.get(item.id()) {
        fold.hash(&mut hasher);
        let keys = match fold {
            ItemFold::Row { key } => vec![(*key, false)],
            ItemFold::Block(block) => block
                .children
                .iter()
                .filter_map(|child| match child {
                    ChildFold::Work { key, starts } => Some((*key, *starts)),
                    ChildFold::Shown => None,
                })
                .collect(),
        };
        for (key, starts) in keys {
            pass.open(key).hash(&mut hasher);
            if starts && let Some(row) = pass.row(key) {
                row.hash_shown(&mut hasher);
            }
        }
    }
    if let TranscriptItem::Assistant { id, children, .. } = item {
        // What its texts' attach tags resolved to.
        for child in children {
            if let AssistantChild::Text { id: part, .. } = child {
                pass.hash_attachments(*part, &mut hasher);
            }
        }
        // The footer's inputs: metrics can land after the reply settles,
        // its icons once the run finishes, its revert once something comes
        // after it, and whether it is the newest.
        view.state.assistant_metrics.get(id).hash(&mut hasher);
        view.state
            .reply_point(*id)
            .map(|point| point.revertible())
            .hash(&mut hasher);
        (pass.latest_reply == Some(*id)).hash(&mut hasher);
        // Its texts are points to revert or fork at once its run finished.
        view.state
            .assistant_runs
            .get(id)
            .is_some_and(|run| view.state.run_finishes.contains_key(run))
            .hash(&mut hasher);
        view.state
            .interrupted_assistant_items
            .contains(id)
            .hash(&mut hasher);
        children.len().hash(&mut hasher);
        for child in children {
            child.version().hash(&mut hasher);
            match child {
                AssistantChild::Thinking { id: part, .. } => {
                    view.expanded.thinking(*part).hash(&mut hasher);
                    hash_thinking_status(view.state, *id, *part, &mut hasher);
                }
                AssistantChild::Tool { call_id } => pass.hash_tool(call_id, &mut hasher),
                AssistantChild::Text {
                    id: part, markdown, ..
                } => hash_no_reply(view, *id, *part, markdown.as_str(), &mut hasher),
                _ => {}
            }
        }
    }
    if let TranscriptItem::User { seq, .. } = item {
        (pass.latest_user == Some(*seq)).hash(&mut hasher);
        // A thread prompt's label names its owner, which can be renamed.
        thread_prompt_label(view, *seq).hash(&mut hasher);
    }
    // Every fold pushes the row of history at version 0 under the same id,
    // and a page can land before any pass sees it loading: what the row
    // reads next is in its key.
    if let TranscriptItem::History {
        before,
        skipped,
        older,
        loading,
        failed,
        ..
    } = item
    {
        (before, skipped, older, loading, failed).hash(&mut hasher);
    }
    if let Some(key) = block_key(item) {
        view.expanded.block(&key).hash(&mut hasher);
    }
    if let TranscriptItem::ProducerMessage { .. } = item {
        (view.minimum_level == EventLevel::Debug).hash(&mut hasher);
    }
    // A message from another agent names it the parent or not.
    if let TranscriptItem::ProducerMessage { .. } | TranscriptItem::AgentSessionMessage { .. } =
        item
    {
        view.state.parent_session.hash(&mut hasher);
    }
    // A compaction in progress counts its time and what waits behind it.
    if let TranscriptItem::Compacting { id, .. } = item {
        view.state
            .compacting_for(*id, view.now)
            .as_secs()
            .hash(&mut hasher);
        view.compaction_waits.hash(&mut hasher);
        view.names.revision().hash(&mut hasher);
    }
    // A compaction's divider says what the session's current model
    // continues from, by name.
    if let TranscriptItem::Compaction { .. } = item {
        view.state.current_model().hash(&mut hasher);
        view.names.revision().hash(&mut hasher);
    }
    // A failed compaction offers to compact again while it is the latest
    // and nothing runs.
    if let TranscriptItem::CompactionFailed { id, .. } = item {
        view.state.compaction_retry_offered(*id).hash(&mut hasher);
    }
    if let TranscriptItem::AgentBackgroundEnded { seq, ended_at, .. } = item {
        view.state
            .background_settling(*seq, *ended_at, view.now)
            .hash(&mut hasher);
    }
    if let TranscriptItem::Event { level, .. } = item {
        (*level >= view.minimum_level).hash(&mut hasher);
        if let Some(run) = pass.event_run(item) {
            run.hash(&mut hasher);
            view.expanded
                .block(&event_run_key(run.first))
                .hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// The item as HTML; `None` for a diagnostic row the level filter hides.
pub fn item_html(view: &TranscriptView<'_>, item: &TranscriptItem) -> Option<String> {
    item_html_in(view, item, None, None)
}

/// [`item_html`], knowing the newest user message's sequence and, for a
/// quiet diagnostic row, the run of them it stands in.
fn item_html_in(
    view: &TranscriptView<'_>,
    item: &TranscriptItem,
    latest_user: Option<u64>,
    run: Option<EventRun>,
) -> Option<String> {
    Some(match item {
        TranscriptItem::History {
            before,
            skipped,
            loading,
            failed,
            ..
        } => history_html(*before, *skipped, *loading, failed.as_deref()),
        TranscriptItem::User {
            id, markdown, seq, ..
        } => {
            // The task an agent delegated the session with is its parent's
            // first message, and shows as every later one does.
            if let Some((prompt, text)) = view.state.delegated_tasks.get(seq) {
                let key = block_key(item).unwrap_or_default();
                return Some(agent_bubble_html(
                    prompt,
                    text,
                    *id,
                    &key,
                    view.expanded.block(&key),
                ));
            }
            // Its files are cards under the bubble, as a reply's
            // attachments are; the bubble's text no longer names them.
            let files = view
                .state
                .user_files
                .get(seq)
                .map(|files| {
                    super::attachments::files_html(
                        files
                            .iter()
                            .map(super::attachments::CardFile::user_file)
                            .collect(),
                        super::attachments::FilesAt::UserMessage,
                    )
                })
                .unwrap_or_default();
            let bubble = message_bubble_html(markdown);
            let guest = view
                .state
                .guest_labels
                .get(seq)
                .map(|label| {
                    format!(
                        "<div class=\"mb-1 rounded-full bg-accent-soft px-2 py-0.5 text-xs text-accent\" data-guest-label>{} · via link</div>",
                        super::escape(label)
                    )
                })
                .unwrap_or_default();
            let thread = thread_prompt_label(view, *seq)
                .map(|label| {
                    format!(
                        "<div class=\"mb-1 rounded-full bg-sunken px-2 py-0.5 text-xs text-muted\" data-thread-prompt-label>{}</div>",
                        super::escape(&label)
                    )
                })
                .unwrap_or_default();
            format!(
                // Under the bubble, its icons, which show while a mouse is
                // over the row (style/main.css) and keep their room; a
                // touch screen long-presses the bubble instead.
                // When it was sent shows beside them, only while the mouse
                // is over it.
                "<div class=\"user-row flex flex-col items-end\" data-seq=\"{seq}\">{guest}{thread}<div class=\"user-message ml-auto flex w-fit max-w-[80%] flex-col items-end gap-1.5\" data-seq=\"{seq}\">{bubble}{files}</div><div class=\"flex items-center gap-2\">{}{}</div></div>",
                view.state
                    .item_time(*id)
                    .map(|at| format!(
                        "<span class=\"mt-0.5 text-xs text-muted tabular-nums\" data-hover-only>{}</span>",
                        sent_html(at, crate::clock::now())
                    ))
                    .unwrap_or_default(),
                point_actions_html(
                    "message",
                    &format!("data-seq=\"{seq}\""),
                    "-mr-1 justify-end",
                    latest_user == Some(*seq),
                    [
                        ("Copy message", true),
                        ("Revert to before this message, then edit it", true),
                        ("Edit in a new session from here", true),
                    ],
                ),
            )
        }
        TranscriptItem::Assistant {
            id,
            attribution,
            children,
            ..
        } => {
            let mut html = agent_header_html(&attribution.header(view.names));
            for child in children {
                html.push_str(&child_html(view, *id, child));
            }
            html.push_str(&reply_footer_html(view.state, *id, false).unwrap_or_default());
            format!("<div class=\"flex flex-col gap-1\">{html}</div>")
        }
        TranscriptItem::Event {
            id,
            level,
            text,
            repeat,
            ..
        } => {
            if *level < view.minimum_level {
                return None;
            }
            let (title, details) = cookie_agent_client_state::rows::event_title(text);
            let key = block_key(item).unwrap_or_default();
            let html = event_html(&EventRow {
                tone: match level {
                    EventLevel::Error => EventTone::Error,
                    EventLevel::Warning => EventTone::Warning,
                    EventLevel::Info => EventTone::Info,
                    EventLevel::Debug => EventTone::Debug,
                },
                title,
                details,
                prose: false,
                repeat: *repeat,
                expanded: view.expanded.block(&key),
                key: &key,
                copy: ("event", *id),
            });
            match run {
                None => html,
                Some(run) if run.at == 0 => event_run_html(view, run, &html),
                Some(_) => format!(
                    "<div class=\"ml-3.5 border-l border-line pl-1\" data-event-run-member>{html}</div>"
                ),
            }
        }
        TranscriptItem::Compacting {
            id,
            source,
            native,
            tokens,
            ..
        } => {
            let key = block_key(item).unwrap_or_default();
            compacting_html(
                view,
                &key,
                source,
                cookie_agent_client_state::rows::compacting_jobs(
                    source,
                    native.as_ref(),
                    view.state.compaction_summary_landed(*id),
                ),
                &cookie_agent_client_state::rows::compacting_meta(
                    *tokens,
                    view.state.compacting_for(*id, view.now),
                    view.compaction_waits,
                ),
            )
        }
        TranscriptItem::Compaction {
            commit,
            seq,
            failed_native,
            ..
        } => {
            let key = block_key(item).unwrap_or_default();
            compaction_html(view, &key, *seq, commit, failed_native.as_ref())
        }
        TranscriptItem::CompactionFailed {
            id, reason, tokens, ..
        } => {
            let note = cookie_agent_client_state::rows::compaction_failed_note(reason, *tokens);
            let retry = if view.state.compaction_retry_offered(*id) {
                divider_button(
                    "compaction-retry",
                    "",
                    icondata::LuRotateCcw,
                    "Retry",
                    "Compact the context again",
                )
            } else {
                String::new()
            };
            let pill = format!(
                "<span class=\"cx-pill bad\">{}<span class=\"cx-label\">Compaction failed</span></span>",
                svg(icondata::LuTriangleAlert, "")
            );
            let sub = format!(
                "<span class=\"cx-note\" title=\"{}\">{}</span>",
                escape(reason),
                escape(&note)
            );
            divider_html("failed", "", &pill, &retry, &sub, None)
        }
        TranscriptItem::AgentCompaction { summary, .. } => {
            let key = block_key(item).unwrap_or_default();
            let expanded = view.expanded.block(&key);
            let pill = format!(
                "<span class=\"cx-pill\">{}<span class=\"cx-label\">{}</span></span>",
                svg(icondata::LuShrink, ""),
                escape(AGENT_COMPACTION_HEADER)
            );
            let (sub, card) = match summary {
                Some(summary) => (
                    summary_link(&key, expanded, "Summary"),
                    expanded.then(|| summary_card(None, summary)),
                ),
                None => (
                    "<span class=\"cx-note\">The agent kept no summary</span>".to_owned(),
                    None,
                ),
            };
            divider_html("", &key, &pill, "", &sub, card.as_deref())
        }
        TranscriptItem::AgentSessionMessage { message, .. } => {
            if let Some(prompt) = cookie_agent_client_state::rows::session_message_bubble(
                message,
                view.state.parent_session,
            ) {
                let key = block_key(item).unwrap_or_default();
                return Some(agent_bubble_html(
                    &prompt,
                    &message.text,
                    item.id(),
                    &key,
                    view.expanded.block(&key),
                ));
            }
            let key = block_key(item).unwrap_or_default();
            if let Some(block) = cookie_agent_client_state::rows::session_message_block(
                message,
                view.state.parent_session,
            ) {
                return Some(message_block_html(
                    &block,
                    &MessageToggle::Block(&key),
                    view.expanded.block(&key),
                    "",
                    None,
                ));
            }
            let icon = if message.direction == AcpMessageDirection::Sent {
                icondata::LuArrowUp
            } else {
                icondata::LuInbox
            };
            collapsible(
                view.expanded.block(&key),
                &key,
                icon,
                &agent_session_message_summary(message),
                None,
                &message.text,
            )
        }
        TranscriptItem::AgentBackgroundEnded {
            seq,
            ended_at,
            ended,
            ..
        } => {
            let key = block_key(item).unwrap_or_default();
            collapsible(
                view.expanded.block(&key),
                &key,
                icondata::LuTerminal,
                &agent_background_ended_summary(
                    ended,
                    view.state.background_settling(*seq, *ended_at, view.now),
                ),
                Some(&agent_background_ended_details(ended, *ended_at)),
                ended.display.as_deref().unwrap_or_default(),
            )
        }
        TranscriptItem::PluginMessage { role, input, .. } => {
            let key = block_key(item).unwrap_or_default();
            let role = match role {
                ExtensionMessageRole::System => "system",
                ExtensionMessageRole::User => "user",
                ExtensionMessageRole::Assistant => "assistant",
                ExtensionMessageRole::Tool => "tool",
            };
            let header = format!(
                "plugin message ({role}, {} lines)",
                display_line_count(input)
            );
            collapsible(
                view.expanded.block(&key),
                &key,
                icondata::LuPuzzle,
                &header,
                None,
                input,
            )
        }
        // The files' header, and opened, the AGENTS.md turn as the model
        // reads it, its framing included.
        TranscriptItem::AgentMd { entries, text, .. } => {
            let key = block_key(item).unwrap_or_default();
            let lines: usize = entries
                .iter()
                .map(|entry| display_line_count(&entry.content))
                .sum();
            let files = match entries.as_slice() {
                [entry] => entry.source.as_str().to_owned(),
                _ => format!("{} files", entries.len()),
            };
            let header = format!("AGENTS.md · {files} ({lines} lines)");
            collapsible(
                view.expanded.block(&key),
                &key,
                icondata::LuBook,
                &header,
                None,
                text,
            )
        }
        // Input the engine added to the model's: collapsed to its header,
        // expanded to the text the model reads.
        TranscriptItem::ModelInput {
            kind, header, text, ..
        } => {
            use cookie_agent_client_state::model_input::ModelInputKind;
            let key = block_key(item).unwrap_or_default();
            let icon = match kind {
                ModelInputKind::ScopedAgentMd => icondata::LuBook,
                ModelInputKind::Memory => icondata::LuBrain,
                ModelInputKind::PromptBlocks => icondata::LuSquarePen,
                ModelInputKind::InheritedContext => icondata::LuCornerDownRight,
                ModelInputKind::Refresh => icondata::LuRefreshCw,
                ModelInputKind::ReasoningCut => icondata::LuScissors,
                ModelInputKind::ToolsAvailability => icondata::LuWrench,
            };
            let row = collapsible(view.expanded.block(&key), &key, icon, header, None, text);
            format!("<div data-model-input=\"{}\">{row}</div>", kind.as_str())
        }
        // A model's memory change: one line that opens the Memory view at
        // the memory (memory spec section 16.9.10).
        TranscriptItem::MemoryChange { change, url, .. } => {
            let url = escape(url);
            format!(
                "<div class=\"{NOTE}\" data-memory-change><button type=\"button\" data-action=\"open-memory\" data-memory-url=\"{url}\" title=\"Open it in Memory\" class=\"inline-flex min-h-11 items-center gap-1.5 rounded-md px-2 text-left hover:bg-hover active:bg-press\">{}<span>{}</span><span class=\"font-mono underline decoration-dotted underline-offset-2\">{url}</span></button></div>",
                svg(icondata::LuBrain, "opacity-70"),
                change.verb()
            )
        }
        TranscriptItem::SkillLoaded {
            name,
            source_path,
            args,
            rendered_body,
            ..
        } => {
            let key = block_key(item).unwrap_or_default();
            let header = format!(
                "skill loaded · {name} ({} lines)",
                display_line_count(rendered_body)
            );
            let mut detail = format!("source: {source_path}");
            if !args.is_empty() {
                detail.push_str(&format!("\narguments: {args}"));
            }
            collapsible(
                view.expanded.block(&key),
                &key,
                icondata::LuWandSparkles,
                &header,
                Some(&detail),
                rendered_body,
            )
        }
        TranscriptItem::AcpNotice { id, notice, .. } => {
            use cookie_agent_protocol::AcpNoticeSeverity;
            let key = block_key(item).unwrap_or_default();
            event_html(&EventRow {
                tone: match notice.severity {
                    AcpNoticeSeverity::Error => EventTone::Error,
                    AcpNoticeSeverity::Warning => EventTone::Warning,
                    AcpNoticeSeverity::Info | AcpNoticeSeverity::Unknown => EventTone::Info,
                },
                title: &notice.title,
                details: notice
                    .description
                    .as_deref()
                    .filter(|description| !description.trim().is_empty()),
                prose: true,
                repeat: 1,
                expanded: view.expanded.block(&key),
                key: &key,
                copy: ("notice", *id),
            })
        }
        TranscriptItem::Plan { entries, .. } => format!(
            "<div class=\"agent-plan rounded border-l-4 border-accent px-3 py-1\"><div class=\"mb-1 flex items-center gap-2 text-sm font-bold\">{}<span>Plan</span></div>{}</div>",
            svg(icondata::LuListChecks, "text-accent"),
            super::blocks::plan_html(entries)
        ),
        TranscriptItem::Goal {
            goal, activation, ..
        } => {
            if *activation {
                // The goal the user set, rebuilt from the activation event:
                // shown like a message, with no message menu.
                format!(
                    "<div class=\"goal-activation ml-auto max-w-[90%] rounded-xl px-3 py-2 text-sm whitespace-pre-wrap bg-raised shadow-[0_0_0_1px_var(--color-accent),0_0_0_4px_var(--color-accent-soft)]\">{}<span class=\"font-bold\">Goal:</span> {}</div>",
                    svg(icondata::LuTarget, "mr-1.5 text-accent"),
                    escape(&goal.objective)
                )
            } else {
                use crate::goal::{goal_progress, requirement_mark};

                let progress = goal_progress(&goal.requirements)
                    .map_or_else(String::new, |(done, total)| {
                        format!(" · {done}/{total} met")
                    });
                let requirements: String = goal
                    .requirements
                    .iter()
                    .map(|item| {
                        let (icon, label, tone) = requirement_mark(item.status);
                        format!(
                            "<div class=\"flex items-start gap-2 {NOTE}\">{}<span>{} · {label}</span></div>",
                            svg(icon, &format!("mt-0.5 {tone}")),
                            escape(&item.description)
                        )
                    })
                    .collect();
                let reason = goal.reason.as_ref().map_or_else(String::new, |reason| {
                    format!(
                        "<p class=\"{NOTE} whitespace-pre-wrap\">{}</p>",
                        escape(reason)
                    )
                });
                format!(
                    "<div class=\"goal-state-row rounded border-l-4 border-accent px-3 py-1\"><div class=\"flex items-start gap-2 text-sm whitespace-pre-wrap\">{}<span>{}</span></div><div class=\"{NOTE}\">status: {}{progress}</div>{reason}{requirements}</div>",
                    svg(icondata::LuTarget, "mt-1 text-accent"),
                    escape(&goal.objective),
                    goal_status_label(goal.status),
                )
            }
        }
        TranscriptItem::ProducerMessage {
            producer_owner,
            mode,
            body,
            summary,
            status,
            ..
        } => match status {
            // A claimed message is already in the running request, so it
            // shows before the response; pending and admitted ones do not
            // show yet, as in the TUI.
            ProducerMessageStatus::Pending | ProducerMessageStatus::Admitted => return None,
            ProducerMessageStatus::Claimed | ProducerMessageStatus::Consumed => {
                // Another agent's message shows as the user message it is
                // to the model, sent via that agent.
                if let Some(prompt) = cookie_agent_client_state::rows::producer_bubble(
                    producer_owner,
                    summary.as_deref(),
                    view.state.parent_session,
                ) {
                    let key = block_key(item).unwrap_or_default();
                    return Some(agent_bubble_html(
                        &prompt,
                        body,
                        item.id(),
                        &key,
                        view.expanded.block(&key),
                    ));
                }
                let key = block_key(item).unwrap_or_default();
                // Any other agent's message is a block of its own.
                if let Some(block) = cookie_agent_client_state::rows::received_message(
                    producer_owner,
                    summary.as_deref(),
                    view.state.parent_session,
                    body,
                ) {
                    return Some(message_block_html(
                        &block,
                        &MessageToggle::Block(&key),
                        view.expanded.block(&key),
                        "",
                        None,
                    ));
                }
                let state = if *status == ProducerMessageStatus::Claimed {
                    "claimed"
                } else {
                    "consumed"
                };
                let detail = format!(
                    "{} · {} · {state}",
                    producer_owner_label(producer_owner),
                    producer_mode_label(*mode)
                );
                collapsible(
                    view.expanded.block(&key),
                    &key,
                    icondata::LuInbox,
                    &producer_summary(producer_owner, *mode, summary.as_deref()),
                    Some(&detail),
                    body,
                )
            }
            ProducerMessageStatus::Discarded if view.minimum_level == EventLevel::Debug => {
                format!(
                    "<div class=\"{NOTE} font-mono\">{}</div>",
                    escape(&format!(
                        "producer message discarded · {} · {}",
                        producer_owner_label(producer_owner),
                        producer_mode_label(*mode)
                    ))
                )
            }
            ProducerMessageStatus::Discarded => return None,
        },
    })
}

/// A user message's bubble: its text as markdown, nothing for no text.
fn message_bubble_html(markdown: &cookie_agent_client_state::markdown::MarkdownDocument) -> String {
    if markdown.as_str().trim().is_empty() {
        return String::new();
    }
    format!(
        "<div class=\"min-w-0 max-w-full rounded-2xl rounded-tr-sm bg-sunken px-3 py-2\" data-bubble><div class=\"markdown\">{}</div></div>",
        document_html(markdown)
    )
}

/// A message the session's parent sent it (the row `item_id`): a user
/// message under the label of the agent it came via, which opens the
/// agent's session when the page knows it. It shows what the message says,
/// without its `<agent_message>` element; the hint on how to reply that
/// closes it folds under it, the block `key` opening it.
fn agent_bubble_html(
    prompt: &cookie_agent_client_state::rows::MessageBubble,
    text: &str,
    item_id: u64,
    key: &str,
    hint_open: bool,
) -> String {
    let label = escape(&prompt.label);
    let label = match prompt.sender {
        Some(session) => format!(
            "<button type=\"button\" data-action=\"open-session\" data-session=\"{session}\" class=\"mb-1 rounded-full bg-accent-soft px-2 py-0.5 text-xs text-accent hover:underline\" title=\"Open the agent's session\" data-bubble-source>{label}</button>"
        ),
        None => format!(
            "<div class=\"mb-1 rounded-full bg-accent-soft px-2 py-0.5 text-xs text-accent\" data-bubble-source>{label}</div>"
        ),
    };
    let (body, hint) = cookie_agent_client_state::rows::agent_message_parts(text);
    let markdown =
        cookie_agent_client_state::markdown::MarkdownDocument::new(body.to_owned()).finished();
    let hint = hint.map_or_else(String::new, |hint| {
        let chevron = svg(
            if hint_open {
                icondata::LuChevronDown
            } else {
                icondata::LuChevronRight
            },
            "text-[0.625rem] opacity-70",
        );
        let shown = if hint_open {
            let hint = cookie_agent_client_state::markdown::MarkdownDocument::new(hint.to_owned())
                .finished();
            format!(
                "<div class=\"markdown {NOTE}\" data-reply-hint>{}</div>",
                document_html(&hint)
            )
        } else {
            String::new()
        };
        format!(
            "<div class=\"mt-1 border-t border-line pt-1\"><button type=\"button\" data-action=\"toggle-block\" data-block-key=\"{}\" aria-expanded=\"{hint_open}\" class=\"inline-flex min-h-8 items-center gap-1 rounded-md px-1 {NOTE} hover:bg-hover active:bg-press\">{chevron}How to reply</button>{shown}</div>",
            escape(key)
        )
    });
    let bubble = if body.trim().is_empty() && hint.is_empty() {
        String::new()
    } else {
        format!(
            "<div class=\"min-w-0 max-w-full rounded-2xl rounded-tr-sm bg-sunken px-3 py-2\" data-bubble><div class=\"markdown\">{}</div>{hint}</div>",
            document_html(&markdown)
        )
    };
    format!(
        // Not a `user-row`: it is no point to revert or fork at. A touch
        // screen's long press on it opens a menu that copies it.
        "<div class=\"flex flex-col items-end\" data-agent-message=\"{item_id}\">{label}<div class=\"ml-auto flex w-fit max-w-[80%] flex-col items-end gap-1.5\">{bubble}</div></div>"
    )
}

/// What opens and folds a [`message_block_html`]: the tool call that sent
/// it, or a block key.
enum MessageToggle<'a> {
    Tool(&'a str),
    Block(&'a str),
}

/// A message between agents as a block of its own
/// (docs/site/sessions/index.md#messages-between-agents): `Message to …` or
/// `Message from …` and its first line, opening to the whole message.
/// `status` sits at the header's end; `failure` says why a send failed.
fn message_block_html(
    block: &cookie_agent_client_state::rows::MessageBlock,
    toggle: &MessageToggle<'_>,
    expanded: bool,
    status: &str,
    failure: Option<&str>,
) -> String {
    let toggle_attrs = match toggle {
        MessageToggle::Tool(call) => {
            format!("data-action=\"toggle-tool\" data-call=\"{}\"", escape(call))
        }
        MessageToggle::Block(key) => format!(
            "data-action=\"toggle-block\" data-block-key=\"{}\"",
            escape(key)
        ),
    };
    let chevron = svg(
        if expanded {
            icondata::LuChevronDown
        } else {
            icondata::LuChevronRight
        },
        "text-[0.625rem] opacity-60",
    );
    let icon = svg(
        if block.sent {
            icondata::LuSend
        } else {
            icondata::LuInbox
        },
        "text-accent",
    );
    let preview = if expanded {
        String::new()
    } else {
        format!(
            "<span class=\"min-w-0 flex-1 truncate text-muted\" data-message-preview>{}</span>",
            escape(block.preview())
        )
    };
    // A message sent to a handle opens the session the page's tree knows
    // by it.
    let target = match (block.peer, block.handle.as_deref()) {
        (Some(session), _) => Some(format!(
            "data-action=\"open-session\" data-session=\"{session}\""
        )),
        (None, Some(handle)) => Some(format!(
            "data-action=\"open-handle\" data-handle=\"{}\"",
            escape(handle)
        )),
        (None, None) => None,
    };
    let open = target.map_or_else(String::new, |target| {
        format!(
            "<button type=\"button\" {target} title=\"Open the agent's session\" aria-label=\"Open the agent's session\" class=\"inline-flex min-h-11 min-w-11 shrink-0 items-center justify-center rounded-lg {NOTE} hover:bg-hover active:bg-press\">{}</button>",
            svg(icondata::LuArrowUpRight, "")
        )
    });
    let mut html = format!(
        "<div class=\"rounded-[0.625rem] bg-raised ring-1 {}\" data-message-block=\"{}\" data-expanded=\"{expanded}\"><div class=\"flex items-center\"><button type=\"button\" {toggle_attrs} aria-expanded=\"{expanded}\" class=\"flex min-h-11 min-w-0 flex-1 items-center gap-2 rounded-lg px-2 py-1 text-left text-sm hover:bg-hover active:bg-press\">{chevron}{icon}<span class=\"shrink-0 font-medium\">{}</span>{preview}<span class=\"flex-1\"></span>{status}</button>{open}</div>",
        if failure.is_some() {
            "ring-bad/35 hover:ring-bad/50"
        } else {
            "ring-line hover:ring-line-2"
        },
        if block.sent { "sent" } else { "received" },
        escape(&block.title()),
    );
    if expanded {
        let markdown =
            cookie_agent_client_state::markdown::MarkdownDocument::new(block.text.clone())
                .finished();
        html.push_str(&format!(
            "<div class=\"border-t border-line px-3 py-2\" data-message-body><div class=\"markdown\">{}</div></div>",
            document_html(&markdown)
        ));
    }
    if let Some(failure) = failure {
        // Closed, the reason is its first line on one truncated row: a
        // reason can list every session of a long tree. Open, all of it.
        if expanded {
            html.push_str(&format!(
                "<div class=\"border-t border-line px-3 py-2 text-sm text-bad whitespace-pre-wrap break-words\" data-message-failure>{}</div>",
                escape(failure)
            ));
        } else {
            let first = failure.lines().next().unwrap_or_default();
            html.push_str(&format!(
                "<div class=\"truncate border-t border-line px-3 py-2 text-sm text-bad\" data-message-failure>{}</div>",
                escape(first)
            ));
        }
    }
    html.push_str("</div>");
    html
}

/// A `send_message` call as the message it sent: its status while it is
/// not done, and why it failed.
fn sent_message_html(
    view: &TranscriptView<'_>,
    tool: &ToolCallState,
    block: &cookie_agent_client_state::rows::MessageBlock,
) -> String {
    let mut status = String::new();
    if view.waiting_approval(tool) {
        status.push_str(&format!(
            "<span class=\"inline-flex shrink-0 items-center gap-1.5 rounded-md bg-warn-soft px-2 py-0.5 text-xs font-medium text-warn\">{}waiting for you</span>",
            svg(icondata::LuShield, "")
        ));
    } else if tool.status != ToolStatus::Completed {
        let mark = icons::tool_status(&tool.status, tool.backgrounded);
        status.push_str(&format!(
            "<span class=\"inline-flex h-5 shrink-0 items-center gap-1 text-xs {}\" title=\"{}\" data-tool-status>{}<span>{}</span></span>",
            mark.tone,
            mark.label,
            svg(mark.icon, if mark.spins { "animate-spin" } else { "" }),
            mark.label
        ));
    }
    let failure = tool
        .failure
        .as_deref()
        .or_else(|| (tool.status == ToolStatus::Failed).then_some("the message was not sent"));
    let id = tool.id.to_string();
    message_block_html(
        block,
        &MessageToggle::Tool(&id),
        view.expanded.tool(&tool.id),
        &status,
        failure,
    )
}

/// One part of an assistant reply as the page draws it, under the part's
/// own node.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PartHtml {
    /// The part's HTML, whole.
    Html(Arc<str>),
    /// Text: the HTML of each of its markdown blocks, in order. A settled
    /// block keeps its HTML (and the page its nodes) while the open tail
    /// after it streams.
    Markdown(Arc<[Arc<str>]>),
}

/// One transcript row as the page draws it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RowHtml {
    /// The row's HTML, whole.
    Html(Arc<str>),
    /// An assistant reply: its header, then each part under its ID, so a
    /// part that did not change keeps its node while a later one streams.
    Reply {
        /// The assistant block it draws: a long press on its text opens
        /// the menu of the reply the block is part of.
        block: u64,
        header: Arc<str>,
        parts: Arc<[(u64, PartHtml)]>,
        /// The parts that show as the work of an open fold, each with the
        /// block key of the fold's work row: the page pins the row while
        /// they show.
        work: Arc<FastMap<u64, Arc<str>>>,
    },
}

/// The transcript's rows: their IDs in order and each one's HTML. A row's
/// ID stays the same while its content changes.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Rows {
    /// Every row the view shows, mounted or not.
    pub order: Arc<[u64]>,
    /// The HTML of the mounted rows.
    pub html: Arc<FastMap<u64, RowHtml>>,
    /// The rows of `order` the page mounts
    /// (`docs/site/specs/web-transcript-virtualization.md`).
    pub mounted: std::ops::Range<usize>,
}

impl Rows {
    /// The IDs of the mounted rows.
    #[must_use]
    pub fn mounted_ids(&self) -> &[u64] {
        &self.order[self.mounted.clone()]
    }
}

/// The DOM ID of the transcript row whose ID is `id`.
pub fn row_element_id(id: u64) -> String {
    format!("row-{id:x}")
}

/// The DOM ID of the part `part` of the reply in row `row`.
/// The part ID of the text `text` of an assistant block, which its
/// element's ID ([`part_element_id`]) holds.
pub fn text_part_id(text: u64) -> u64 {
    foldhash::fast::FixedState::default().hash_one((0u8, text))
}

pub fn part_element_id(row: u64, part: u64) -> String {
    format!("part-{row:x}-{part:x}")
}

/// Whether HTML holds what the page fills in after drawing it: a code
/// block to highlight, a formula to typeset, a card of an asset or a stored
/// file to read, or a work row's machines to fit.
pub fn fills_in(html: &str) -> bool {
    html.contains("language-")
        || html.contains("data-math")
        || html.contains("data-asset")
        || html.contains("data-work-machines-fit")
}

/// The DOM IDs of the rows, and of the parts of replies, whose HTML changed
/// since `old` and holds something the page fills in after drawing it:
/// only those need looking into. What kept its HTML kept its nodes, filled
/// in already (the page compares HTML as it draws: by content, the same
/// text first by pointer). Text is left out: the page fills in each of its
/// markdown blocks as it adds it.
pub fn to_fill_in(old: &Rows, new: &Rows) -> Vec<String> {
    let mut found = Vec::new();
    for id in new.mounted_ids().iter().copied() {
        match (old.html.get(&id), new.html.get(&id)) {
            (Some(old), Some(new)) if old == new => {}
            (_, Some(RowHtml::Html(html))) => {
                if fills_in(html) {
                    found.push(row_element_id(id));
                }
            }
            (old, Some(RowHtml::Reply { parts, .. })) => {
                let old = match old {
                    Some(RowHtml::Reply { parts, .. }) => parts
                        .iter()
                        .map(|(part, html)| (*part, html))
                        .collect::<FastMap<_, _>>(),
                    _ => FastMap::default(),
                };
                for (part, html) in parts.iter() {
                    let fills = match html {
                        PartHtml::Html(html) => {
                            !matches!(old.get(part), Some(PartHtml::Html(old)) if old == html)
                                && fills_in(html)
                        }
                        // A text's attachment cards fill in once drawn too;
                        // its code and math it fills in as it adds each
                        // block.
                        PartHtml::Markdown(blocks) => {
                            !matches!(old.get(part), Some(PartHtml::Markdown(old)) if old == blocks)
                                && blocks.iter().any(|block| block.contains("data-asset"))
                        }
                    };
                    if fills {
                        found.push(part_element_id(id, *part));
                    }
                }
            }
            (_, None) => {}
        }
    }
    found
}

/// What the last pass drew, by content key, so a row or part whose key did
/// not change is not drawn again. Each pass keeps only what it used.
#[derive(Debug, Default)]
pub struct RowCache {
    rows: FastMap<u64, CachedRow>,
    parts: FastMap<u64, PartHtml>,
    /// Rows and parts drawn anew since the cache was made, for tests that
    /// check what a change draws again.
    pub drawn: u64,
}

#[derive(Debug)]
struct CachedRow {
    html: RowHtml,
    /// The content keys of a reply's parts, kept while the reply is.
    parts: Vec<u64>,
}

/// The ID of the row the system prompt and tools are pinned in.
fn pinned_row_id(session_id: cookie_agent_protocol::SessionId) -> u64 {
    foldhash::fast::FixedState::default().hash_one(("pinned", session_id))
}

/// A row's ID: its item's, which item kinds share, in its session.
fn row_id(view: &TranscriptView<'_>, item: &TranscriptItem) -> u64 {
    item_row_id(view.session_id, item)
}

/// The ID of the row that shows `item` of session `session_id`.
pub fn item_row_id(session_id: cookie_agent_protocol::SessionId, item: &TranscriptItem) -> u64 {
    foldhash::fast::FixedState::default().hash_one((
        session_id,
        std::mem::discriminant(item),
        item.id(),
    ))
}

/// A reply part's ID within its reply: its segment, call, or committed
/// content index; the rest by position.
fn part_id(child: &AssistantChild, index: usize) -> u64 {
    let state = foldhash::fast::FixedState::default();
    match child {
        AssistantChild::Text { id, .. } => text_part_id(*id),
        AssistantChild::Thinking { id, .. } => state.hash_one((1u8, id)),
        AssistantChild::Tool { call_id } => state.hash_one((2u8, call_id)),
        AssistantChild::CommittedTool {
            turn_seq,
            content_index,
            ..
        } => state.hash_one((3u8, turn_seq, content_index)),
        AssistantChild::MediaFile {
            turn_seq,
            content_index,
            ..
        } => state.hash_one((4u8, turn_seq, content_index)),
        AssistantChild::Attribution { .. } => state.hash_one((5u8, index)),
        AssistantChild::Notice { .. } => state.hash_one((6u8, index)),
    }
}

/// A key that changes whenever the part's HTML would.
fn part_key(pass: &Pass<'_, '_>, item_id: u64, child: &AssistantChild) -> u64 {
    let view = pass.view;
    let mut hasher = foldhash::fast::FixedState::default().build_hasher();
    // Segment and turn numbers repeat across sessions.
    view.session_id.hash(&mut hasher);
    pass.homes.hash(&mut hasher);
    std::mem::discriminant(child).hash(&mut hasher);
    match child {
        // A folded thinking block shows only its header, whatever streams
        // into it.
        AssistantChild::Thinking { id, version, .. } => {
            let open = view.expanded.thinking(*id);
            (id, open).hash(&mut hasher);
            hash_thinking_status(view.state, item_id, *id, &mut hasher);
            if open {
                version.hash(&mut hasher);
            }
        }
        AssistantChild::Tool { call_id } => pass.hash_tool(call_id, &mut hasher),
        // The rest show what they hold, which does not change.
        AssistantChild::Text {
            id,
            version,
            markdown,
        } => {
            (id, version).hash(&mut hasher);
            hash_no_reply(view, item_id, *id, markdown.as_str(), &mut hasher);
            if pass.names_assets(markdown) {
                pass.handles_key.hash(&mut hasher);
            }
            pass.hash_attachments(*id, &mut hasher);
        }
        AssistantChild::CommittedTool {
            turn_seq,
            content_index,
            name,
        } => (turn_seq, content_index, name.as_str()).hash(&mut hasher),
        AssistantChild::MediaFile {
            turn_seq,
            content_index,
            ..
        } => (turn_seq, content_index).hash(&mut hasher),
        AssistantChild::Attribution { resolved_model } => {
            view.names
                .selection_label(&resolved_model.selection)
                .hash(&mut hasher);
        }
        AssistantChild::Notice { text } => text.hash(&mut hasher),
    }
    hasher.finish()
}

/// The transcript's rows: the pinned row (`pinned`, from [`pinned_rows`])
/// first, then every item the view shows. Rows and parts whose content
/// key is in `cache` reuse its HTML.
pub fn transcript_rows(
    view: &TranscriptView<'_>,
    pinned: Option<String>,
    cache: &mut RowCache,
) -> Rows {
    window_rows(view, pinned, cache, None)
}

/// Whether `item` draws no row at all: a diagnostic row the level filter
/// hides, or another agent's message not shown yet.
fn draws_nothing(view: &TranscriptView<'_>, item: &TranscriptItem) -> bool {
    match item {
        TranscriptItem::Event { level, .. } => *level < view.minimum_level,
        TranscriptItem::ProducerMessage { status, .. } => matches!(
            status,
            ProducerMessageStatus::Pending | ProducerMessageStatus::Admitted
        ),
        _ => false,
    }
}

/// [`transcript_rows`], drawing only the rows `window` mounts (every row
/// without one): the rest are only placed in the order, so a change costs
/// the rows on the page, not the session's length.
pub fn window_rows(
    view: &TranscriptView<'_>,
    pinned: Option<String>,
    cache: &mut RowCache,
    window: Option<&crate::transcript_window::Window>,
) -> Rows {
    let pass = Pass::new(view);
    // The context line holds the first run's memory.
    let opening = pinned
        .is_some()
        .then(|| opening_memory(view.state).map(TranscriptItem::id))
        .flatten();
    // Every row shown, in order, its item with it (none for the pinned row).
    let mut order = Vec::with_capacity(view.state.transcript.len() + 1);
    let mut items = Vec::with_capacity(view.state.transcript.len() + 1);
    let mut seen = fast_set(view.state.transcript.len() + 1);
    if pinned.is_some() {
        let id = pinned_row_id(view.session_id);
        order.push(id);
        items.push(None);
        seen.insert(id);
    }
    for item in &view.state.transcript {
        if pass.hidden(item) || Some(item.id()) == opening || draws_nothing(view, item) {
            continue;
        }
        let id = row_id(view, item);
        if seen.insert(id) {
            order.push(id);
            items.push(Some(item));
        }
    }
    let mounted = window.map_or(0..order.len(), |window| window.range(&order));
    let mut rows = fast_map(cache.rows.len());
    let mut parts = fast_map(cache.parts.len());
    let mut html = fast_map(mounted.len());
    for index in mounted.clone() {
        let id = order[index];
        let Some(item) = items[index] else {
            if let Some(pinned) = &pinned {
                html.insert(id, RowHtml::Html(Arc::from(pinned.as_str())));
            }
            continue;
        };
        let key = item_key_in(&pass, item);
        let row = match cache.rows.remove(&key) {
            Some(row) => {
                for key in &row.parts {
                    if let Some(part) = cache.parts.get(key) {
                        parts.insert(*key, part.clone());
                    }
                }
                row
            }
            None => {
                let row = match item {
                    TranscriptItem::Assistant {
                        id,
                        attribution,
                        children,
                        ..
                    } => {
                        let ReplyParts {
                            parts: reply,
                            work,
                            keys,
                        } = reply_parts(&pass, *id, children, cache, &mut parts);
                        // A folded run's later blocks go on under its first
                        // block's header.
                        let headless = pass.block_fold(*id).is_some_and(|fold| !fold.first);
                        CachedRow {
                            html: RowHtml::Reply {
                                block: *id,
                                header: Arc::from(if headless {
                                    String::new()
                                } else {
                                    agent_header_html(&attribution.header(view.names))
                                }),
                                parts: reply,
                                work: Arc::new(work),
                            },
                            parts: keys,
                        }
                    }
                    TranscriptItem::History {
                        older: Some(older),
                        loading,
                        failed,
                        ..
                    } if matches!(pass.folds.get(item.id()), Some(ItemFold::Row { key }) if !pass.open(*key)) => {
                        CachedRow {
                            html: RowHtml::Html(Arc::from(history_html(
                                *older,
                                None,
                                *loading,
                                failed.as_deref(),
                            ))),
                            parts: Vec::new(),
                        }
                    }
                    _ => match item_html_in(view, item, pass.latest_user, pass.event_run(item)) {
                        Some(html) => CachedRow {
                            // A row shown inside an open fold's work is
                            // part of it, for the pinned row.
                            html: RowHtml::Html(Arc::from(match pass.folds.get(item.id()) {
                                Some(ItemFold::Row { key }) => format!(
                                    "<div data-work-in=\"{}\" data-work-row>{html}</div>",
                                    work_key(*key)
                                ),
                                _ => html,
                            })),
                            parts: Vec::new(),
                        },
                        None => continue,
                    },
                };
                cache.drawn += 1;
                row
            }
        };
        html.insert(id, row.html.clone());
        rows.insert(key, row);
    }
    cache.rows = rows;
    cache.parts = parts;
    Rows {
        order: order.into(),
        html: Arc::new(html),
        mounted,
    }
}

/// A reply's parts as [`reply_parts`] draws them.
struct ReplyParts {
    /// Each part under its ID, then the reply's footer when it has one.
    parts: Arc<[(u64, PartHtml)]>,
    /// The block key of the open fold each part shown as work belongs to.
    work: FastMap<u64, Arc<str>>,
    /// The parts' content keys.
    keys: Vec<u64>,
}

/// A reply's parts. Parts whose key is in `cache` reuse its HTML; every
/// part drawn lands in `used`.
fn reply_parts(
    pass: &Pass<'_, '_>,
    item_id: u64,
    children: &[AssistantChild],
    cache: &mut RowCache,
    used: &mut FastMap<u64, PartHtml>,
) -> ReplyParts {
    let mut seen: FastSet<u64> =
        HashSet::with_capacity_and_hasher(children.len(), foldhash::fast::FixedState::default());
    let mut keys = Vec::with_capacity(children.len());
    let fold = pass.block_fold(item_id);
    let mut parts = Vec::with_capacity(children.len() + 2);
    let mut work = fast_map(0);
    // Each fold's work row draws where its work starts.
    let place = |index: usize| {
        fold.and_then(|fold| fold.children.get(index).copied())
            .unwrap_or(ChildFold::Shown)
    };
    let shown = |index: usize, child: &AssistantChild| match place(index) {
        ChildFold::Shown => true,
        ChildFold::Work { key, .. } => {
            pass.open(key)
                || matches!(child, AssistantChild::Tool { call_id } if pass.waiting.contains(call_id))
        }
    };
    let footer = fold.is_none_or(|fold| fold.last);
    for (index, child) in children.iter().enumerate() {
        if let ChildFold::Work { key, starts: true } = place(index)
            && let Some(row) = pass.row(key)
        {
            let open = pass.open(key);
            parts.push((
                foldhash::fast::FixedState::default().hash_one((8u8, key)),
                PartHtml::Html(Arc::from(work_row_html(
                    key,
                    &row,
                    open,
                    pass.view.machines,
                ))),
            ));
            // The media the work saw, under its row while it is folded: a
            // part of its own, which draws again only as the media change,
            // not as a live row's time ticks.
            if !open && !row.summary.seen.is_empty() {
                parts.push((
                    foldhash::fast::FixedState::default().hash_one((9u8, key)),
                    PartHtml::Html(Arc::from(seen_strip_html(pass.view, key, &row.summary))),
                ));
            }
        }
        if shown(index, child) {
            parts.push({
                let mut id = part_id(child, index);
                if !seen.insert(id) {
                    id = foldhash::fast::FixedState::default().hash_one((id, index));
                    seen.insert(id);
                }
                if let ChildFold::Work { key, .. } = place(index)
                    && pass.open(key)
                {
                    work.insert(id, Arc::from(work_key(key)));
                }
                let key = part_key(pass, item_id, child);
                let html = match used.get(&key).or_else(|| cache.parts.get(&key)) {
                    Some(html) => html.clone(),
                    None => match child {
                        AssistantChild::Text { id, markdown, .. } => {
                            // A silent reply is one folded row.
                            if let Some(note) = transcript_mode::no_reply_note(
                                pass.view.state,
                                item_id,
                                *id,
                                markdown.as_str(),
                            ) {
                                cache.drawn += 1;
                                PartHtml::Html(Arc::from(no_reply_html(pass.view, *id, note)))
                            } else {
                                // Each block is drawn once, and kept with its
                                // block.
                                pass.text_html(*id, markdown)
                            }
                        }
                        _ => {
                            cache.drawn += 1;
                            PartHtml::Html(Arc::from(child_html(pass.view, item_id, child)))
                        }
                    },
                };
                used.insert(key, html.clone());
                keys.push(key);
                (id, html)
            });
            if let AssistantChild::Text { id, markdown, .. } = child
                && copy_icon(pass.view.state, item_id, children, index, footer)
                && !markdown.as_str().trim().is_empty()
                && transcript_mode::no_reply_note(pass.view.state, item_id, *id, markdown.as_str())
                    .is_none()
            {
                // Its HTML depends on the IDs and whether the text is a
                // point to revert or fork at: drawn once, and kept.
                let cut = pass.view.state.text_point(item_id, *id).is_some();
                let key = foldhash::fast::FixedState::default().hash_one((10u8, item_id, *id, cut));
                let html = used
                    .get(&key)
                    .or_else(|| cache.parts.get(&key))
                    .cloned()
                    .unwrap_or_else(|| {
                        PartHtml::Html(Arc::from(text_actions_html(item_id, *id, cut)))
                    });
                used.insert(key, html.clone());
                keys.push(key);
                parts.push((
                    foldhash::fast::FixedState::default().hash_one((10u8, *id)),
                    html,
                ));
            }
        }
    }
    // Drawn with its row, whose key holds what it shows; folded, only on a
    // fold's last block.
    if let Some(footer) = footer
        .then(|| reply_footer_html(pass.view.state, item_id, pass.latest_reply == Some(item_id)))
        .flatten()
    {
        parts.push((
            foldhash::fast::FixedState::default().hash_one(7u8),
            PartHtml::Html(Arc::from(footer)),
        ));
    }
    ReplyParts {
        parts: parts.into(),
        work,
        keys,
    }
}

/// The reduced mode's row for a block's work: `Worked for 1m 23s · 7 tool
/// calls`, a failed count in the warning colour, and while it works what
/// it does now. A click opens and folds the work.
fn work_row_html(
    key: WorkKey,
    row: &transcript_mode::WorkRow,
    open: bool,
    machines: &MachineLabels,
) -> String {
    let summary = &row.summary;
    // A finished row names the machines its work touched; when their names
    // would cut its label, the page merges them to their dots and count
    // (`badges::fit_work_machines`).
    let touched = if summary.live {
        String::new()
    } else {
        let (shown, more) = machines.work_row(&summary.runtimes);
        if shown.is_empty() {
            String::new()
        } else {
            let more_badge = if more > 0 {
                format!("<span class=\"text-xs\">+{more}</span>")
            } else {
                String::new()
            };
            let names = shown
                .iter()
                .map(|label| {
                    format!(
                        "<span class=\"inline-flex min-w-0 items-center gap-1.5 font-mono text-xs\" title=\"{}\">{}{}</span>",
                        escape(&label.name),
                        machine_dot(label),
                        machine_name(label)
                    )
                })
                .collect::<String>();
            // Merged as the composer's workspace chip shows its runtimes:
            // their dots side by side, then the count.
            let dots = shown
                .iter()
                .map(|label| machine_dot(label))
                .collect::<String>();
            let count = shown.len() + more;
            let count = if count > 1 {
                format!("<span class=\"text-xs whitespace-nowrap\">{count} machines</span>")
            } else {
                String::new()
            };
            let mut named = shown
                .iter()
                .map(|label| label.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            if more > 0 {
                named.push_str(&format!(" and {more} more"));
            }
            format!(
                "<span class=\"inline-flex shrink-0\" data-work-machines-fit><span class=\"inline-flex items-center gap-2.5\" data-work-machines>{names}{more_badge}</span><span class=\"inline-flex items-center gap-1.5\" title=\"{named}\" data-work-machines-merged hidden><span class=\"inline-flex shrink-0 items-center gap-0.5\">{dots}</span>{count}<span class=\"sr-only\">{named}</span></span></span>",
                named = escape(&named),
            )
        }
    };
    let block = work_key(key);
    let chevron = if open {
        icondata::LuChevronDown
    } else {
        icondata::LuChevronRight
    };
    let failed = summary
        .failed_label()
        .map(|failed| {
            format!(
                "<span class=\"shrink-0 whitespace-nowrap text-accent\" data-work-failed>{}</span>",
                escape(&failed)
            )
        })
        .unwrap_or_default();
    // A live row counts its calls on its call line, so its label stays the
    // time alone.
    let (label_failed, line_failed) = if summary.live {
        (String::new(), failed)
    } else {
        (failed, String::new())
    };
    // The media its calls returned, after the calls (and a live row's time).
    let label_seen = summary
        .seen_label()
        .map(|seen| {
            format!(
                "<span class=\"min-w-0 truncate\" data-work-seen>{}</span>",
                escape(&seen)
            )
        })
        .unwrap_or_default();
    // What it last said, then its last call, a little smaller. Each line is
    // keyed by its text: a new one is a new node, which settles in
    // (`.work-line`), while the label's ticking time keeps the nodes.
    let line_key = |text: &str| foldhash::fast::FixedState::default().hash_one(text);
    let lines = row
        .lines
        .as_ref()
        .map(|lines| {
            let text = lines
                .text
                .as_deref()
                .map(|text| {
                    format!(
                        "<span class=\"work-line block min-w-0 truncate pl-5 text-sm text-muted/85\" data-key=\"t{:x}\" data-work-text>{}</span>",
                        line_key(text),
                        escape(text)
                    )
                })
                .unwrap_or_default();
            // The call running now, or while none runs the calls so far.
            // One waiting for the user's approval says so in words, its
            // command as inline code (UX review #8, #20).
            let waiting = matches!(
                lines.wait,
                Some(cookie_agent_client_state::transcript_mode::ToolWait::User)
            );
            let tool = match lines.tool.as_deref() {
                Some(tool) if waiting => format!(
                    "<span class=\"work-line flex min-w-0 items-center gap-1.5 pl-5 {NOTE}\" data-key=\"c{:x}\" data-work-tool data-work-waiting=\"approval\"><span class=\"opacity-75\" aria-hidden=\"true\">↳</span>{}<span class=\"shrink-0\">waiting for your approval</span><span class=\"opacity-50\" aria-hidden=\"true\">·</span><span class=\"min-w-0 truncate\">{}</span></span>",
                    line_key(tool),
                    svg(icondata::LuShield, "shrink-0 text-warn"),
                    command_html(tool)
                ),
                Some(tool) => format!(
                    "<span class=\"work-line flex min-w-0 items-center gap-1.5 pl-5 font-mono {NOTE} opacity-75\" data-key=\"c{:x}\" data-work-tool><span aria-hidden=\"true\">↳</span>{}<span class=\"min-w-0 truncate\">{}</span></span>",
                    line_key(tool),
                    lines
                        .tool_runtime
                        .as_ref()
                        .and_then(|runtime| machines.runtime(runtime))
                        .map(|label| format!(
                            "<span class=\"inline-flex shrink-0 items-center gap-1.5\" title=\"{}\" data-work-machine>{}{}</span><span class=\"opacity-50\" aria-hidden=\"true\">·</span>",
                            escape(&label.name),
                            machine_dot(label),
                            machine_name(label)
                        ))
                        .unwrap_or_default(),
                    escape(tool)
                ),
                None => {
                    let calls = summary.calls_label();
                    format!(
                        "<span class=\"work-line flex min-w-0 items-center gap-1.5 pl-5 {NOTE}\" data-key=\"n{:x}\" data-work-calls><span class=\"opacity-75\" aria-hidden=\"true\">↳</span><span class=\"min-w-0 truncate opacity-75\">{}</span>{line_failed}</span>",
                        line_key(&calls),
                        escape(&calls)
                    )
                }
            };
            format!("<span class=\"flex min-w-0 flex-col gap-0.5\" data-work-now>{text}{tool}</span>")
        })
        .unwrap_or_default();
    // A live row spins in place of the trailing working row, which the page
    // hides while the run's latest work is this row's.
    let spinner = if summary.live {
        svg(icondata::LuLoaderCircle, "animate-spin text-accent")
    } else {
        String::new()
    };
    // Open, the row keeps the hover's colour, so it is easy to find and
    // fold again, and the page pins a copy of it to the top while its work
    // (`[data-work-in]`) scrolls past. Its hover and press are opaque, so
    // the pinned copy hides the work scrolling under it.
    let (open_attribute, surface) = if open {
        (
            " data-open",
            "rounded-lg bg-surface text-fg-2 hover:bg-[color-mix(in_srgb,var(--color-fg)_4.5%,var(--color-surface))] active:bg-[color-mix(in_srgb,var(--color-fg)_8%,var(--color-surface))]",
        )
    } else {
        ("", "rounded-lg hover:bg-hover active:bg-press")
    };
    format!(
        "<div class=\"collapsible-row\" data-work=\"{}\" data-block-key=\"{block}\"{open_attribute}><button type=\"button\" data-action=\"toggle-block\" data-block-key=\"{block}\" aria-expanded=\"{open}\" class=\"flex min-h-11 w-full min-w-0 flex-col justify-center gap-0.5 {surface} px-2 py-1 text-left text-sm text-muted\"><span class=\"flex min-w-0 items-center gap-2\">{}{spinner}<span class=\"min-w-0 truncate\" data-work-label>{}</span>{label_failed}{label_seen}{touched}</span>{lines}</button></div>",
        if summary.live { "live" } else { "done" },
        svg(chevron, "text-[0.625rem] opacity-70"),
        escape(&summary.label()),
    )
}

/// The strip of the media a folded work row's calls returned to the agent
/// (`docs/site/specs/folded-media.md` section 4), under the row: a 64 px
/// thumbnail each, in call order, which the page fills as the row nears
/// the view (`data-asset-view="seen"`, `crate::assets`). It is one line:
/// the page hides the thumbnails that do not fit and shows how many in the
/// `+N` tile (`crate::assets::fit_seen`), the newest kept in view while the
/// work goes on; on a phone the strip scrolls sideways instead. Each
/// thumbnail keeps its node while its place and file stay (`data-keep`),
/// so a live row's strip does not fill again as a new one joins it, and a
/// new one rises in.
fn seen_strip_html(
    view: &TranscriptView<'_>,
    key: WorkKey,
    summary: &transcript_mode::WorkSummary,
) -> String {
    use cookie_agent_client_state::transcript_mode::SeenKind;
    let mut tiles = String::new();
    // Each kind's files so far, for the names of unnamed ones.
    let mut ordinals = [0usize; 3];
    // The pictures and videos so far, which the media viewer steps through.
    let mut deck = 0usize;
    for (position, seen) in summary.seen.iter().enumerate() {
        let kind = seen.kind();
        let slot = match kind {
            SeenKind::Image => 0,
            SeenKind::Video => 1,
            SeenKind::Pdf => 2,
        };
        ordinals[slot] += 1;
        let label = seen.label(ordinals[slot]);
        let header = view
            .state
            .tools
            .get(&seen.call_id)
            .map_or_else(|| seen.header.clone(), |tool| tool_header_text(view, tool));
        let artifact = &seen.artifact;
        let index = match kind {
            SeenKind::Pdf => String::new(),
            _ => {
                deck += 1;
                format!(" data-index=\"{}\"", deck - 1)
            }
        };
        let (icon, overlay, open) = match kind {
            SeenKind::Image => (icondata::LuImage, String::new(), "cursor-zoom-in"),
            SeenKind::Video => (
                icondata::LuFilm,
                format!(
                    "<span class=\"pointer-events-none absolute inset-0 flex items-center justify-center\" data-seen-play hidden>{}</span>",
                    svg(icondata::LuCirclePlay, "text-2xl text-white/90 drop-shadow")
                ),
                "cursor-zoom-in",
            ),
            SeenKind::Pdf => (
                icondata::LuFileText,
                "<span class=\"pointer-events-none absolute right-1 bottom-1 rounded bg-black/60 px-1 font-mono text-[0.625rem] leading-4 text-white\" data-seen-pdf>PDF</span>".to_owned(),
                "cursor-pointer",
            ),
        };
        let (not_shown, badge) = match &seen.not_shown {
            Some(reason) => (
                format!(" data-seen-not-shown=\"{}\"", escape(reason)),
                format!(
                    "<span class=\"absolute top-1 left-1 z-20 inline-flex size-5 items-center justify-center rounded-full bg-black/60 text-[0.6875rem] text-white\" title=\"Not shown to the model: {}\" data-seen-unseen>{}</span>",
                    escape(reason),
                    svg(icondata::LuEyeOff, "")
                ),
            ),
            None => (String::new(), String::new()),
        };
        let aria = match kind {
            SeenKind::Pdf => format!("Open {label} beside the chat"),
            _ => format!("Open {label}"),
        };
        let tooltip = match &seen.not_shown {
            Some(reason) => format!("{header} · not shown to the model: {reason}"),
            None => header.clone(),
        };
        tiles.push_str(&format!(
            "<span class=\"seen-tile{rise} relative flex h-16 shrink-0 overflow-hidden rounded-lg bg-sunken shadow-[0_0_0_1px_var(--color-line)] transition-shadow hover:shadow-[0_0_0_2px_var(--color-accent)] focus-within:shadow-[0_0_0_2px_var(--color-accent)]\" data-key=\"{position}-{sha8}\" data-keep data-seen-tile data-asset=\"artifact\" data-asset-sha=\"{sha}\" data-artifact-sha=\"{sha}\" data-artifact-bytes=\"{bytes}\" data-asset-name=\"{name}\" data-asset-title=\"{title}\" data-asset-type=\"{media_type}\" data-asset-view=\"seen\"{index} data-seen-call=\"{call}\" data-seen-header=\"{header}\"{not_shown}><span class=\"flex h-16 w-16 items-center justify-center text-xl text-muted\" data-asset-body>{icon}</span>{overlay}{badge}<button type=\"button\" data-action=\"asset-seen\" class=\"absolute inset-0 z-10 rounded-lg {open} focus-visible:outline-none\" aria-label=\"{aria}\" title=\"{tooltip}\"></button></span>",
            rise = if summary.live { " seen-rise" } else { "" },
            sha8 = escape(artifact.sha256.get(..8).unwrap_or(&artifact.sha256)),
            sha = escape(&artifact.sha256),
            bytes = artifact.byte_length,
            name = escape(artifact.filename.as_deref().unwrap_or(&label)),
            title = escape(&label),
            media_type = escape(&artifact.media_type),
            call = escape(&seen.call_id.to_string()),
            header = escape(&header),
            icon = svg(icon, ""),
            aria = escape(&aria),
            tooltip = escape(&tooltip),
        ));
    }
    // While the work goes on the oldest go into the tile, before the
    // newest; once it ended the last ones, after the first.
    let more_order = if summary.live { " order-first" } else { "" };
    format!(
        "<div class=\"pt-1 pb-0.5 pl-7\" data-seen-row><div class=\"seen-strip flex min-w-0 gap-2 overflow-hidden\" data-seen-strip data-block-key=\"{block}\"{live}>{tiles}<button type=\"button\" data-action=\"asset-seen-more\" data-seen-more hidden class=\"flex h-16 min-w-14 shrink-0 items-center justify-center rounded-lg bg-sunken px-2 text-sm text-muted shadow-[0_0_0_1px_var(--color-line)] hover:text-fg hover:shadow-[0_0_0_2px_var(--color-accent)]{more_order}\"></button></div></div>",
        block = work_key(key),
        live = if summary.live { " data-seen-live" } else { "" },
    )
}

/// A reply's header: the agent, then its model, `primary • GPT-5`, the
/// agent's name the stronger.
fn agent_header_html(header: &str) -> String {
    let (agent, model) = header.split_once(" • ").unwrap_or((header, ""));
    format!(
        "<div class=\"flex min-w-0 items-center gap-2 text-xs text-muted\" data-agent-header><span class=\"inline-flex h-[1.125rem] w-[1.125rem] shrink-0 items-center justify-center rounded-md bg-accent text-[0.625rem] text-on-accent\" aria-hidden=\"true\">{}</span><span class=\"truncate font-medium text-fg-2\">{}</span><span class=\"truncate\">{}</span></div>",
        svg(icondata::LuSparkles, ""),
        escape(agent),
        escape(model),
    )
}

/// The line that closes a reply, as the TUI's footer reads: its generation
/// speed, the context it left, its cost, and whether it was interrupted.
/// The last block of a finished run always has one, with the icons that
/// copy, revert to, and fork from the reply (`latest`: the newest
/// reply's); a touch screen long-presses the reply's text instead.
fn reply_footer_html(state: &SessionState, item_id: u64, latest: bool) -> Option<String> {
    let interrupted = state.interrupted_assistant_items.contains(&item_id);
    // Only a round's final reply has the line and the icons: not a block
    // inside a run, a run still going, or a silent reply.
    let Some(point) = state
        .reply_point(item_id)
        .filter(|_| !silent_reply(state, item_id))
    else {
        return interrupted.then(|| {
            "<div class=\"text-xs text-muted tabular-nums\" data-reply-footer><span>interrupted</span></div>"
                .to_owned()
        });
    };
    let mut text = [
        state
            .item_time(item_id)
            .map(|at| sent_html(at, crate::clock::now())),
        cookie_agent_client_state::reply::assistant_metrics(state, item_id)
            .map(|metrics| escape(&metrics).to_string()),
        interrupted.then(|| "interrupted".to_owned()),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    if !text.is_empty() {
        text = format!("<span>{text}</span>");
    }
    let revertible = point.revertible();
    Some(format!(
        "<div class=\"flex flex-col items-start\" data-reply-footer><div class=\"flex min-h-5 items-center gap-1 text-xs text-muted tabular-nums\">{text}</div>{}</div>",
        point_actions_html(
            "reply",
            &format!("data-item=\"{item_id}\""),
            "-ml-1.5",
            latest,
            [
                ("Copy reply", true),
                (
                    if revertible {
                        "Revert to the end of this reply"
                    } else {
                        "Nothing after this reply to revert"
                    },
                    revertible,
                ),
                ("Fork a new session from this reply", true),
            ],
        ),
    ))
}

/// Whether the reply that ends with the assistant block `item_id` is a
/// silent one: its last text shows as a silent reply's row.
fn silent_reply(state: &SessionState, item_id: u64) -> bool {
    state
        .transcript
        .iter()
        .rev()
        .find_map(|item| match item {
            TranscriptItem::Assistant { id, children, .. } if *id == item_id => {
                children.iter().rev().find_map(|child| match child {
                    AssistantChild::Text { id, markdown, .. } => Some(
                        transcript_mode::no_reply_note(state, item_id, *id, markdown.as_str())
                            .is_some(),
                    ),
                    _ => None,
                })
            }
            _ => None,
        })
        .unwrap_or(false)
}

/// Whether the text `children[index]` of the assistant block `item_id`
/// gets a copy icon of its own: every text does but the last of a block
/// whose footer (`footer`) holds the reply's icons, which copy it.
fn copy_icon(
    state: &SessionState,
    item_id: u64,
    children: &[AssistantChild],
    index: usize,
    footer: bool,
) -> bool {
    let last_text = children
        .iter()
        .rposition(|child| matches!(child, AssistantChild::Text { .. }));
    !(footer && last_text == Some(index) && state.reply_point(item_id).is_some())
}

/// The icons under an assistant text, `text` of the block `item_id`: copy,
/// and when it is a point of a finished run (`cut`), revert and fork.
fn text_actions_html(item_id: u64, text: u64, cut: bool) -> String {
    let target = format!("data-item=\"{item_id}\" data-text=\"{text}\"");
    let mut icons = action_button(
        "text-copy",
        &target,
        icondata::LuCopy,
        ("Copy this text", true),
    );
    if cut {
        icons.push_str(&action_button(
            "text-revert",
            &target,
            icondata::LuRotateCcw,
            ("Revert to this message", true),
        ));
        icons.push_str(&action_button(
            "text-fork",
            &target,
            icondata::LuGitBranch,
            ("Fork a new session from this message", true),
        ));
    }
    format!("<div class=\"-ml-1.5 flex items-center gap-0.5\" data-text-actions>{icons}</div>")
}

/// An icon under a message or a text that runs `action` on what `target`'s
/// attributes name, with its tooltip and whether it is enabled.
fn action_button(action: &str, target: &str, icon: Icon, (tip, enabled): (&str, bool)) -> String {
    format!(
        "<button type=\"button\" data-action=\"{action}\" {target} aria-label=\"{tip}\" title=\"{tip}\"{} class=\"hit-area inline-flex h-7 min-w-7 items-center justify-center rounded-md text-muted hover:bg-hover hover:text-fg active:bg-press disabled:cursor-default disabled:opacity-40 disabled:hover:bg-transparent disabled:hover:text-muted\">{}</button>",
        if enabled { "" } else { " disabled" },
        svg(icon, ""),
    )
}

/// When a message was sent, `at`, as of `now`: its time on the day it is,
/// with its date before that, and the whole moment as its tooltip.
fn sent_html(at: jiff::Timestamp, now: jiff::Timestamp) -> String {
    format!(
        "<time datetime=\"{at}\" title=\"{}\">{}</time>",
        at.to_zoned(jiff::tz::TimeZone::system())
            .strftime("%a %b %-d %Y, %H:%M:%S"),
        sent_text(at, now),
    )
}

/// When a message was sent, `at`, as of `now`: its time on the day it is,
/// with its date before that.
pub fn sent_text(at: jiff::Timestamp, now: jiff::Timestamp) -> String {
    let zone = jiff::tz::TimeZone::system();
    let (at, now) = (at.to_zoned(zone.clone()), now.to_zoned(zone));
    let format = if at.date() == now.date() {
        "%H:%M"
    } else if at.year() == now.year() {
        "%b %-d, %H:%M"
    } else {
        "%b %-d, %Y, %H:%M"
    };
    at.strftime(format).to_string()
}

/// The copy, revert, and fork icons under a user message or a reply
/// (`kind`: `message` or `reply`, their `data-action` prefix), each with
/// its tooltip and whether it is enabled. `target` names what they act on
/// as attributes; `latest` marks the newest message's or reply's. A
/// message's show while the mouse is over it, a reply's always
/// (style/main.css).
fn point_actions_html(
    kind: &str,
    target: &str,
    class: &str,
    latest: bool,
    [copy, revert, fork]: [(&str, bool); 3],
) -> String {
    let button = |action: &str, icon: Icon, tip: (&str, bool)| {
        action_button(&format!("{kind}-{action}"), target, icon, tip)
    };
    format!(
        "<div class=\"mt-0.5 flex items-center gap-0.5 {class}\" data-message-actions{}{}>{}{}{}</div>",
        if latest { " data-latest" } else { "" },
        if kind == "reply" { " data-always" } else { "" },
        button("copy", icondata::LuCopy, copy),
        button("revert", icondata::LuRotateCcw, revert),
        button("fork", icondata::LuGitBranch, fork),
    )
}

/// What a thinking block's header says: `thinking…` while it streams,
/// then how long it thought.
fn thinking_status(state: &SessionState, item_id: u64, id: u64) -> String {
    if state.is_open_thinking(item_id, id) {
        "thinking…".to_owned()
    } else {
        cookie_agent_client_state::reply::thought_label(state.thinking_duration(item_id, id))
    }
}

/// Hashes what [`thinking_status`] reads.
fn hash_thinking_status(
    state: &SessionState,
    item_id: u64,
    id: u64,
    hasher: &mut impl std::hash::Hasher,
) {
    state.is_open_thinking(item_id, id).hash(hasher);
    state.thinking_duration(item_id, id).hash(hasher);
}

/// The key under which a collapsible row's expansion is kept, shared with
/// the tool calls' in the page's expanded set.
fn block_key(item: &TranscriptItem) -> Option<String> {
    Some(match item {
        TranscriptItem::Compacting { seq, .. } => format!("compacting:{seq}"),
        TranscriptItem::Compaction { seq, .. } | TranscriptItem::AgentCompaction { seq, .. } => {
            format!("compaction:{seq}")
        }
        TranscriptItem::AgentSessionMessage { seq, .. } => format!("session-message:{seq}"),
        TranscriptItem::AgentBackgroundEnded { seq, .. } => format!("background-ended:{seq}"),
        TranscriptItem::PluginMessage { seq, .. } => format!("plugin:{seq}"),
        TranscriptItem::AgentMd { seq, .. } => format!("agent-md:{seq}"),
        TranscriptItem::SkillLoaded { seq, .. } => format!("skill:{seq}"),
        TranscriptItem::ModelInput { seq, .. } => format!("model-input:{seq}"),
        TranscriptItem::ProducerMessage { message_id, .. } => format!("producer:{message_id}"),
        // The fold of how to reply to a delegated task.
        TranscriptItem::User { seq, .. } => format!("user:{seq}"),
        TranscriptItem::Event { id, .. } => format!("event:{id}"),
        TranscriptItem::AcpNotice { id, .. } => format!("notice:{id}"),
        _ => return None,
    })
}

/// The block keys of the rows pinned at the transcript's top.
pub const SYSTEM_PROMPT_KEY: &str = "system-prompt";
pub const MODEL_TOOLS_KEY: &str = "model-tools";
/// The block key of the line that holds them.
pub const CONTEXT_KEY: &str = "context";

/// The memory the session's first run read, before any message of the
/// user's: the context line holds it, so the transcript leaves it out.
pub fn opening_memory(state: &SessionState) -> Option<&TranscriptItem> {
    use cookie_agent_client_state::model_input::ModelInputKind;
    state
        .transcript
        .iter()
        .take_while(|item| !matches!(item, TranscriptItem::User { .. }))
        .find(|item| {
            matches!(
                item,
                TranscriptItem::ModelInput {
                    kind: ModelInputKind::Memory,
                    ..
                }
            )
        })
}

/// The rows pinned at the top of the transcript, as the TUI pins them:
/// the system prompt the latest run used (else the one the session was
/// created with), the tools the latest model request offered, and the
/// memory the first run read. They fold into one quiet line, `Context:
/// prompt, 12 tools, memory` (UX review #18), which opens to a row each,
/// each opening to its body. They are one item, keyed by its HTML, which
/// changes with what it shows.
pub fn pinned_rows(
    state: &SessionState,
    expanded: &Expanded,
    draft_agent: Option<&cookie_agent_protocol::AgentId>,
) -> Option<(u64, String)> {
    let (snapshot, from_run) = system_prompt_source(state)?;
    let mut rows = Vec::new();
    if cookie_agent_client_state::rows::shows_system_prompt(state) {
        rows.push(pinned_row(
        SYSTEM_PROMPT_KEY,
        icondata::LuScrollText,
        &system_prompt_summary(state, snapshot, from_run, draft_agent),
        expanded,
        || {
            let body = bounded_text(
                cookie_agent_client_state::rows::system_prompt_text(state, snapshot),
                MAX_SYSTEM_PROMPT_BODY_LINES,
                MAX_SYSTEM_PROMPT_BODY_BYTES,
            );
            let mut html = format!(
                "<pre class=\"max-h-[60vh] overflow-auto whitespace-pre-wrap break-words rounded-md bg-surface-2 p-2 font-mono text-xs\" data-system-prompt>{}</pre>",
                escape(&body.lines.join("\n"))
            );
            if body.omitted_lines > 0 {
                html.push_str(&format!(
                    "<p class=\"{NOTE}\">… truncated ({} more lines)</p>",
                    body.omitted_lines
                ));
            }
            html
        },
    ));
    }
    if let Some(tools) = state.model_tools.as_deref() {
        rows.push(pinned_row(
            MODEL_TOOLS_KEY,
            icondata::LuWrench,
            &model_tools_summary(state, tools),
            expanded,
            || {
                // Searchable tools take their group's hue, so one group's
                // tools read alike; the others the plain chip.
                let list = |tools: &[&str], group: &str, hues: Option<&[usize]>| {
                    let (shown, omitted) = bounded_tools(tools);
                    let mut html = format!(
                        "<ul class=\"flex flex-wrap gap-1\" data-model-tools{group}>"
                    );
                    for (index, tool) in shown.iter().enumerate() {
                        let slot = hues.and_then(|hues| hues.get(index)).copied();
                        let colour = slot.map_or(
                            "border-line",
                            |slot| {
                                crate::badges::hue_class(Some(
                                    u8::try_from(slot % 8).unwrap_or_default(),
                                ))
                            },
                        );
                        let title = state
                            .deferred_tool_groups
                            .get(*tool)
                            .filter(|_| slot.is_some())
                            .map(|group| format!(" title=\"{}\" data-tool-group=\"{}\"", escape(group), escape(group)))
                            .unwrap_or_default();
                        html.push_str(&format!(
                            "<li class=\"rounded border {colour} px-1.5 font-mono text-xs leading-5\"{title}>{}</li>",
                            escape(tool)
                        ));
                    }
                    html.push_str("</ul>");
                    if omitted > 0 {
                        html.push_str(&format!("<p class=\"{NOTE}\">… and {omitted} more</p>"));
                    }
                    html
                };
                let (provided, searchable) = model_tool_groups(state, tools);
                if searchable.is_empty() {
                    list(&provided, "", None)
                } else {
                    // A request that deferred tools lists them apart, the
                    // searchable ones after a link to the prompt that
                    // announced them.
                    let link = if cookie_agent_client_state::rows::deferred_tools_prompt(state)
                        .is_some()
                    {
                        " <button type=\"button\" data-action=\"deferred-prompt\" class=\"rounded px-1 underline decoration-dotted underline-offset-2 hover:bg-press active:bg-surface-2\" data-deferred-prompt-link>[see full prompt]</button>"
                    } else {
                        ""
                    };
                    let slots = cookie_agent_client_state::rows::tool_group_slots(state, &searchable);
                    format!(
                        "<p class=\"{NOTE}\">Provided</p>{}<p class=\"{NOTE}\">Searchable{link}</p>{}",
                        list(&provided, "=\"provided\"", None),
                        list(&searchable, "=\"searchable\"", Some(&slots))
                    )
                }
            },
        ));
    }
    let mut parts = Vec::new();
    if cookie_agent_client_state::rows::shows_system_prompt(state) {
        parts.push("prompt".to_owned());
    }
    if let Some(tools) = state.model_tools.as_deref() {
        let (provided, _) = cookie_agent_client_state::rows::model_tool_groups(state, tools);
        parts.push(match provided.len() {
            1 => "1 tool".to_owned(),
            count => format!("{count} tools"),
        });
    }
    if let Some(TranscriptItem::ModelInput { header, text, .. }) = opening_memory(state) {
        let item = opening_memory(state).expect("found above");
        let key = block_key(item).unwrap_or_default();
        rows.push(pinned_row(&key, icondata::LuBrain, header, expanded, || {
            format!(
                "<div class=\"{NOTE} whitespace-pre-wrap break-words\" data-opening-memory>{}</div>",
                escape(text)
            )
        }));
        parts.push("memory".to_owned());
    }
    if rows.is_empty() {
        return None;
    }
    let open = expanded.block(CONTEXT_KEY);
    let label = format!("Context: {}", parts.join(", "));
    let mut html = format!(
        "<div class=\"collapsible-row flex flex-col items-start\" data-pinned-rows><button type=\"button\" data-action=\"toggle-block\" data-block-key=\"{CONTEXT_KEY}\" aria-expanded=\"{open}\" aria-label=\"{} ({})\" class=\"hit-area flex h-7 max-w-full items-center gap-1.5 rounded-md px-1.5 text-left {NOTE} transition-colors hover:bg-hover hover:text-fg active:bg-press\" data-context-line>{}<span class=\"min-w-0 truncate\">{}</span>{}</button>",
        escape(&label),
        if open { "open" } else { "folded" },
        svg(icondata::LuScrollText, ""),
        escape(&label),
        svg(
            if open {
                icondata::LuChevronDown
            } else {
                icondata::LuChevronRight
            },
            "text-[0.625rem] opacity-70"
        ),
    );
    if open {
        html.push_str(&format!(
            "<div class=\"ml-2.5 flex w-full min-w-0 flex-col border-l border-line pl-2\">{}</div>",
            rows.concat()
        ));
    }
    html.push_str("</div>");
    Some((foldhash::fast::FixedState::default().hash_one(&html), html))
}

/// A pinned row under the context line: its folded title, a compact line
/// that a finger still reaches at 44 px (`hit-area`), and once opened,
/// `body`'s HTML.
fn pinned_row(
    key: &str,
    icon: Icon,
    header: &str,
    expanded: &Expanded,
    body: impl FnOnce() -> String,
) -> String {
    let open = expanded.block(key);
    let chevron = if open {
        icondata::LuChevronDown
    } else {
        icondata::LuChevronRight
    };
    let mut html = format!(
        "<div class=\"collapsible-row w-full min-w-0\" data-pinned=\"{key}\"><button type=\"button\" data-action=\"toggle-block\" data-block-key=\"{key}\" aria-expanded=\"{open}\" class=\"hit-area flex h-7 max-w-full items-center gap-1.5 rounded-md px-1.5 text-left {NOTE} transition-colors hover:bg-hover hover:text-fg active:bg-press\">{}{}<span class=\"min-w-0 truncate\">{}</span></button>",
        svg(chevron, "text-[0.625rem] opacity-70"),
        svg(icon, ""),
        escape(header)
    );
    if open {
        html.push_str("<div class=\"mt-1 flex flex-col gap-1 border-l border-line pl-3\">");
        html.push_str(&body());
        html.push_str("</div>");
    }
    html.push_str("</div>");
    html
}

/// The expanded-set key of the thinking segment that starts at `id`.
fn thinking_key(id: u64) -> String {
    format!("thinking:{id}")
}

/// The block key of the silent reply of text part `id`.
fn no_reply_key(id: u64) -> String {
    format!("noreply:{id}")
}

/// Hashes what a text part's silent row shows: whether it is one, its note,
/// and whether it is open.
fn hash_no_reply(
    view: &TranscriptView<'_>,
    item_id: u64,
    part: u64,
    text: &str,
    hasher: &mut impl std::hash::Hasher,
) {
    let note = transcript_mode::no_reply_note(view.state, item_id, part, text);
    if note.is_some() {
        view.expanded.block(&no_reply_key(part)).hash(hasher);
    }
    note.hash(hasher);
}

/// A silent reply's row (`docs/site/specs/silent-replies.md` section 5):
/// `No reply · <the note's first line>`, folded, and once opened its note.
fn no_reply_html(view: &TranscriptView<'_>, id: u64, note: Option<String>) -> String {
    let key = no_reply_key(id);
    let expanded = view.expanded.block(&key);
    let first = note
        .as_deref()
        .and_then(|note| note.lines().map(str::trim).find(|line| !line.is_empty()));
    let header = match first {
        Some(first) if !expanded => format!("No reply · {first}"),
        _ => "No reply".to_owned(),
    };
    collapsible(
        expanded,
        &key,
        icondata::LuMessageSquareOff,
        &header,
        None,
        note.as_deref().unwrap_or("(no note)"),
    )
}

/// A compaction's divider (`docs/site/specs/compaction-divider.md`): a
/// rule across the transcript with `pill` in its middle and `action` at its
/// right, `sub` below it, then `card` when open. `class` is its state
/// (`busy`, `failed`), `key` its block key when it opens.
fn divider_html(
    class: &str,
    key: &str,
    pill: &str,
    action: &str,
    sub: &str,
    card: Option<&str>,
) -> String {
    let key = if key.is_empty() {
        String::new()
    } else {
        format!(" data-block-key=\"{}\"", escape(key))
    };
    let sub = if sub.is_empty() {
        String::new()
    } else {
        format!("<div class=\"cx-sub\">{sub}</div>")
    };
    format!(
        "<div class=\"cx-divider {class}\"{key}><div class=\"cx-line\"><div class=\"cx-rule\"></div>{pill}<div class=\"cx-rule\"></div>{action}</div>{sub}{}</div>",
        card.unwrap_or_default()
    )
}

/// A button at a divider's right: `action` with `label`, `title` saying
/// what it does, and `data`, more attributes.
fn divider_button(action: &str, data: &str, icon: Icon, label: &str, title: &str) -> String {
    format!(
        "<button type=\"button\" data-action=\"{action}\"{data} aria-label=\"{title}\" title=\"{title}\" class=\"cx-button\">{}<span>{label}</span></button>",
        svg(icon, ""),
    )
}

/// The link under a divider that opens its summary's card, the block
/// `key`.
fn summary_link(key: &str, expanded: bool, label: &str) -> String {
    let chevron = if expanded {
        icondata::LuChevronDown
    } else {
        icondata::LuChevronRight
    };
    format!(
        "<button type=\"button\" data-action=\"toggle-block\" data-block-key=\"{}\" aria-expanded=\"{expanded}\" class=\"cx-link\">{}<span>{label}</span></button>",
        escape(key),
        svg(chevron, ""),
    )
}

/// A chip under a divider: `class` its tone (`ok`, `warn`, `run`).
fn divider_chip(class: &str, icon: &str, text: &str) -> String {
    format!(
        "<span class=\"cx-chip {class}\">{icon}<span class=\"cx-chip-text\">{}</span></span>",
        escape(text)
    )
}

/// A summary's card: `note` above it, then the summary as formatted text.
fn summary_card(note: Option<&str>, summary: &str) -> String {
    let note = note.map_or_else(String::new, |note| {
        format!("<div class=\"cx-card-note\">{}</div>", escape(note))
    });
    let document =
        cookie_agent_client_state::markdown::MarkdownDocument::new(summary.to_owned()).finished();
    format!(
        "<div class=\"cx-card\">{note}<div class=\"markdown cx-md\">{}</div></div>",
        document_html(&document)
    )
}

/// The divider of a compaction in progress: its time and what waits
/// (`meta`), a Cancel, and a chip per job, the summary's opening what it
/// has written so far.
fn compacting_html(
    view: &TranscriptView<'_>,
    key: &str,
    source: &CompactingSource,
    jobs: Vec<cookie_agent_client_state::rows::CompactionJob>,
    meta: &str,
) -> String {
    use cookie_agent_client_state::rows::CompactionJob;
    let expanded = view.expanded.block(key);
    let spinner = svg(icondata::LuLoaderCircle, "animate-spin");
    let pill = format!(
        "<span class=\"cx-pill busy\" role=\"status\">{spinner}<span class=\"cx-label\">{}</span><span class=\"cx-meta\">{}</span></span>",
        cookie_agent_client_state::rows::COMPACTING_LABEL,
        escape(meta)
    );
    let cancel = divider_button(
        "compaction-cancel",
        "",
        icondata::LuX,
        "Cancel",
        "Cancel the compaction",
    );
    let mut sub = String::new();
    for job in &jobs {
        let text = cookie_agent_client_state::rows::compaction_job_text(job, view.names);
        let done = match job {
            CompactionJob::NativeWindow { done, .. }
            | CompactionJob::BackupSummary { done }
            | CompactionJob::Summary { done } => *done,
        };
        let icon = if done {
            svg(icondata::LuCheck, "")
        } else {
            spinner.clone()
        };
        let class = if done { "ok" } else { "run" };
        match job {
            // The summary's chip opens what it has written so far.
            CompactionJob::BackupSummary { .. } | CompactionJob::Summary { .. } => {
                sub.push_str(&format!(
                    "<button type=\"button\" data-action=\"toggle-block\" data-block-key=\"{}\" aria-expanded=\"{expanded}\" class=\"cx-chip {class}\">{icon}<span class=\"cx-chip-text\">{}</span></button>",
                    escape(key),
                    escape(&text)
                ));
            }
            CompactionJob::NativeWindow { .. } => sub.push_str(&divider_chip(class, &icon, &text)),
        }
    }
    if let CompactingSource::Agent { .. } = source {
        sub.push_str("<span class=\"cx-note\">The agent is compacting its conversation</span>");
    }
    let card = match source {
        CompactingSource::Summary { text, .. } if expanded => Some(if text.is_empty() {
            "<div class=\"cx-card\"><div class=\"cx-card-note\">Waiting for the summary</div></div>"
                .to_owned()
        } else {
            summary_card(None, text)
        }),
        _ => None,
    };
    divider_html("busy", key, &pill, &cancel, &sub, card.as_deref())
}

/// The divider of checkpoint `commit` at `seq`: how much it shrank the
/// context, a Revert, what the session's current model continues from, and
/// the link that opens the summary (`docs/site/specs/compaction-divider.md`).
fn compaction_html(
    view: &TranscriptView<'_>,
    key: &str,
    seq: u64,
    commit: &cookie_agent_protocol::ContextCheckpointCommit,
    failed_native: Option<&cookie_agent_protocol::ProviderId>,
) -> String {
    use cookie_agent_client_state::rows::{self, CompactionContinuation, SummaryLink};
    let expanded = view.expanded.block(key);
    let current = view.state.current_model();
    let divider = rows::compaction_divider(commit, current, failed_native);
    let zone = crate::cron::zone_at(crate::clock::now());
    let (label, meta) = rows::compaction_pill(&divider.label, &commit.budgets, &zone);
    let summary = match &commit.checkpoint {
        ContextCheckpoint::InternalSummary { checkpoint, .. } => Some(checkpoint.summary()),
        ContextCheckpoint::NativeWindow { .. } => None,
    };
    // The pill opens the summary too.
    let pill_body = format!(
        "{}<span class=\"cx-label\">{}</span><span class=\"cx-meta\">{}</span>",
        svg(icondata::LuShrink, ""),
        escape(&label),
        escape(&meta)
    );
    let pill = if summary.is_some() {
        format!(
            "<button type=\"button\" data-action=\"toggle-block\" data-block-key=\"{}\" aria-expanded=\"{expanded}\" class=\"cx-pill\">{pill_body}</button>",
            escape(key)
        )
    } else {
        format!("<span class=\"cx-pill\">{pill_body}</span>")
    };
    let revert = divider_button(
        "compaction-revert",
        &format!(" data-seq=\"{seq}\""),
        icondata::LuRotateCcw,
        "Revert",
        "Revert to before this compaction",
    );
    let mut sub = String::new();
    if let Some((chip, note)) =
        rows::compaction_continuation_text(&divider.continuation, current, view.names)
    {
        let (class, icon) = match divider.continuation {
            CompactionContinuation::Window { .. } | CompactionContinuation::ServerCompaction => {
                ("ok", icondata::LuLock)
            }
            CompactionContinuation::SummaryNotWindow { .. } => ("warn", icondata::LuFileText),
            _ => ("ok", icondata::LuFileText),
        };
        sub.push_str(&divider_chip(class, &svg(icon, ""), &chip));
        if let Some(note) = note {
            sub.push_str(&format!("<span class=\"cx-note\">{}</span>", escape(&note)));
        }
    }
    let card = match (divider.summary, summary) {
        (SummaryLink::Backup, Some(summary)) => {
            sub.push_str(&summary_link(key, expanded, "Backup summary"));
            expanded.then(|| {
                summary_card(
                    Some(&rows::backup_summary_note(current, view.names)),
                    summary,
                )
            })
        }
        (SummaryLink::Summary, Some(summary)) => {
            sub.push_str(&summary_link(key, expanded, "Summary"));
            expanded.then(|| summary_card(None, summary))
        }
        _ => None,
    };
    divider_html("", key, &pill, &revert, &sub, card.as_deref())
}

/// A row that shows `header` and, once clicked open (`expanded`), `detail`
/// and `body`; `key` is its block key.
fn collapsible(
    expanded: bool,
    key: &str,
    icon: Icon,
    header: &str,
    detail: Option<&str>,
    body: &str,
) -> String {
    collapsible_with_action(expanded, key, icon, header, detail, body, None)
}

/// [`collapsible`] with `action`, a button's HTML, beside its toggle.
fn collapsible_with_action(
    expanded: bool,
    key: &str,
    icon: Icon,
    header: &str,
    detail: Option<&str>,
    body: &str,
    action: Option<&str>,
) -> String {
    collapsible_row(expanded, key, &svg(icon, ""), header, detail, body, action)
}

/// [`collapsible_with_action`] with `icons`, the icons' HTML.
fn collapsible_row(
    expanded: bool,
    key: &str,
    icons: &str,
    header: &str,
    detail: Option<&str>,
    body: &str,
    action: Option<&str>,
) -> String {
    let chevron = if expanded {
        icondata::LuChevronDown
    } else {
        icondata::LuChevronRight
    };
    let toggle = format!(
        "<button type=\"button\" data-action=\"toggle-block\" data-block-key=\"{}\" aria-expanded=\"{expanded}\" class=\"flex min-h-11 w-full items-center gap-2 rounded-md px-2 text-left {NOTE} hover:bg-hover active:bg-press\">{}{icons}<span class=\"min-w-0 flex-1 truncate\">{}</span></button>",
        escape(key),
        svg(chevron, "text-[0.625rem] opacity-70"),
        escape(header)
    );
    let mut html = match action {
        Some(action) => format!(
            "<div class=\"collapsible-row\" data-block-key=\"{}\"><div class=\"flex items-center gap-1\">{toggle}{action}</div>",
            escape(key),
        ),
        None => format!(
            "<div class=\"collapsible-row\" data-block-key=\"{}\">{toggle}",
            escape(key),
        ),
    };
    if expanded {
        html.push_str("<div class=\"border-l border-line pl-3\">");
        if let Some(detail) = detail {
            html.push_str(&format!(
                "<div class=\"{NOTE} whitespace-pre-wrap\">{}</div>",
                escape(detail)
            ));
        }
        html.push_str(&format!(
            "<div class=\"{NOTE} whitespace-pre-wrap break-words\">{}</div>",
            escape(body)
        ));
        html.push_str("</div>");
    }
    html.push_str("</div>");
    html
}

/// How a diagnostic row stands out: a warning or an error is a callout,
/// the rest quiet lines.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EventTone {
    Error,
    Warning,
    Info,
    Debug,
}

/// A diagnostic row as [`event_html`] draws it: a leveled event or an ACP
/// agent's notice.
struct EventRow<'a> {
    tone: EventTone,
    /// Its first line.
    title: &'a str,
    /// What folds behind the title.
    details: Option<&'a str>,
    /// Whether the details are prose (a notice's description) rather than
    /// a log or a response body, which show in monospace.
    prose: bool,
    repeat: u32,
    /// Its block key, and whether it is open.
    key: &'a str,
    expanded: bool,
    /// What its copy button copies: the item's kind (`event` or `notice`)
    /// and ID.
    copy: (&'static str, u64),
}

/// A diagnostic row, as the TUI draws it: the title, then what follows it
/// folded behind it. A warning or an error is a tinted callout with a
/// repeat count and a copy button; info and debug are quiet lines.
fn event_html(row: &EventRow<'_>) -> String {
    let (level, icon) = match row.tone {
        EventTone::Error => ("error", icondata::LuCircleAlert),
        EventTone::Warning => ("warning", icondata::LuTriangleAlert),
        EventTone::Info => ("info", icondata::LuInfo),
        EventTone::Debug => ("debug", icondata::LuBug),
    };
    let chevron = |class: &str| match row.details {
        Some(_) => svg(
            if row.expanded {
                icondata::LuChevronDown
            } else {
                icondata::LuChevronRight
            },
            &format!("{class} text-[0.625rem] opacity-60"),
        ),
        None => String::new(),
    };
    let details = |class: &str| match row.details {
        Some(details) if row.expanded => format!(
            "<div class=\"max-h-64 overflow-auto whitespace-pre-wrap [overflow-wrap:anywhere] {} {class}\" data-event-details>{}</div>",
            if row.prose { "" } else { "font-mono" },
            escape(details.trim_end())
        ),
        _ => String::new(),
    };
    // The title, a button that folds the details when there are any.
    let lead = |class: &str, inner: String| match row.details {
        Some(_) => format!(
            "<button type=\"button\" data-action=\"toggle-block\" data-block-key=\"{}\" aria-expanded=\"{}\" class=\"flex min-w-0 flex-1 items-start gap-2 rounded-md text-left {class}\">{inner}</button>",
            escape(row.key),
            row.expanded
        ),
        None => {
            format!("<div class=\"flex min-w-0 flex-1 items-start gap-2 {class}\">{inner}</div>")
        }
    };
    let (tone, soft, border) = match row.tone {
        EventTone::Error => ("text-bad", "bg-bad-soft", "border-bad"),
        EventTone::Warning => ("text-warn", "bg-warn-soft", "border-warn"),
        EventTone::Info | EventTone::Debug => {
            let repeat = if row.repeat > 1 {
                format!(" ×{}", row.repeat)
            } else {
                String::new()
            };
            let (text, look) = match row.tone {
                EventTone::Debug => ("font-mono text-[0.6875rem] text-muted", "text-muted"),
                _ => ("text-xs text-muted", "text-muted"),
            };
            let inner = format!(
                "{}<span class=\"min-w-0 [overflow-wrap:anywhere]\">{}{repeat}</span>{}",
                svg(icon, "mt-[0.1875rem] text-xs"),
                escape(row.title),
                chevron("mt-[0.3125rem]")
            );
            return format!(
                "<div class=\"event-row {text}\" data-event-level=\"{level}\">{}{}</div>",
                lead(
                    if row.details.is_some() {
                        "px-2 py-0.5 hover:bg-hover active:bg-press"
                    } else {
                        "px-2 py-0.5"
                    },
                    inner
                ),
                details(&format!(
                    "mb-1 ml-[1.375rem] border-l border-line pl-3 {look}"
                ))
            );
        }
    };
    let repeat = if row.repeat > 1 {
        format!(
            "<span class=\"mt-px shrink-0 rounded-full px-1.5 text-[0.6875rem] leading-[1.125rem] tabular-nums {soft} {tone}\" title=\"Happened {} times\">×{}</span>",
            row.repeat, row.repeat
        )
    } else {
        String::new()
    };
    let (kind, id) = row.copy;
    let copy = format!(
        "<button type=\"button\" data-action=\"event-copy\" data-event-kind=\"{kind}\" data-event=\"{id}\" aria-label=\"Copy\" title=\"Copy\" class=\"event-copy hit-area -my-0.5 inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-md text-muted hover:bg-hover hover:text-fg active:bg-press\">{}</button>",
        svg(icondata::LuCopy, "")
    );
    let inner = format!(
        "{}<span class=\"min-w-0 text-[0.84375rem] text-fg [overflow-wrap:anywhere]\">{}</span>{}",
        svg(icon, &format!("mt-[0.1875rem] text-sm {tone}")),
        escape(row.title),
        chevron("mt-[0.375rem]")
    );
    format!(
        "<div class=\"event-row event-callout rounded-lg border-l-[3px] {border} {soft}\" data-event-level=\"{level}\"><div class=\"flex items-start gap-2 py-1.5 pr-1.5 pl-2.5\">{}{repeat}{copy}</div>{}</div>",
        lead("", inner),
        details("mx-2.5 mb-2 ml-8 rounded-md bg-surface px-2.5 py-2 text-xs text-fg-2")
    )
}

/// The first row of a run of quiet diagnostic rows (`row`, its own HTML):
/// a toggle that names how many there are, and when it is open the row
/// itself, the run's first.
fn event_run_html(view: &TranscriptView<'_>, run: EventRun, row: &str) -> String {
    let key = event_run_key(run.first);
    let open = view.expanded.block(&key);
    let toggle = format!(
        "<button type=\"button\" data-action=\"toggle-block\" data-block-key=\"{key}\" aria-expanded=\"{open}\" class=\"flex w-full items-center gap-2 rounded-md px-2 py-0.5 text-left text-xs text-muted hover:bg-hover active:bg-press\">{}{}<span>{} events</span></button>",
        svg(
            if open {
                icondata::LuChevronDown
            } else {
                icondata::LuChevronRight
            },
            "text-[0.625rem] opacity-60"
        ),
        svg(icondata::LuList, ""),
        run.len
    );
    if open {
        format!(
            "<div data-event-run>{toggle}<div class=\"ml-3.5 border-l border-line pl-1\">{row}</div></div>"
        )
    } else {
        format!("<div data-event-run>{toggle}</div>")
    }
}

fn child_html(view: &TranscriptView<'_>, item_id: u64, child: &AssistantChild) -> String {
    match child {
        AssistantChild::Text { id, markdown, .. } => {
            if let Some(note) =
                transcript_mode::no_reply_note(view.state, item_id, *id, markdown.as_str())
            {
                no_reply_html(view, *id, note)
            } else {
                format!("<div class=\"markdown\">{}</div>", document_html(markdown))
            }
        }
        // Open or folded like any other block, in the page's expanded set:
        // a native <details> forgot it whenever the item drew again.
        AssistantChild::Thinking { id, text, .. } => collapsible(
            view.expanded.thinking(*id),
            &thinking_key(*id),
            icondata::LuLightbulb,
            &thinking_status(view.state, item_id, *id),
            None,
            text,
        ),
        AssistantChild::Tool { call_id } => match view.state.tools.get(call_id) {
            Some(tool) => match cookie_agent_client_state::rows::sent_message(tool) {
                Some(block) => sent_message_html(view, tool, &block),
                None => tool_html(view, tool),
            },
            None => String::new(),
        },
        AssistantChild::CommittedTool { name, .. } => format!(
            "<div class=\"flex items-center gap-2 {NOTE} font-mono\">{}{} (not started)</div>",
            svg(icondata::LuHammer, ""),
            escape(name.as_str())
        ),
        AssistantChild::MediaFile { file, .. } => match &file.source {
            PersistedFileSource::Artifact {
                byte_length,
                sha256,
                ..
            } => super::attachments::files_html(
                vec![super::attachments::CardFile::stored(
                    sha256.as_str(),
                    file.media_type.as_str(),
                    *byte_length,
                    file.filename.as_deref(),
                    None,
                )],
                super::attachments::FilesAt::Reply,
            ),
            PersistedFileSource::Url { url } if super::safe_link(url) => format!(
                "<a href=\"{}\" target=\"_blank\" rel=\"noopener noreferrer\" class=\"text-accent underline hover:text-fg\">{}</a>",
                escape(url),
                escape(file.filename.as_deref().unwrap_or(url))
            ),
            _ => format!(
                "<div class=\"{NOTE}\">{}</div>",
                escape(&format!("media: {}", file.media_type))
            ),
        },
        AssistantChild::Attribution { resolved_model } => format!(
            "<div class=\"{NOTE} font-mono\">→ {}</div>",
            escape(&view.names.selection_label(&resolved_model.selection))
        ),
        AssistantChild::Notice { text } => {
            format!("<div class=\"{NOTE} italic\">{}</div>", escape(text))
        }
    }
}

/// The expansion key that shows a call's output past the row budget.
pub fn all_output_key(call: &str) -> String {
    format!("{call}:all")
}

/// A machine's name on a row: whole, or on a phone without the prefix it
/// shares with the session's other machines.
fn machine_name(label: &MachineLabel) -> String {
    let name = escape(&label.name);
    if label.short == label.name {
        return format!("<span class=\"truncate\">{name}</span>");
    }
    format!(
        "<span class=\"truncate compact:hidden\">{name}</span><span class=\"hidden truncate compact:inline\">{}</span>",
        escape(&label.short)
    )
}

/// A machine's dot, in the colour of its badges.
fn machine_dot(label: &MachineLabel) -> String {
    format!(
        "<span class=\"inline-block size-2 shrink-0 rounded-full {}\" aria-hidden=\"true\"></span>",
        crate::badges::dot_class(label.hue)
    )
}

/// The label of the machine a call ran on: a column as wide as the session's
/// longest name, so dots and names line up down the transcript.
fn machine_chip(machines: &MachineLabels, label: &MachineLabel) -> String {
    format!(
        "<span class=\"inline-flex h-5 w-[calc(var(--machine-wide)+0.875rem)] shrink-0 items-center gap-1.5 font-mono text-xs text-muted compact:w-[calc(var(--machine-narrow)+0.875rem)]\" style=\"--machine-wide:{}ch;--machine-narrow:{}ch\" title=\"{}\" data-tool-machine>{}{}</span>",
        machines.wide_columns(),
        machines.narrow_columns(),
        escape(&label.name),
        machine_dot(label),
        machine_name(label),
    )
}

/// A tool row's header text, with the paths of the runtime it runs on
/// shown under that runtime's home.
fn tool_header_text(view: &TranscriptView<'_>, tool: &ToolCallState) -> String {
    let home = match tool
        .presentation
        .tool
        .source
        .as_ref()
        .and_then(|source| source.known())
    {
        Some(
            cookie_agent_protocol::ToolSource::Runtime { runtime_id, .. }
            | cookie_agent_protocol::ToolSource::Acp { runtime_id, .. },
        ) => view.homes.get(runtime_id),
        _ => None,
    };
    crate::places::paths_under_home(&tool.header_text(), home)
}

/// How much of a tool's header is its title, which the row draws as the
/// verb, before the argument (docs/site/specs/web-polish.md, P3): all of
/// it when the header does not start with the title as written.
fn header_title_len(view: &TranscriptView<'_>, tool: &ToolCallState, header: &str) -> usize {
    let home = match tool
        .presentation
        .tool
        .source
        .as_ref()
        .and_then(|source| source.known())
    {
        Some(
            cookie_agent_protocol::ToolSource::Runtime { runtime_id, .. }
            | cookie_agent_protocol::ToolSource::Acp { runtime_id, .. },
        ) => view.homes.get(runtime_id),
        _ => None,
    };
    let title = crate::places::paths_under_home(&tool.header_title(), home);
    if header.starts_with(&title) && header[title.len()..].starts_with(' ') {
        title.len()
    } else {
        header.len()
    }
}

/// The parts of a tool row's header, each already HTML but the texts.
struct ToolHeader<'a> {
    id: &'a str,
    header: &'a str,
    /// How much of `header` is the title (`header_title_len`).
    title_len: usize,
    /// Where in `header` the link it holds starts, what it shows, and what
    /// a click opens: a memory, or a file of the call's machine.
    link: Option<(usize, &'a str, HeaderLink)>,
    chevron: &'a str,
    icon: &'a str,
    progress: Option<&'a str>,
    machine: &'a str,
    status: &'a str,
    approval: &'a str,
    background: &'a str,
    /// Whether the call is open, for a one-line header over an open call.
    expanded: bool,
}

/// What a tool row's header links to.
#[derive(Clone)]
enum HeaderLink {
    /// The Memory view, at the memory the URL names.
    Memory,
    /// The session's Files tab, at the file the call works on: its path as
    /// the call names it, and the runtime it ran on.
    File { path: String, runtime: String },
}

impl HeaderLink {
    /// The link's button: `shown` is the text the header shows.
    fn button(&self, shown: &str, class: &str) -> String {
        match self {
            Self::Memory => format!(
                "<button type=\"button\" data-action=\"open-memory\" data-memory-url=\"{url}\" title=\"Open it in Memory\" class=\"{class}\" data-memory-link>{url}</button>",
                url = escape(shown),
            ),
            Self::File { path, runtime } => format!(
                "<button type=\"button\" data-action=\"open-file\" data-file-path=\"{}\" data-file-runtime=\"{}\" title=\"Show it in Files\" class=\"{class}\" data-file-link>{}</button>",
                escape(path),
                escape(runtime),
                escape(shown),
            ),
        }
    }
}

/// A tool's title with its code spans drawn without their backticks: an
/// ACP agent titles a call "Run `cargo test`" (docs/site/specs/web-polish.md,
/// B6).
fn header_text(header: &str, title_len: usize) -> String {
    use cookie_agent_client_state::format::{Span, code_spans};
    // The title is the verb, in the sans; its code spans, and the argument
    // after it, are what the call works on, in mono
    // (docs/site/specs/web-polish.md, P3).
    let (title, argument) = header.split_at(title_len.min(header.len()));
    let mut html: String = code_spans(title)
        .into_iter()
        .map(|span| match span {
            Span::Text(text) => format!(
                "<span class=\"font-sans font-medium text-fg\" data-verb>{}</span>",
                escape(text)
            ),
            Span::Code(code) => format!(
                "<span class=\"text-fg-2\" data-code>{}</span>",
                escape(code)
            ),
        })
        .collect();
    if !argument.is_empty() {
        html.push_str(&format!(
            "<span class=\"text-fg-2\" data-argument>{}</span>",
            escape(argument)
        ));
    }
    html
}

/// A call's header in a line of prose: its code spans as inline code, or
/// else its first word, the verb, as text and the rest as inline code.
fn command_html(header: &str) -> String {
    use cookie_agent_client_state::format::{Span, code_spans};
    const CODE: &str =
        "rounded-[0.3rem] bg-sunken px-[0.3em] py-[0.1em] font-mono text-[0.92em] text-fg-2";
    let code = |text: &str| format!("<code class=\"{CODE}\">{}</code>", escape(text));
    if header.contains('`') {
        return code_spans(header)
            .into_iter()
            .map(|span| match span {
                Span::Text(text) => escape(text).to_string(),
                Span::Code(text) => code(text),
            })
            .collect();
    }
    match header.split_once(' ') {
        Some((verb, argument)) if !argument.trim().is_empty() => {
            format!("{} {}", escape(verb), code(argument.trim()))
        }
        _ => escape(header).to_string(),
    }
}

impl ToolHeader<'_> {
    /// The header's text, with the file a file tool works on as a link
    /// inside it: a click on it opens the file, anywhere else toggles the
    /// row, and the row's text reads as one line.
    fn header_html(&self) -> String {
        let Some((at, shown, HeaderLink::File { path, runtime })) = &self.link else {
            return header_text(self.header, self.title_len);
        };
        let (at, end) = (*at, *at + shown.len());
        if end > self.header.len() {
            return header_text(self.header, self.title_len);
        }
        // The text before and after the path keeps its parts: the title as
        // the verb, the rest as the argument.
        let before = header_text(&self.header[..at], self.title_len.min(at));
        let after = header_text(&self.header[end..], self.title_len.saturating_sub(end));
        format!(
            "{before}<span role=\"link\" data-action=\"open-file\" data-file-path=\"{}\" data-file-runtime=\"{}\" title=\"Show it in Files\" class=\"cursor-pointer text-fg-2 underline decoration-dotted underline-offset-2 hover:text-accent\" data-file-link>{}</span>{after}",
            escape(path),
            escape(runtime),
            escape(shown),
        )
    }

    /// A folded call's header: one line, cut to fit, its machine, status
    /// and buttons at the end.
    fn folded(&self) -> String {
        let Self {
            chevron,
            icon,
            machine,
            status,
            approval,
            background,
            expanded,
            ..
        } = self;
        let id = escape(self.id);
        let progress = self
            .progress
            .map(|progress| {
                format!(
                    "<span class=\"min-w-0 shrink truncate {NOTE}\" data-progress>· {}</span>",
                    escape(
                        &cookie_agent_client_state::tool_header::flatten_header_argument(progress)
                    )
                )
            })
            .unwrap_or_default();
        let toggle = match self.link {
            None | Some((_, _, HeaderLink::File { .. })) => format!(
                "<button type=\"button\" data-action=\"toggle-tool\" data-call=\"{id}\" aria-expanded=\"{expanded}\" class=\"flex min-h-11 min-w-0 flex-1 items-center gap-2 rounded-lg px-2 py-1 text-left font-mono text-[0.8125rem] hover:bg-hover active:bg-press\">{chevron}{icon}<span class=\"min-w-0 shrink truncate\" data-header>{}</span>{progress}<span class=\"flex-1\"></span>{machine}{status}</button>",
                self.header_html(),
            ),
            Some((at, shown, ref link)) => {
                let suffix = self.header[at + shown.len()..].trim();
                let suffix = if suffix.is_empty() {
                    String::new()
                } else {
                    format!(
                        "<span class=\"min-w-0 shrink truncate\">{}</span>",
                        escape(suffix)
                    )
                };
                let button = link.button(
                    shown,
                    "ml-2 min-h-11 min-w-0 shrink truncate rounded-md px-1 text-left font-mono text-sm underline decoration-dotted underline-offset-2 hover:bg-press active:bg-surface-2",
                );
                format!(
                    "<div class=\"flex min-w-0 flex-1 items-center rounded-lg hover:bg-hover\" data-header-row><button type=\"button\" data-action=\"toggle-tool\" data-call=\"{id}\" aria-expanded=\"{expanded}\" class=\"flex min-h-11 min-w-0 shrink items-center gap-2 rounded-l-lg py-1 pl-2 text-left font-mono text-sm active:bg-press\">{chevron}{icon}<span class=\"min-w-0 shrink truncate\" data-header>{}</span></button>{button}<button type=\"button\" data-action=\"toggle-tool\" data-call=\"{id}\" aria-expanded=\"{expanded}\" tabindex=\"-1\" class=\"flex min-h-11 min-w-0 flex-1 items-center gap-2 rounded-r-lg py-1 pr-2 pl-2 text-left font-mono text-sm active:bg-press\">{suffix}{progress}<span class=\"flex-1\"></span>{machine}{status}</button></div>",
                    escape(self.header[..at].trim_end()),
                )
            }
        };
        format!("<div class=\"flex items-center\">{toggle}{approval}{background}</div>")
    }

    /// An open call's header: its whole title and argument as text that
    /// wraps, its machine, status and buttons floated at the end of the
    /// first line so the lines after it run the row's full width. A button
    /// lays its content out on its own, out of reach of any float, so the
    /// toggle is a bare button under the text: the row lets clicks through
    /// to it but on its buttons.
    fn open(&self) -> String {
        let Self {
            chevron,
            icon,
            machine,
            status,
            approval,
            background,
            ..
        } = self;
        let id = escape(self.id);
        let progress = self
            .progress
            .map(|progress| {
                format!(
                    " <span class=\"{NOTE}\" data-progress>· {}</span>",
                    escape(
                        &cookie_agent_client_state::tool_header::flatten_header_argument(progress)
                    )
                )
            })
            .unwrap_or_default();
        // As tall as a one-line row, and drawn up into its padding so that
        // its margin box is the first line alone.
        let side = format!(
            "<span class=\"float-right -my-3 -mr-2 ml-2 flex min-h-11 items-center indent-0\"><span class=\"flex items-center gap-2 pr-2\">{machine}{status}</span>{approval}{background}</span>"
        );
        // The chevron and icon sit at the top of the first line, hung out
        // to the left of the lines after it so that those start under the
        // title: their boxes are as wide as the icons, 1em each at their
        // sizes, and the row's padding and first-line indent are their
        // widths and gaps.
        let lead = format!(
            "<span class=\"mr-2 inline-flex w-[0.625rem] indent-0 align-top\">{chevron}</span><span class=\"mr-2 inline-flex w-[0.8125rem] indent-0 align-top\">{icon}</span>"
        );
        let (title, marker) = match self.link {
            None | Some((_, _, HeaderLink::File { .. })) => (
                format!("<span data-header>{}</span>", self.header_html()),
                "",
            ),
            Some((at, shown, ref link)) => {
                let suffix = self.header[at + shown.len()..].trim();
                let suffix = if suffix.is_empty() {
                    String::new()
                } else {
                    format!(" <span>{}</span>", escape(suffix))
                };
                let button = link.button(
                    shown,
                    "pointer-events-auto rounded-md px-1 indent-0 text-left underline decoration-dotted underline-offset-2 hover:bg-press active:bg-surface-2",
                );
                (
                    format!(
                        "<span data-header>{}</span> {button}{suffix}",
                        escape(self.header[..at].trim_end()),
                    ),
                    " data-header-row",
                )
            }
        };
        format!(
            "<div class=\"pointer-events-none relative isolate min-h-11 flow-root py-3 pr-2 pl-[2.9375rem] indent-[-2.4375rem] font-mono text-[0.8125rem] leading-5 whitespace-normal wrap-anywhere\"{marker}><button type=\"button\" data-action=\"toggle-tool\" data-call=\"{id}\" aria-expanded=\"true\" aria-label=\"{}\" class=\"pointer-events-auto absolute inset-0 -z-10 rounded-lg hover:bg-hover active:bg-press\"></button>{side}{lead}{title}{progress}</div>",
            escape(self.header),
        )
    }
}

/// A tool call: one header line, collapsed until clicked, as in the TUI.
/// The header has the hint's icon, the title and the primary argument it
/// does not name, the latest progress while it runs, and the status; the
/// open row adds the arguments and the output, within the row budget.
fn tool_html(view: &TranscriptView<'_>, tool: &ToolCallState) -> String {
    let id = tool.id.to_string();
    let machine = view
        .machines
        .call(tool)
        .map(|label| machine_chip(view.machines, label))
        .unwrap_or_default();
    let mark = icons::tool_status(&tool.status, tool.backgrounded);
    // A finished or running call says so with its icon alone; one that
    // stopped short says why in words too.
    let label_class = match tool.status {
        ToolStatus::Completed | ToolStatus::Running if !tool.backgrounded => "sr-only",
        _ => "",
    };
    let status = format!(
        "<span class=\"inline-flex h-5 shrink-0 items-center gap-1 text-xs {}\" title=\"{}\" data-tool-status>{}<span class=\"{label_class}\">{}</span></span>",
        mark.tone,
        mark.label,
        svg(mark.icon, if mark.spins { "animate-spin" } else { "" }),
        mark.label
    );
    // What the result comes to, before the status: the lines it changed,
    // and a command's exit code (docs/site/specs/web-polish.md, P3).
    let summary = tool.result_summary();
    let mut result = String::new();
    if summary.added > 0 || summary.removed > 0 {
        result.push_str(&format!(
            "<span class=\"text-ok\">+{}</span><span class=\"text-bad\">−{}</span>",
            summary.added, summary.removed
        ));
    }
    if let Some(code) = summary.exit_code {
        result.push_str(&format!(
            "<span class=\"{}\">exit {code}</span>",
            if code == 0 { "text-muted" } else { "text-bad" }
        ));
    }
    let status = if result.is_empty() {
        status
    } else {
        format!(
            "<span class=\"inline-flex shrink-0 items-center gap-1.5 text-xs tabular-nums\" data-tool-result>{result}</span>{status}"
        )
    };
    let expanded = view.expanded.tool(&tool.id);
    // A call waiting for an approval says so on its header, and opens the
    // approvals from there.
    let approval = if view.waiting_approval(tool) {
        format!(
            "<button type=\"button\" data-action=\"approvals\" class=\"pointer-events-auto mr-1 inline-flex min-h-9 shrink-0 items-center gap-1.5 self-center rounded-md bg-warn-soft px-2.5 text-xs font-medium text-warn hover:brightness-95\">{}waiting for you</button>",
            svg(icondata::LuShield, "")
        )
    } else if let Some(seconds) = view.reviewing(tool) {
        // While the approval reviewer decides, the row says so and for how
        // long (UX review #14), apart from a call waiting for the user.
        let elapsed = seconds
            .map(|seconds| {
                format!(
                    " {}",
                    cookie_agent_client_state::format::format_elapsed(
                        std::time::Duration::from_secs(seconds.unsigned_abs())
                    )
                )
            })
            .unwrap_or_default();
        format!(
            "<span class=\"mr-1 inline-flex min-h-7 shrink-0 items-center gap-1.5 self-center rounded-md bg-accent-soft px-2 text-xs font-medium text-accent tabular-nums\" title=\"The approval reviewer is deciding whether this call may run\" data-reviewing>{}reviewing…{elapsed}</span>",
            svg(icondata::LuLoaderCircle, "animate-spin")
        )
    } else if let Some(review) = view.state.tool_reviews.get(&tool.id) {
        // Once the reviewer decided, a quiet mark says how long it took, and
        // its verdict on hover (UX review #14).
        review_html(review)
    } else {
        String::new()
    };
    // A running call the daemon can move to the background offers it, as
    // the TUI's title-row button does.
    let background = if tool.status == ToolStatus::Running
        && tool.backgroundable
        && !tool.backgrounded
    {
        format!(
            "<button type=\"button\" data-action=\"background\" data-call=\"{}\" title=\"Move to the background\" class=\"pointer-events-auto inline-flex min-h-11 shrink-0 items-center gap-1 rounded-md px-2 text-xs hover:bg-hover active:bg-press\">{}background</button>",
            escape(&id),
            svg(icondata::LuLayers, "")
        )
    } else {
        String::new()
    };
    // The chevron and icon sit in a box a line of the title tall, level
    // with its first line when it wraps.
    let line_box = |icon: String| {
        format!("<span class=\"inline-flex h-5 shrink-0 items-center\">{icon}</span>")
    };
    let chevron = line_box(svg(
        if expanded {
            icondata::LuChevronDown
        } else {
            icondata::LuChevronRight
        },
        "text-[0.625rem] opacity-60",
    ));
    let icon = line_box(svg(
        icons::hint_icon(tool.presentation.hint.as_ref().map(|hint| hint.rendered())),
        "text-muted",
    ));
    let header = tool_header_text(view, tool);
    // A memory the call names is a link to the Memory view inside the
    // header, a click target of its own between the parts that toggle.
    // So is the file a file tool works on, which opens in the session's
    // Files tab (docs/site/specs/file-browsing.md section 7.3).
    let shown_path = tool.file_path().and_then(|path| {
        let runtime = cookie_agent_client_state::call_machines::call_runtime(tool)?;
        let shown = crate::places::paths_under_home(path, view.homes.get(runtime));
        Some((path.to_owned(), runtime.to_string(), shown))
    });
    let link = match tool.memory_url() {
        Some(url) => header.find(url).map(|at| (at, url, HeaderLink::Memory)),
        None => shown_path.as_ref().and_then(|(path, runtime, shown)| {
            header.find(shown.as_str()).map(|at| {
                (
                    at,
                    shown.as_str(),
                    HeaderLink::File {
                        path: path.clone(),
                        runtime: runtime.clone(),
                    },
                )
            })
        }),
    };
    let title_len = header_title_len(view, tool, &header);
    let parts = ToolHeader {
        id: &id,
        header: &header,
        title_len,
        link,
        chevron: &chevron,
        icon: &icon,
        progress: tool.shown_progress(),
        machine: &machine,
        status: &status,
        approval: &approval,
        background: &background,
        expanded,
    };
    // An open call whose arguments below show the command in full keeps
    // its header to one line.
    let header_row = if expanded && !tool.header_shown_below() {
        parts.open()
    } else {
        parts.folded()
    };
    let failed = summary.failed() || tool.status == ToolStatus::Failed;
    let mut html = format!(
        "<div class=\"rounded-[0.625rem] bg-raised ring-1 transition-shadow {}\" data-tool=\"{}\" data-expanded=\"{expanded}\"{}>{header_row}",
        // A call that failed shows it in a closed fold too.
        if failed {
            "ring-bad/35 hover:ring-bad/50"
        } else {
            "ring-line hover:ring-line-2"
        },
        escape(&id),
        if failed { " data-failed" } else { "" },
    );
    if let Some(delegate) = view.delegates.get(&tool.id) {
        // A subagent started in the background goes on after its call
        // ended, and the call's result only says it started.
        let background = tool.backgrounded || launched_in_background(&tool.arguments);
        let running =
            tool.status == ToolStatus::Running || (background && delegate.activity.is_some());
        // Done, the first lines of its report, unless the row shows it all.
        let report = (!running && !background && !expanded)
            .then(|| report_preview(&tool.display))
            .flatten();
        html.push_str(&delegate_html(delegate, running, report.as_deref()));
    }
    if expanded {
        html.push_str("<div class=\"flex flex-col gap-1 border-t border-line px-2 pt-1 pb-2\" data-tool-body>");
        let arguments = tool.shown_arguments();
        if arguments.is_empty() {
            // As in the TUI: a presentation with argument blocks or a
            // preview is complete as given, and raw arguments are
            // diagnostic detail at `info` and below.
            if !tool.arguments.is_empty()
                && tool.presentation.arguments.is_empty()
                && tool.presentation.preview.is_empty()
                && view.minimum_level <= EventLevel::Info
            {
                html.push_str(&format!(
                    "<div class=\"{NOTE}\">arguments</div><pre class=\"overflow-x-auto whitespace-pre-wrap font-mono text-xs\">{}</pre>",
                    escape(&tool.arguments)
                ));
            }
        } else {
            html.push_str(&format!(
                "<div class=\"{NOTE}\" data-arguments>arguments</div>{}",
                display_html(&arguments, BlockPlace::plain)
            ));
        }
        if let Some(failure) = &tool.failure {
            html.push_str(&format!(
                "<div class=\"text-sm text-bad\">{}</div>",
                escape(failure)
            ));
        }
        let all_key = all_output_key(&id);
        let all = view.expanded.all_output(&tool.id);
        let budget = if all { ALL_OUTPUT_LINES } else { OUTPUT_LINES };
        let (shown, omitted) = within_budget(tool.shown_display(), budget);
        let notice = match (omitted, all) {
            (0, false) => None,
            (0, true) => Some("click to collapse".to_owned()),
            (omitted, false) => Some(format!("… {omitted} more lines (click to expand)")),
            (omitted, true) => Some(format!(
                "… {omitted} more lines (maximum shown; click to collapse)"
            )),
        };
        let notice = notice.map(|notice| {
            format!(
                "<button type=\"button\" data-action=\"toggle-block\" data-block-key=\"{}\" data-more-lines class=\"block min-h-11 w-full rounded-md px-2 text-left text-xs text-muted hover:bg-hover active:bg-press\">{}</button>",
                escape(&all_key),
                escape(&notice)
            )
        });
        // The budget's "N more lines" follows the lines it cut, before the
        // tool's own notes; while it hides lines, the cut block waits to
        // offer its complete output.
        let last = shown
            .iter()
            .rposition(|block| matches!(block, cookie_agent_protocol::Open::Known(_)))
            .filter(|_| omitted > 0);
        html.push_str(&display_html(&shown, |index| BlockPlace {
            call_id: Some(&id),
            index,
            full: tool.full_content(index),
            more: notice.as_deref().filter(|_| last == Some(index)),
            hold_full: last == Some(index) && !all,
        }));
        html.push_str(&cut_result_html(&id, tool.cut.as_ref()));
        if last.is_none()
            && let Some(notice) = &notice
        {
            html.push_str(notice);
        }
        html.push_str("</div>");
    }
    html.push_str("</div>");
    html
}

/// What a call whose result the display view cut offers: a button that
/// reads the whole result, or its read's state.
fn cut_result_html(
    call_id: &str,
    cut: Option<&cookie_agent_client_state::history::CutResult>,
) -> String {
    use cookie_agent_client_state::history::CutState;
    let Some(cut) = cut else {
        return String::new();
    };
    let size = cookie_agent_protocol::human_bytes(cut.bytes);
    let button = |label: String| {
        format!(
            "<button type=\"button\" data-action=\"cut-result\" data-call=\"{}\" class=\"min-h-11 rounded-md px-2 text-left text-xs text-muted hover:bg-hover active:bg-press\">{}</button>",
            escape(call_id),
            escape(&label)
        )
    };
    match &cut.state {
        CutState::Cut => button(format!(
            "… the result is cut short · load all of it ({size})"
        )),
        CutState::Loading => format!(
            "<div class=\"{NOTE}\" data-cut-loading>loading the whole result ({size})…</div>"
        ),
        CutState::Failed(error) => button(format!(
            "… could not load the whole result ({error}) · try again"
        )),
    }
}

/// A row of history the display view has not loaded: a button that reads
/// it, which also reads it when a scroll brings it near the view. One pill,
/// "21 earlier events of this run · Load", in a row of the transcript's
/// normal spacing (docs/site/specs/web-polish.md, B9).
fn history_html(before: u64, skipped: Option<u64>, loading: bool, failed: Option<&str>) -> String {
    let what = match skipped {
        Some(1) => "1 earlier event of this run".to_owned(),
        Some(count) => format!("{count} earlier events of this run"),
        None => "Earlier messages".to_owned(),
    };
    let label = match (loading, failed) {
        (true, _) => format!("Loading {}…", what.to_lowercase()),
        (false, Some(error)) => format!(
            "Could not load {} ({error}) · try again",
            what.to_lowercase()
        ),
        (false, None) => format!("{what} · Load"),
    };
    // While it reads, a spinner in the pill. The row is as tall either way:
    // rows above a reversed scroller grow out of a view resting at the top,
    // and this must show to whoever waits there.
    let reading = if loading {
        "<span class=\"size-3 shrink-0 animate-spin rounded-full border-2 border-line-2 border-t-accent\" aria-hidden=\"true\"></span>"
    } else {
        "<svg class=\"size-3 shrink-0\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\" aria-hidden=\"true\"><path d=\"M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8\"/><path d=\"M3 3v5h5M12 7v5l4 2\"/></svg>"
    };
    format!(
        "<button type=\"button\" data-action=\"history\" data-history=\"{before}\"{}{} class=\"group flex h-14 w-full items-center justify-center px-2 text-center text-xs text-muted\"><span class=\"inline-flex min-h-8 max-w-full items-center gap-2 rounded-full bg-raised px-3 py-1 shadow-[0_0_0_1px_var(--color-line)] transition-colors group-hover:bg-hover group-hover:text-fg-2 group-active:bg-press\">{reading}<span>{}</span></span></button>",
        if failed.is_some() {
            " data-history-failed"
        } else {
            ""
        },
        if loading {
            " data-history-loading aria-busy=\"true\""
        } else {
            ""
        },
        escape(&label),
    )
}

/// The first lines of a finished call's text result, for its folded row:
/// up to two lines, cut at 240 characters.
fn report_preview(
    display: &[cookie_agent_protocol::Open<cookie_agent_protocol::DisplayBlock>],
) -> Option<String> {
    use cookie_agent_protocol::DisplayBlock;
    let text = display.iter().find_map(|block| match block {
        cookie_agent_protocol::Open::Known(
            DisplayBlock::Text { text, .. } | DisplayBlock::Markdown { text, .. },
        ) => Some(text.as_str()),
        _ => None,
    })?;
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(2)
        .collect();
    if lines.is_empty() {
        return None;
    }
    let joined = lines.join(" ");
    Some(match joined.char_indices().nth(240) {
        Some((at, _)) => format!("{}…", joined[..at].trim_end()),
        None => joined,
    })
}

/// Whether a call's `arguments` ask for the background, as a subagent
/// started there does.
fn launched_in_background(arguments: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(arguments)
        .ok()
        .and_then(|arguments| arguments.get("background")?.as_bool())
        .unwrap_or(false)
}

/// A delegate call's subagent: its agent and handle, what it does now, or
/// once done the first lines of its report, and the way to open it
/// (UX review W-I6).
fn delegate_html(delegate: &Delegate, running: bool, report: Option<&str>) -> String {
    let machines = delegate
        .machines
        .iter()
        .map(|name| {
            format!(
                "<span class=\"inline-flex items-center gap-1.5 font-mono\" data-delegate-machine><span class=\"inline-block size-2 shrink-0 rounded-full {}\" aria-hidden=\"true\"></span>{}</span>",
                crate::badges::dot_class(cookie_agent_client_state::badges::badge_hue(name)),
                escape(name)
            )
        })
        .collect::<String>();
    let activity = delegate
        .activity
        .filter(|activity| running || *activity == crate::tree::Activity::WaitingOnBackgroundWork)
        .map(|activity| {
            let mark = if activity == crate::tree::Activity::WaitingOnBackgroundWork {
                svg(icondata::LuHourglass, "")
            } else {
                svg(icondata::LuLoaderCircle, "animate-spin")
            };
            format!(
                "<span class=\"inline-flex items-center gap-1 text-accent\" data-delegate-activity>{mark}{}</span>",
                activity.label()
            )
        })
        .unwrap_or_default();
    // While it runs, the call it makes now and how many it made.
    let step = running
        .then(|| {
            let calls = match delegate.calls {
                0 => String::new(),
                1 => " · 1 tool call so far".to_owned(),
                calls => format!(" · {calls} tool calls so far"),
            };
            match &delegate.step {
                Some(step) => Some(format!(
                    "<span class=\"min-w-0 truncate\" data-delegate-step>{}{}</span>",
                    command_html(step),
                    escape(&calls)
                )),
                None if !calls.is_empty() => Some(format!(
                    "<span class=\"min-w-0 truncate\" data-delegate-step>{}</span>",
                    escape(calls.trim_start_matches(" · "))
                )),
                None => None,
            }
        })
        .flatten()
        .unwrap_or_default();
    let report = report
        .map(|report| {
            format!(
                "<p class=\"mx-2 mb-1.5 border-l-2 border-line-2 pl-2.5 text-[0.8125rem] text-fg-2 line-clamp-3\" data-delegate-report>{}</p>",
                escape(report)
            )
        })
        .unwrap_or_default();
    format!(
        "{report}<div class=\"flex min-w-0 flex-wrap items-center gap-2 px-2 pb-1 {NOTE}\" data-delegate=\"{}\"><span class=\"font-mono\">{}{}</span>{machines}{activity}{step}<span class=\"flex-1\"></span><button type=\"button\" data-action=\"open-session\" data-session=\"{}\" class=\"inline-flex min-h-11 items-center gap-1 rounded-md px-2 text-accent hover:bg-hover active:bg-press lg:min-h-8\">Open{}</button></div>",
        delegate.session_id,
        escape(&delegate.agent),
        delegate
            .handle
            .as_ref()
            .map(|handle| format!(" {}", escape(handle)))
            .unwrap_or_default(),
        delegate.session_id,
        svg(icondata::LuArrowUpRight, ""),
    )
}

#[cfg(test)]
mod tests {
    use cookie_agent_client_state::transcript_mode::TranscriptMode;
    use cookie_agent_client_state::{
        EventLevel, ModelDisplayNames, ProducerMessageStatus, SessionState, TranscriptItem,
    };

    use super::{Delegate, Expanded, TranscriptView, child_html, item_html, item_key, tool_html};

    #[test]
    fn a_delegate_row_shows_background_wait_after_the_call_returns() {
        use crate::tree::Activity;
        let mut delegate = super::Delegate {
            session_id: cookie_agent_protocol::SessionId::new_v7(),
            agent: "worker".to_owned(),
            handle: None,
            activity: Some(Activity::WaitingOnBackgroundWork),
            machines: Vec::new(),
            step: None,
            calls: 0,
        };
        let html = super::delegate_html(&delegate, false, None);
        assert!(html.contains("data-delegate-activity"));
        delegate.activity = Some(Activity::Thinking);
        assert!(!super::delegate_html(&delegate, false, None).contains("data-delegate-activity"));
        assert!(super::delegate_html(&delegate, true, None).contains("data-delegate-activity"));
        delegate.activity = None;
        assert!(!super::delegate_html(&delegate, false, None).contains("data-delegate-activity"));
    }

    #[test]
    fn a_running_subagent_shows_its_step_and_a_finished_one_its_report() {
        let delegate = super::Delegate {
            session_id: cookie_agent_protocol::SessionId::new_v7(),
            agent: "helper".to_owned(),
            handle: Some("helper_1".to_owned()),
            activity: None,
            machines: Vec::new(),
            step: Some("Run cargo test".to_owned()),
            calls: 3,
        };
        let running = super::delegate_html(&delegate, true, None);
        assert!(running.contains("data-delegate-step"), "{running}");
        assert!(running.contains("cargo test"), "{running}");
        assert!(!super::delegate_html(&delegate, false, None).contains("data-delegate-step"));
        let done = super::delegate_html(&delegate, false, Some("All passed."));
        assert!(done.contains("data-delegate-report"), "{done}");
        let report = |text: &str| {
            super::report_preview(&[cookie_agent_protocol::Open::Known(
                cookie_agent_protocol::DisplayBlock::Text {
                    text: text.into(),
                    omitted_lines: None,
                },
            )])
        };
        assert_eq!(
            report("\nFirst.\n\nSecond.\nThird.").as_deref(),
            Some("First. Second.")
        );
        assert_eq!(report("  "), None);
        assert_eq!(
            report(&"x".repeat(300)).map(|text| text.chars().count()),
            Some(241)
        );
    }

    #[test]
    fn a_long_send_failure_shows_one_line_until_opened() {
        let block = cookie_agent_client_state::rows::MessageBlock {
            sent: true,
            peer: None,
            handle: Some("nobody".to_owned()),
            label: "to nobody".to_owned(),
            text: "hello".to_owned(),
        };
        let failure = "no such session `x`; candidates:\n- a_1\n- b_2";
        let toggle = super::MessageToggle::Tool("call");
        let closed = super::message_block_html(&block, &toggle, false, "", Some(failure));
        assert!(closed.contains("no such session `x`; candidates:"));
        assert!(!closed.contains("b_2"));
        let open = super::message_block_html(&block, &toggle, true, "", Some(failure));
        assert!(open.contains("b_2"));
    }

    /// The fold that starts the test replies' first block.
    const FIRST_FOLD: cookie_agent_client_state::transcript_mode::WorkKey =
        cookie_agent_client_state::transcript_mode::WorkKey { item: 1, child: 0 };

    static NO_HOMES: std::sync::LazyLock<cookie_agent_client_state::paths::RuntimeHomes> =
        std::sync::LazyLock::new(Default::default);
    static NO_MACHINES: std::sync::LazyLock<
        cookie_agent_client_state::call_machines::MachineLabels,
    > = std::sync::LazyLock::new(Default::default);

    static NO_DELEGATES: std::sync::LazyLock<
        std::collections::HashMap<cookie_agent_protocol::ToolCallId, Delegate>,
    > = std::sync::LazyLock::new(Default::default);

    /// A thread prompt's message names the webhook that sent it, by the
    /// name the page knows, and draws again when that name changes.
    #[test]
    fn a_thread_prompt_names_its_webhook_and_redraws_when_it_is_renamed() {
        let mut store = cookie_agent_client_state::StateStore::default();
        let mut session_id = None;
        for line in include_str!(
            "../../../engine/tests/fixtures/history/1/coding/01a152fa-2785-7822-b056-5a3ad818855f/events.jsonl"
        )
        .lines()
        {
            let event: cookie_agent_protocol::StoredEvent = serde_json::from_str(line).unwrap();
            session_id = Some(event.session_id);
            store.apply_event(event);
        }
        let session_id = session_id.unwrap();
        let mut state = store.sessions[&session_id].clone();
        let (first, seq) = state
            .transcript
            .iter()
            .find_map(|item| match item {
                TranscriptItem::User { seq, .. } => Some((item.clone(), *seq)),
                _ => None,
            })
            .expect("a user message");
        let owner = cookie_agent_protocol::ThreadOwnerRef::Webhook(
            cookie_agent_protocol::WebhookId::new("wh_w7k2m9qa".to_owned()).expect("webhook id"),
        );
        state
            .thread_prompt_origins
            .insert(seq, cookie_agent_protocol::thread_prompt_origin(&owner));
        let names = ModelDisplayNames::default();
        let expanded = Expanded::default();
        let named = [(owner.clone(), "GitHub issues".to_owned())];
        let renamed = [(owner, "Issues".to_owned())];
        let view = |owners| TranscriptView {
            session_id,
            state: &state,
            names: &names,
            minimum_level: EventLevel::Warning,
            expanded: &expanded,
            delegates: &NO_DELEGATES,
            homes: &NO_HOMES,
            machines: &NO_MACHINES,
            thread_owners: owners,
            transcript: TranscriptMode::Full,
            now: jiff::Timestamp::UNIX_EPOCH,
            compaction_waits: 0,
        };
        let rows = super::transcript_rows(&view(&named), None, &mut super::RowCache::default());
        let html = rows
            .order
            .iter()
            .filter_map(|id| match &rows.html[id] {
                super::RowHtml::Html(html) => Some(html.to_string()),
                super::RowHtml::Reply { .. } => None,
            })
            .collect::<String>();
        assert_eq!(html.matches("data-thread-prompt-label").count(), 1);
        assert!(
            html.contains("GitHub issues"),
            "the label does not name its webhook"
        );
        assert_ne!(
            super::item_key(&view(&named), &first),
            super::item_key(&view(&renamed), &first)
        );
    }

    /// The task an agent delegated the session with shows as its parent's
    /// message: under the parent's label, without its `<agent_message>`
    /// element, the hint on how to reply folded in it, and draws again when
    /// the hint opens.
    #[test]
    fn a_delegated_task_shows_as_the_parents_message() {
        let mut store = cookie_agent_client_state::StateStore::default();
        let mut session_id = None;
        for line in include_str!(
            "../../../engine/tests/fixtures/history/1/coding/01a152fa-2785-7822-b056-5a3ad818855f/events.jsonl"
        )
        .lines()
        {
            let event: cookie_agent_protocol::StoredEvent = serde_json::from_str(line).unwrap();
            session_id = Some(event.session_id);
            store.apply_event(event);
        }
        let session_id = session_id.unwrap();
        let mut state = store.sessions[&session_id].clone();
        let parent = cookie_agent_protocol::SessionId::new_v7();
        state.parent_session = Some(parent);
        let (first, seq) = state
            .transcript
            .iter()
            .find_map(|item| match item {
                TranscriptItem::User { seq, .. } => Some((item.clone(), *seq)),
                _ => None,
            })
            .expect("a user message");
        let text = "<agent_message from=\"main_1a2b3c4d\">\nSurvey the module.\n\n[reply in your final answer: it reaches `main_1a2b3c4d` when this turn ends]\n</agent_message>";
        state.delegated_tasks.insert(
            seq,
            (
                cookie_agent_client_state::rows::MessageBubble {
                    sender: Some(parent),
                    label: "from parent agent main_1a2b3c4d".to_owned(),
                },
                text.to_owned(),
            ),
        );
        let names = ModelDisplayNames::default();
        let closed = Expanded::default();
        let mut open = Expanded::default();
        open.toggle(&format!("user:{seq}"));
        let view = |expanded| TranscriptView {
            session_id,
            state: &state,
            names: &names,
            minimum_level: EventLevel::Warning,
            expanded,
            delegates: &NO_DELEGATES,
            homes: &NO_HOMES,
            machines: &NO_MACHINES,
            thread_owners: &[],
            transcript: TranscriptMode::Full,
            now: jiff::Timestamp::UNIX_EPOCH,
            compaction_waits: 0,
        };
        let html = super::item_html(&view(&closed), &first).expect("the task's row");
        assert!(html.contains("data-bubble-source"), "{html}");
        assert!(
            html.contains(&format!("data-session=\"{parent}\"")),
            "{html}"
        );
        assert!(html.contains("Survey the module."), "{html}");
        assert!(!html.contains("agent_message&gt;"), "{html}");
        assert!(!html.contains("data-reply-hint"), "{html}");
        let html = super::item_html(&view(&open), &first).expect("the task's row");
        assert!(html.contains("data-reply-hint"), "{html}");
        assert_ne!(
            super::item_key(&view(&closed), &first),
            super::item_key(&view(&open), &first)
        );
    }

    #[test]
    fn messages_and_finished_replies_carry_their_icons_and_the_newest_keep_them_shown() {
        // The `coding` golden history: four user messages, five finished
        // runs, the last the session's end.
        let mut store = cookie_agent_client_state::StateStore::default();
        let mut session_id = None;
        for line in include_str!(
            "../../../engine/tests/fixtures/history/1/coding/01a152fa-2785-7822-b056-5a3ad818855f/events.jsonl"
        )
        .lines()
        {
            let event: cookie_agent_protocol::StoredEvent = serde_json::from_str(line).unwrap();
            session_id = Some(event.session_id);
            store.apply_event(event);
        }
        let session_id = session_id.unwrap();
        let state = &store.sessions[&session_id];
        let names = ModelDisplayNames::default();
        let expanded = Expanded::default();
        let view = TranscriptView {
            session_id,
            state,
            names: &names,
            minimum_level: EventLevel::Warning,
            expanded: &expanded,
            delegates: &NO_DELEGATES,
            homes: &NO_HOMES,
            machines: &NO_MACHINES,
            thread_owners: &[],
            transcript: TranscriptMode::Full,
            now: jiff::Timestamp::UNIX_EPOCH,
            compaction_waits: 0,
        };
        let rows = super::transcript_rows(&view, None, &mut super::RowCache::default());
        let html = rows
            .order
            .iter()
            .map(|id| match &rows.html[id] {
                super::RowHtml::Html(html) => html.to_string(),
                super::RowHtml::Reply { parts, .. } => parts
                    .iter()
                    .map(|(_, part)| match part {
                        super::PartHtml::Html(part) => part.to_string(),
                        super::PartHtml::Markdown(blocks) => blocks.concat(),
                    })
                    .collect(),
            })
            .collect::<String>();
        let users = state
            .transcript
            .iter()
            .filter(|item| matches!(item, TranscriptItem::User { .. }))
            .count();
        let replies = state
            .transcript
            .iter()
            .filter(|item| state.reply_cut(item.id()).is_some())
            .count();
        assert_eq!((users, replies), (4, 5));
        for action in ["copy", "revert", "fork"] {
            assert_eq!(
                html.matches(&format!("data-action=\"message-{action}\""))
                    .count(),
                users
            );
            assert_eq!(
                html.matches(&format!("data-action=\"reply-{action}\""))
                    .count(),
                replies
            );
        }
        // The newest message's and reply's always show.
        assert_eq!(html.matches("data-message-actions data-latest").count(), 2);
        // Only the last reply has nothing after it to revert.
        assert_eq!(html.matches(" disabled ").count(), 1);
        let last = html.rfind("data-action=\"reply-revert\"").unwrap();
        assert!(
            html[last..]
                .split('>')
                .next()
                .unwrap()
                .contains(" disabled")
        );
    }

    /// A completed call with raw `arguments`, presented with `presentation`.
    fn tool(
        presentation: cookie_agent_protocol::PreparedPresentation,
        arguments: &str,
    ) -> cookie_agent_client_state::ToolCallState {
        let name = presentation.title.to_string();
        let presentation = cookie_agent_protocol::ToolPresentation::new(
            presentation,
            cookie_agent_protocol::ToolIdentity {
                name: name.clone(),
                published_name: name,
                source: None,
            },
        );
        let owner = cookie_agent_protocol::AssistantToolCallRef {
            model_turn_seq: 1,
            content_index: 0,
            model_call_id: cookie_agent_protocol::ModelCallId::new("call-1").expect("call ID"),
            provider_item_id: None,
        };
        let mut tool = cookie_agent_client_state::ToolCallState::started(
            cookie_agent_protocol::ToolCallId::new_v7(),
            owner,
            presentation,
            arguments.into(),
        );
        tool.status = cookie_agent_client_state::ToolStatus::Completed;
        tool
    }

    /// A `Run` call of `command`, with `command` as its primary argument and
    /// a key/value argument block that repeats it beside one that does not.
    fn run(title: &str, command: &str) -> cookie_agent_client_state::ToolCallState {
        let presentation = cookie_agent_protocol::PreparedPresentation::new(
            cookie_agent_protocol::SafeDisplayText::new(title).expect("title"),
            Some(cookie_agent_protocol::BoundedDisplayText::new(command).expect("argument")),
        )
        .with_hint("shell")
        .with_arguments([cookie_agent_protocol::DisplayBlock::KeyValue {
            entries: vec![
                cookie_agent_protocol::KeyValueEntry {
                    key: "command".into(),
                    value: command.into(),
                },
                cookie_agent_protocol::KeyValueEntry {
                    key: "timeout".into(),
                    value: "30s".into(),
                },
            ],
            omitted_entries: None,
        }]);
        tool(presentation, "{}")
    }

    fn rendered(tool: &cookie_agent_client_state::ToolCallState, expanded: &Expanded) -> String {
        let state = SessionState::default();
        let names = ModelDisplayNames::default();
        let view = TranscriptView {
            session_id: cookie_agent_protocol::SessionId::new_v7(),
            state: &state,
            names: &names,
            minimum_level: EventLevel::Warning,
            expanded,
            delegates: &NO_DELEGATES,
            homes: &NO_HOMES,
            machines: &NO_MACHINES,
            thread_owners: &[],
            transcript: TranscriptMode::Full,
            now: jiff::Timestamp::UNIX_EPOCH,
            compaction_waits: 0,
        };
        tool_html(&view, tool)
    }

    /// Labels for a session attached to `local` and `unicorn`.
    fn two_machines() -> (
        SessionState,
        cookie_agent_client_state::call_machines::MachineLabels,
    ) {
        use cookie_agent_protocol::{
            AttachmentName, CapabilityName, EventPayload, MachineName, RuntimeId, RuntimeKind,
            RuntimeLifetime, RuntimeListing, RuntimesListResult,
        };
        let mut state = SessionState::default();
        let mut listing = Vec::new();
        for (id, machine) in [("local", "yunhao-labserver"), ("unicorn", "unicorn")] {
            state
                .runtime_attachments
                .observe(&EventPayload::RuntimeAttached {
                    name: AttachmentName::new(format!("{id}_work")).unwrap(),
                    runtime_id: RuntimeId::new(id).unwrap(),
                    capability: CapabilityName::coding(),
                    kind: RuntimeKind::new("coding").unwrap(),
                    workspace: None,
                });
            listing.push(RuntimeListing {
                runtime_id: RuntimeId::new(id).unwrap(),
                per_session: false,
                connection_history: None,
                lifetime: RuntimeLifetime::Spawned,
                connected: true,
                capabilities: Vec::new(),
                platform: None,
                machine: Some(MachineName::new(machine).unwrap()),
                home: None,
                message: None,
                active_runs: 0,
                background_calls: 0,
            });
        }
        let machines = cookie_agent_client_state::call_machines::RuntimeMachines::from_listing(
            &RuntimesListResult {
                runtimes: listing,
                instances: Vec::new(),
            },
        );
        let labels = cookie_agent_client_state::call_machines::MachineLabels::of_session(
            &state,
            Some(&machines),
        );
        (state, labels)
    }

    #[test]
    fn a_finished_work_row_carries_its_machines_named_and_merged() {
        let (_, labels) = two_machines();
        let row =
            |live: bool, runtimes: &[&str]| cookie_agent_client_state::transcript_mode::WorkRow {
                summary: cookie_agent_client_state::transcript_mode::WorkSummary {
                    live,
                    stopped: false,
                    elapsed: std::time::Duration::from_secs(83),
                    tool_calls: 7,
                    failed: 0,
                    runtimes: runtimes
                        .iter()
                        .map(|id| cookie_agent_protocol::RuntimeId::new(*id).unwrap())
                        .collect(),
                    seen: Vec::new(),
                    silent: false,
                    wakeups: 0,
                    partial: false,
                },
                lines: None,
            };
        let key = cookie_agent_client_state::transcript_mode::WorkKey { item: 1, child: 0 };
        let both = super::work_row_html(key, &row(false, &["local", "unicorn"]), false, &labels);
        assert!(super::fills_in(&both), "{both}");
        let merged = both
            .split("data-work-machines-merged hidden>")
            .nth(1)
            .expect("the merged form, hidden until the page fits it");
        assert!(merged.contains("2 machines"), "{both}");
        assert!(merged.contains("yunhao-labserver, unicorn"), "{both}");
        // One machine merges to its dot, with no count.
        let one = super::work_row_html(key, &row(false, &["unicorn"]), false, &labels);
        assert!(one.contains("data-work-machines-merged"), "{one}");
        assert!(!one.contains("1 machine"), "{one}");
        // A live row names none.
        let live = super::work_row_html(key, &row(true, &["local", "unicorn"]), false, &labels);
        assert!(!live.contains("data-work-machines"), "{live}");
    }

    #[test]
    fn a_calls_machine_shows_on_either_form_of_its_header() {
        let (state, labels) = two_machines();
        let names = ModelDisplayNames::default();
        let expanded = Expanded::default();
        let view = TranscriptView {
            session_id: cookie_agent_protocol::SessionId::new_v7(),
            state: &state,
            names: &names,
            minimum_level: EventLevel::Warning,
            expanded: &expanded,
            delegates: &NO_DELEGATES,
            homes: &NO_HOMES,
            machines: &labels,
            thread_owners: &[],
            transcript: TranscriptMode::Full,
            now: jiff::Timestamp::UNIX_EPOCH,
            compaction_waits: 0,
        };
        let source = |id: &str| {
            cookie_agent_protocol::Open::Known(cookie_agent_protocol::ToolSource::Runtime {
                runtime_id: cookie_agent_protocol::RuntimeId::new(id).unwrap(),
                attachment: cookie_agent_protocol::AttachmentName::new("work").unwrap(),
                capability: cookie_agent_protocol::CapabilityName::coding(),
            })
        };
        let labelled = |title: &str, primary: Option<&str>, on: Option<&str>| {
            let mut call = tool(
                cookie_agent_protocol::PreparedPresentation::new(
                    cookie_agent_protocol::SafeDisplayText::new(title).unwrap(),
                    primary.map(|primary| {
                        cookie_agent_protocol::BoundedDisplayText::new(primary).unwrap()
                    }),
                ),
                "{}",
            );
            call.presentation.tool.source = on.map(source);
            tool_html(&view, &call)
        };
        let plain = labelled("Read a.txt", None, Some("unicorn"));
        assert!(plain.contains("data-tool-machine"), "{plain}");
        assert!(plain.contains("title=\"unicorn\""), "{plain}");
        let memory = labelled(
            "Read memory",
            Some("project://cookie/release"),
            Some("local"),
        );
        assert!(memory.contains("data-memory-link"), "{memory}");
        assert!(memory.contains("data-tool-machine"), "{memory}");
        assert!(memory.contains("yunhao-labserver"), "{memory}");
        // A global tool, or one on no machine, stands bare.
        assert!(!labelled("Search memory", None, Some("global")).contains("data-tool-machine"));
        assert!(!labelled("Search memory", None, None).contains("data-tool-machine"));
    }

    /// The text of the header's title span.
    /// The header's text, its code spans' tags left out.
    fn header(html: &str) -> String {
        let start = html.find("data-header>").expect("a header") + "data-header>".len();
        let body = &html[start..];
        let mut text = String::new();
        let mut depth = 0usize;
        let mut rest = body;
        while let Some(at) = rest.find('<') {
            text.push_str(&rest[..at]);
            let tag_end = rest[at..].find('>').expect("a tag's end") + at;
            let tag = &rest[at..=tag_end];
            if tag.starts_with("</") {
                if depth == 0 {
                    return text;
                }
                depth -= 1;
            } else {
                depth += 1;
            }
            rest = &rest[tag_end + 1..];
        }
        text
    }

    #[test]
    fn thinking_stays_open_from_the_expanded_set_whatever_draws_again() {
        let state = SessionState::default();
        let names = ModelDisplayNames::default();
        let thinking = cookie_agent_client_state::AssistantChild::Thinking {
            id: 7,
            version: 0,
            text: "weighing the options".into(),
        };
        let draw = |expanded: &Expanded| {
            let view = TranscriptView {
                session_id: cookie_agent_protocol::SessionId::new_v7(),
                state: &state,
                names: &names,
                minimum_level: EventLevel::Warning,
                expanded,
                delegates: &NO_DELEGATES,
                homes: &NO_HOMES,
                machines: &NO_MACHINES,
                thread_owners: &[],
                transcript: TranscriptMode::Full,
                now: jiff::Timestamp::UNIX_EPOCH,
                compaction_waits: 0,
            };
            child_html(&view, 1, &thinking)
        };
        let folded = draw(&Expanded::default());
        assert!(folded.contains("data-block-key=\"thinking:7\""), "{folded}");
        assert!(folded.contains("aria-expanded=\"false\""), "{folded}");
        assert!(!folded.contains("weighing the options"), "{folded}");
        let open = draw(&Expanded::from_iter(["thinking:7".to_owned()]));
        assert!(open.contains("aria-expanded=\"true\""), "{open}");
        assert!(open.contains("weighing the options"), "{open}");
    }

    #[test]
    fn an_open_header_holds_the_whole_title_and_argument() {
        let command = format!("printf {}", "a-long-argument ".repeat(20));
        let call = run("Run", &command);
        let folded = rendered(&call, &Expanded::default());
        let open = rendered(&call, &Expanded::from_iter([call.id.to_string()]));
        // The header holds the whole argument folded or open.
        assert_eq!(header(&open), header(&folded));
        assert!(
            header(&open).ends_with(command.trim_end()),
            "{}",
            header(&open)
        );
    }

    #[test]
    fn the_collapsed_header_shows_the_title_and_the_argument_it_does_not_name() {
        let named = run("Run `cargo test`", "cargo test");
        let html = rendered(&named, &Expanded::default());
        // The title's code span is drawn as code, without its backticks.
        assert_eq!(header(&html), "Run cargo test");
        let unnamed = run("Run a command", "cargo test");
        assert_eq!(
            header(&rendered(&unnamed, &Expanded::default())),
            "Run a command cargo test"
        );
        // Collapsed: no arguments and no output.
        assert!(html.contains("aria-expanded=\"false\""), "{html}");
        assert!(!html.contains("data-tool-body"), "{html}");
        assert!(!html.contains("timeout"), "{html}");
    }

    /// A memory tool call is one row whose header links to the memory, a
    /// target of its own beside the halves that toggle, and whose open
    /// body shows the change as a diff.
    #[test]
    fn a_memory_call_links_its_url_and_opens_to_its_diff() {
        let mut call = tool(
            cookie_agent_protocol::PreparedPresentation::new(
                cookie_agent_protocol::SafeDisplayText::new("Edit memory agent://builder")
                    .expect("title"),
                Some(
                    cookie_agent_protocol::BoundedDisplayText::new("agent://builder")
                        .expect("argument"),
                ),
            )
            .with_hint("file_edit"),
            "{}",
        );
        call.display = vec![cookie_agent_protocol::Open::Known(
            cookie_agent_protocol::DisplayBlock::Diff(cookie_agent_protocol::DiffBlock {
                path: "agent://builder".into(),
                old_path: None,
                language: Some("markdown".into()),
                change: cookie_agent_protocol::DiffChange::Modified,
                hunks: vec![cookie_agent_protocol::DiffHunk {
                    old_start: 4,
                    old_lines: 2,
                    new_start: 4,
                    new_lines: 2,
                    lines: vec![
                        cookie_agent_protocol::DiffLine {
                            op: cookie_agent_protocol::DiffLineOp::Context,
                            text: "---".into(),
                        },
                        cookie_agent_protocol::DiffLine {
                            op: cookie_agent_protocol::DiffLineOp::Remove,
                            text: "- old lesson".into(),
                        },
                        cookie_agent_protocol::DiffLine {
                            op: cookie_agent_protocol::DiffLineOp::Add,
                            text: "- new lesson".into(),
                        },
                    ],
                }],
                added: 1,
                removed: 1,
                omitted: None,
                as_of: cookie_agent_protocol::DiffAsOf::Execute,
                full: None,
            }),
        )];
        let folded = rendered(&call, &Expanded::default());
        assert_eq!(header(&folded), "Edit memory");
        let link = "<button type=\"button\" data-action=\"open-memory\" data-memory-url=\"agent://builder\"";
        assert_eq!(folded.matches(link).count(), 1, "{folded}");
        // The link is no part of a toggle: it sits between the two.
        let at = folded.find(link).expect("the link");
        let before = &folded[..at];
        assert!(before.ends_with("</button>"), "{folded}");
        assert_eq!(folded.matches("data-action=\"toggle-tool\"").count(), 2);
        assert!(!folded.contains("data-tool-body"), "{folded}");
        let open = rendered(&call, &Expanded::from_iter([call.id.to_string()]));
        assert!(open.contains("data-tool-body"), "{open}");
        assert!(open.contains("data-kind=\"diff\""), "{open}");
        assert!(open.contains("agent://builder · modified"), "{open}");
        assert!(open.contains("- new lesson"), "{open}");
        // A call whose argument is no memory URL keeps one toggle.
        let plain = rendered(&run("Run a command", "user:// x"), &Expanded::default());
        assert!(!plain.contains("open-memory"), "{plain}");
        assert_eq!(plain.matches("data-action=\"toggle-tool\"").count(), 1);
    }

    #[test]
    fn the_open_row_shows_arguments_without_the_one_the_header_shows() {
        let call = run("Run a command", "cargo test");
        let html = rendered(&call, &Expanded::from_iter([call.id.to_string()]));
        assert!(html.contains("aria-expanded=\"true\""), "{html}");
        assert!(html.contains("data-arguments>arguments<"), "{html}");
        assert!(html.contains("timeout"), "{html}");
        assert!(!html.contains(">command</dt>"), "{html}");
        assert_eq!(call.shown_arguments().len(), 1);
    }

    #[test]
    fn a_running_call_shows_its_progress_while_collapsed() {
        let mut call = run("Run a command", "sleep 8");
        call.status = cookie_agent_client_state::ToolStatus::Running;
        call.progress = Some("compiling\n12 of 40".into());
        let html = rendered(&call, &Expanded::default());
        assert!(
            html.contains("data-progress>· compiling 12 of 40<"),
            "{html}"
        );
    }

    #[test]
    fn long_output_stops_at_the_row_budget_until_expanded() {
        let mut call = run("Run a command", "seq 100");
        let lines = (1..=100)
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        call.display = vec![cookie_agent_protocol::Open::Known(
            cookie_agent_protocol::DisplayBlock::text(lines),
        )];
        let id = call.id.to_string();
        let open = rendered(&call, &Expanded::from_iter([id.clone()]));
        assert!(open.contains("… 36 more lines (click to expand)"), "{open}");
        assert!(!open.contains("\n65"), "{open}");
        let all = rendered(
            &call,
            &Expanded::from_iter([id.clone(), super::all_output_key(&id)]),
        );
        assert!(all.contains("\n100"), "{all}");
        assert!(all.contains("click to collapse"), "{all}");
    }

    #[test]
    fn a_cut_output_offers_more_lines_first_and_its_complete_output_once_expanded() {
        let mut call = run("Run a command", "seq 400");
        let text = (1..=375)
            .map(|line| format!("{line}\n"))
            .collect::<String>();
        call.display = vec![cookie_agent_protocol::Open::Known(
            cookie_agent_protocol::DisplayBlock::Terminal {
                segments: vec![cookie_agent_protocol::TerminalSegment {
                    stream: cookie_agent_protocol::TerminalStream::Stdout,
                    text,
                }],
                exit_code: Some(0),
                omitted_lines: Some(25),
                full: Some(
                    serde_json::from_value(serde_json::json!({
                        "sha256": "a".repeat(64),
                        "byte_length": 2048,
                        "media_type": "text/plain",
                    }))
                    .expect("artifact"),
                ),
            },
        )];
        let id = call.id.to_string();
        let open = rendered(&call, &Expanded::from_iter([id.clone()]));
        // The budget's control sits right after the cut lines, before the
        // tool's own note of what it left out, and is the only way on.
        let more = open.find("data-more-lines").expect("more lines");
        let lines = open.find("</pre>").expect("lines");
        let omitted = open.find("25 lines omitted").expect("tool note");
        assert!(lines < more && more < omitted, "{open}");
        assert!(!open.contains("data-action=\"full\""), "{open}");
        // Expanded to the budget, it offers the complete output.
        let all = rendered(
            &call,
            &Expanded::from_iter([id.clone(), super::all_output_key(&id)]),
        );
        assert!(all.contains("data-action=\"full\""), "{all}");
        assert_eq!(all.matches("data-more-lines").count(), 1, "{all}");
    }

    #[test]
    fn raw_arguments_show_only_without_blocks_or_a_preview_at_info() {
        let state = SessionState::default();
        let names = ModelDisplayNames::default();
        let plain = tool(
            cookie_agent_protocol::PreparedPresentation::new(
                cookie_agent_protocol::SafeDisplayText::new("Lookup").expect("title"),
                None,
            ),
            r#"{"query":"raw-marker"}"#,
        );
        let previewed = tool(
            cookie_agent_protocol::PreparedPresentation::new(
                cookie_agent_protocol::SafeDisplayText::new("Edit a.rs").expect("title"),
                None,
            )
            .with_preview([cookie_agent_protocol::DisplayBlock::text("the preview")]),
            r#"{"path":"a.rs","new_string":"raw-marker"}"#,
        );
        let expanded = Expanded::from_iter([plain.id.to_string(), previewed.id.to_string()]);
        let view = |minimum_level| TranscriptView {
            session_id: cookie_agent_protocol::SessionId::new_v7(),
            state: &state,
            names: &names,
            minimum_level,
            expanded: &expanded,
            delegates: &NO_DELEGATES,
            homes: &NO_HOMES,
            machines: &NO_MACHINES,
            thread_owners: &[],
            transcript: TranscriptMode::Full,
            now: jiff::Timestamp::UNIX_EPOCH,
            compaction_waits: 0,
        };
        assert!(tool_html(&view(EventLevel::Info), &plain).contains("raw-marker"));
        assert!(!tool_html(&view(EventLevel::Warning), &plain).contains("raw-marker"));
        let previewed_html = tool_html(&view(EventLevel::Debug), &previewed);
        assert!(!previewed_html.contains("raw-marker"), "{previewed_html}");
    }

    #[test]
    fn rows_below_the_event_level_are_hidden_and_text_is_escaped() {
        let state = SessionState::default();
        let names = ModelDisplayNames::default();
        let expanded = Expanded::default();
        let session_id = cookie_agent_protocol::SessionId::new_v7();
        let view = |minimum_level| TranscriptView {
            session_id,
            state: &state,
            names: &names,
            minimum_level,
            expanded: &expanded,
            delegates: &NO_DELEGATES,
            homes: &NO_HOMES,
            machines: &NO_MACHINES,
            thread_owners: &[],
            transcript: TranscriptMode::Full,
            now: jiff::Timestamp::UNIX_EPOCH,
            compaction_waits: 0,
        };
        let row = TranscriptItem::internal("<careful>");
        let shown = item_html(&view(EventLevel::Info), &row).expect("shown");
        assert!(shown.contains("&lt;careful&gt;"), "{shown}");
        assert_eq!(item_html(&view(EventLevel::Warning), &row), None);
        assert_ne!(
            item_key(&view(EventLevel::Info), &row),
            item_key(&view(EventLevel::Warning), &row)
        );
        let user =
            item_html(&view(EventLevel::Info), &TranscriptItem::user("hi <b>")).expect("user");
        assert!(user.contains("hi &lt;b&gt;"), "{user}");
        // Item IDs repeat across sessions: the same item of another session
        // keys apart, so switching sessions never shows a stale row.
        let other = TranscriptView {
            session_id: cookie_agent_protocol::SessionId::new_v7(),
            ..view(EventLevel::Info)
        };
        assert_ne!(
            item_key(&view(EventLevel::Info), &row),
            item_key(&other, &row)
        );
    }

    /// An ended background command's row says it settles only while it
    /// does, and its key changes with that, so the page draws it again.
    #[test]
    fn a_settling_background_command_draws_again_when_it_stops_settling() {
        let at = |seconds| jiff::Timestamp::new(seconds, 0).unwrap();
        let state = SessionState::default();
        let names = ModelDisplayNames::default();
        let expanded = Expanded::default();
        let session_id = cookie_agent_protocol::SessionId::new_v7();
        let view = |now| TranscriptView {
            session_id,
            state: &state,
            names: &names,
            minimum_level: EventLevel::Warning,
            expanded: &expanded,
            delegates: &NO_DELEGATES,
            homes: &NO_HOMES,
            machines: &NO_MACHINES,
            thread_owners: &[],
            transcript: TranscriptMode::Full,
            now,
            compaction_waits: 0,
        };
        let item = TranscriptItem::AgentBackgroundEnded {
            id: 5,
            seq: 5,
            ended_at: at(1000),
            ended: serde_json::from_value(serde_json::json!({
                "tool_call_id": cookie_agent_protocol::ToolCallId::new_v7(),
                "tool": "Bash",
                "display": "npm run dev",
                "started_at": "2026-10-29T10:00:00Z"
            }))
            .expect("background ended"),
        };
        let window = i64::try_from(cookie_agent_protocol::ACP_BACKGROUND_SETTLE.as_secs()).unwrap();
        let settling = view(at(1000));
        let settled = view(at(1000 + window));
        assert_ne!(item_key(&settling, &item), item_key(&settled, &item));
        assert_ne!(item_html(&settling, &item), item_html(&settled, &item));
        // Within the window, nothing changes for the time passing.
        assert_eq!(
            item_key(&settling, &item),
            item_key(&view(at(1000 + window - 1)), &item)
        );
    }

    /// A compaction's row draws again as its whole seconds and what waits
    /// behind it change, not for less.
    #[test]
    fn a_compaction_row_draws_again_with_its_time_and_what_waits() {
        let at = |millis| jiff::Timestamp::from_millisecond(millis).unwrap();
        let item = TranscriptItem::Compacting {
            id: 5,
            version: 0,
            seq: 5,
            source: cookie_agent_client_state::CompactingSource::Native {
                model: "test".into(),
            },
            native: None,
            tokens: Some(182_000),
        };
        let mut state = SessionState::default();
        state.item_times.insert(5, at(1_000_000));
        let names = ModelDisplayNames::default();
        let expanded = Expanded::default();
        let session_id = cookie_agent_protocol::SessionId::new_v7();
        let view = |now, compaction_waits| TranscriptView {
            session_id,
            state: &state,
            names: &names,
            minimum_level: EventLevel::Warning,
            expanded: &expanded,
            delegates: &NO_DELEGATES,
            homes: &NO_HOMES,
            machines: &NO_MACHINES,
            thread_owners: &[],
            transcript: TranscriptMode::Full,
            now,
            compaction_waits,
        };
        let key = |now, waits| item_key(&view(at(now), waits), &item);
        assert_eq!(key(1_012_000, 0), key(1_012_900, 0));
        assert_ne!(key(1_012_900, 0), key(1_013_000, 0));
        assert_ne!(key(1_012_000, 0), key(1_012_000, 1));
        assert_ne!(
            item_html(&view(at(1_012_000), 0), &item),
            item_html(&view(at(1_013_000), 1), &item)
        );
    }

    /// A compaction's divider draws again when the session's model
    /// changes, which decides what it says the model continues from, and
    /// a failed one when its offer to compact again comes or goes.
    #[test]
    fn a_compaction_divider_draws_again_when_the_model_or_its_retry_changes() {
        let max = cookie_agent_protocol::SummaryByteLimit::new(1024).unwrap();
        let commit = cookie_agent_protocol::ContextCheckpointCommit {
            reason: None,
            context_fresh: false,
            memory_in_summary: false,
            checkpoint: cookie_agent_protocol::ContextCheckpoint::InternalSummary {
                checkpoint: cookie_agent_protocol::InternalSummaryCheckpoint::new(
                    "## Goal\nPort the importer.".into(),
                    cookie_agent_protocol::InternalAgentInvocationId::new_v7(),
                    cookie_agent_protocol::InternalAgentRunId::new_v7(),
                    max,
                )
                .unwrap(),
                native: None,
                folded_tools: Vec::new(),
            },
            boundaries: cookie_agent_protocol::ContextCheckpointBoundaries {
                source_from_seq: 1,
                source_through_seq: 2,
                recent_from_seq: None,
                input_through_seq: 2,
                prior_checkpoint_seq: None,
            },
            budgets: cookie_agent_protocol::ContextCheckpointBudgets {
                context_limit_tokens: 200_000,
                trigger_tokens: 140_000,
                input_tokens_before: 182_000,
                input_tokens_after: 14_000,
                keep_recent_tokens: 0,
                max_summary_bytes: max,
            },
        };
        let compaction = TranscriptItem::Compaction {
            id: 5,
            version: 0,
            seq: 5,
            commit: Box::new(commit),
            failed_native: None,
        };
        let failed = TranscriptItem::CompactionFailed {
            id: 6,
            seq: 6,
            reason: "timed out".into(),
            tokens: Some(182_000),
        };
        let names = ModelDisplayNames::default();
        let expanded = Expanded::default();
        let session_id = cookie_agent_protocol::SessionId::new_v7();
        let key = |state: &SessionState, item: &TranscriptItem| {
            item_key(
                &TranscriptView {
                    session_id,
                    state,
                    names: &names,
                    minimum_level: EventLevel::Warning,
                    expanded: &expanded,
                    delegates: &NO_DELEGATES,
                    homes: &NO_HOMES,
                    machines: &NO_MACHINES,
                    thread_owners: &[],
                    transcript: TranscriptMode::Full,
                    now: jiff::Timestamp::UNIX_EPOCH,
                    compaction_waits: 0,
                },
                item,
            )
        };
        let mut state = SessionState {
            transcript: vec![compaction.clone(), failed.clone()],
            ..SessionState::default()
        };
        let before = (key(&state, &compaction), key(&state, &failed));
        let selection: cookie_agent_protocol::RunSelection = serde_json::from_value(
            serde_json::json!({"agent": "build", "model": {"model": "openai/gpt-5.2", "variant": null}}),
        )
        .unwrap();
        state.model_selection.apply(
            None,
            &cookie_agent_protocol::EventPayload::SessionModelSelected { selection },
        );
        assert_ne!(key(&state, &compaction), before.0);
        assert_eq!(key(&state, &failed), before.1);
        state.active_run = Some(cookie_agent_protocol::RunId::new_v7());
        assert_ne!(key(&state, &failed), before.1);
    }

    #[test]
    fn producer_messages_fold_under_their_summary_and_open_on_a_click() {
        let state = SessionState::default();
        let names = ModelDisplayNames::default();
        let message_id = cookie_agent_protocol::ProducerMessageId::new_v7();
        let row = |status| TranscriptItem::ProducerMessage {
            id: 1,
            seq: 4,
            accepted_at: jiff::Timestamp::UNIX_EPOCH,
            message_id,
            producer_owner: cookie_agent_protocol::ProducerOwner::GoalControl {
                goal_id: cookie_agent_protocol::GoalId::new_v7(),
            },
            mode: cookie_agent_protocol::ProducerDeliveryMode::Steer,
            body: "[engine goal control]\nThe goal <x> was paused.".into(),
            summary: None,
            reminder: None,
            status,
        };
        let collapsed = Expanded::default();
        let opened = Expanded::from_iter([format!("producer:{message_id}")]);
        let view = |expanded| TranscriptView {
            session_id: cookie_agent_protocol::SessionId::new_v7(),
            state: &state,
            names: &names,
            minimum_level: EventLevel::Warning,
            expanded,
            delegates: &NO_DELEGATES,
            homes: &NO_HOMES,
            machines: &NO_MACHINES,
            thread_owners: &[],
            transcript: TranscriptMode::Full,
            now: jiff::Timestamp::UNIX_EPOCH,
            compaction_waits: 0,
        };
        let consumed = row(ProducerMessageStatus::Consumed);
        let folded = item_html(&view(&collapsed), &consumed).expect("shown");
        assert!(folded.contains("goal control · steer"), "{folded}");
        assert!(!folded.contains("engine goal control"), "{folded}");
        let open = item_html(&view(&opened), &consumed).expect("shown");
        assert!(open.contains("The goal &lt;x&gt; was paused."), "{open}");
        assert_eq!(
            item_html(&view(&collapsed), &row(ProducerMessageStatus::Pending)),
            None
        );
        assert_eq!(
            item_html(&view(&collapsed), &row(ProducerMessageStatus::Discarded)),
            None
        );
    }

    #[test]
    fn model_input_folds_to_its_header_and_opens_to_the_text_the_model_reads() {
        let state = SessionState::default();
        let names = ModelDisplayNames::default();
        let row = TranscriptItem::ModelInput {
            id: 1,
            version: 0,
            seq: 7,
            kind: cookie_agent_client_state::model_input::ModelInputKind::Memory,
            header: "memory · 2 lines".into(),
            text: "<system-reminder>\n# Memory".into(),
        };
        let collapsed = Expanded::default();
        let opened = Expanded::from_iter(["model-input:7".to_owned()]);
        let view = |expanded| TranscriptView {
            session_id: cookie_agent_protocol::SessionId::new_v7(),
            state: &state,
            names: &names,
            minimum_level: EventLevel::Error,
            expanded,
            delegates: &NO_DELEGATES,
            homes: &NO_HOMES,
            machines: &NO_MACHINES,
            thread_owners: &[],
            transcript: TranscriptMode::Full,
            now: jiff::Timestamp::UNIX_EPOCH,
            compaction_waits: 0,
        };
        let folded = item_html(&view(&collapsed), &row).expect("shown at any level");
        assert!(folded.contains("data-model-input=\"memory\""), "{folded}");
        assert!(folded.contains("memory · 2 lines"), "{folded}");
        assert!(!folded.contains("# Memory"), "{folded}");
        let open = item_html(&view(&opened), &row).expect("shown");
        assert!(open.contains("&lt;system-reminder&gt;\n# Memory"), "{open}");
    }

    #[test]
    fn a_memory_change_is_a_line_that_opens_the_memory_whatever_the_level() {
        let state = SessionState::default();
        let names = ModelDisplayNames::default();
        let expanded = Expanded::default();
        let view = TranscriptView {
            session_id: cookie_agent_protocol::SessionId::new_v7(),
            state: &state,
            names: &names,
            minimum_level: EventLevel::Error,
            expanded: &expanded,
            delegates: &NO_DELEGATES,
            homes: &NO_HOMES,
            machines: &NO_MACHINES,
            thread_owners: &[],
            transcript: TranscriptMode::Full,
            now: jiff::Timestamp::UNIX_EPOCH,
            compaction_waits: 0,
        };
        let html = item_html(
            &view,
            &TranscriptItem::MemoryChange {
                id: 1,
                seq: 7,
                change: cookie_agent_protocol::MemoryChangeKind::Saved,
                url: "project://web/<build>".into(),
            },
        )
        .expect("shown at any level");
        assert!(
            html.contains(
                "data-action=\"open-memory\" data-memory-url=\"project://web/&lt;build&gt;\""
            ),
            "{html}"
        );
        assert!(html.contains("<span>Saved</span>"), "{html}");
        assert!(
            html.contains(">project://web/&lt;build&gt;</span>"),
            "{html}"
        );
    }

    #[test]
    fn the_system_prompt_and_tools_rows_fold_and_open() {
        use super::{CONTEXT_KEY, MODEL_TOOLS_KEY, SYSTEM_PROMPT_KEY, pinned_rows};
        let mut state = SessionState::default();
        let mut expanded = Expanded::default();
        // Nothing to pin before the session's agent is known.
        assert!(pinned_rows(&state, &expanded, None).is_none());
        let primary = cookie_agent_protocol::AgentId::new("primary").unwrap();
        state.run_snapshot = Some(Box::new(cookie_agent_protocol::AgentSnapshot {
            agent: primary.clone(),
            mode: cookie_agent_protocol::AgentMode::Primary,
            description: "Test primary agent".into(),
            document_source: cookie_agent_protocol::AgentDocumentSource::User,
            document_fingerprint: cookie_agent_protocol::Sha256Digest::of_bytes(b"document"),
            composed_prompt: "You help.\n  Indented <b>line</b>".into(),
            prompt_fingerprint: cookie_agent_protocol::Sha256Digest::of_bytes(b"prompt"),
            max_output_tokens: 0,
            permissions: Vec::new(),
            delegation: None,
            fallback_chain: Vec::new(),
            selected_suffix_start: 0,
            exposure: Default::default(),
        }));
        state.model_tools = Some(std::sync::Arc::from(vec![
            "read".to_owned(),
            "bash".to_owned(),
        ]));
        let fast = cookie_agent_protocol::AgentId::new("fast").unwrap();
        // Folded, they are one line, which names them.
        let (line_key, line) = pinned_rows(&state, &expanded, Some(&fast)).unwrap();
        assert!(line.contains("data-context-line"), "{line}");
        assert!(!line.contains("data-pinned="), "{line}");
        expanded.toggle(CONTEXT_KEY);
        let (folded_key, folded) = pinned_rows(&state, &expanded, Some(&fast)).unwrap();
        assert_ne!(line_key, folded_key, "opening the line changes its key");
        assert!(folded.contains("system prompt · primary (last run) · next: fast (2 lines)"));
        assert!(folded.contains("tools · 2 available (last request)"));
        assert!(!folded.contains("data-system-prompt") && !folded.contains("data-model-tools"));
        assert_eq!(folded.matches("data-pinned=").count(), 2);
        let (_, same) = pinned_rows(&state, &expanded, Some(&primary)).unwrap();
        assert!(!same.contains("next:"));
        expanded.toggle(SYSTEM_PROMPT_KEY);
        expanded.toggle(MODEL_TOOLS_KEY);
        let (open_key, open) = pinned_rows(&state, &expanded, None).unwrap();
        // The prompt keeps its whitespace, escaped; the tools are chips.
        assert!(
            open.contains("You help.\n  Indented &lt;b&gt;line&lt;/b&gt;</pre>"),
            "{open}"
        );
        assert_eq!(open.matches("<li ").count(), 2);
        assert_ne!(open_key, folded_key, "opening changes its key");
        // A request that deferred a tool lists it apart.
        state.model_deferred_tools = vec!["bash".to_owned()].into();
        let (_, split) = pinned_rows(&state, &expanded, None).unwrap();
        assert!(split.contains("tools · 1 provided, 1 searchable (last request)"));
        assert!(split.contains("data-model-tools=\"provided\""), "{split}");
        assert!(split.contains("data-model-tools=\"searchable\""), "{split}");
        assert!(
            !split.contains("data-deferred-prompt-link"),
            "no prompt yet"
        );
        // Once announced, the searchable tools take their group's hue, after
        // a link to the prompt.
        state.model_tools = Some(std::sync::Arc::from(vec![
            "read".to_owned(),
            "bash".to_owned(),
            "chrome_click".to_owned(),
        ]));
        state.model_deferred_tools = vec!["bash".to_owned(), "chrome_click".to_owned()].into();
        state.deferred_announcements = vec!["The following deferred tool groups …".to_owned()];
        state.deferred_tool_groups = [("bash", "shell"), ("chrome_click", "chrome")]
            .into_iter()
            .map(|(tool, group)| (tool.to_owned(), group.to_owned()))
            .collect();
        let (_, linked) = pinned_rows(&state, &expanded, None).unwrap();
        assert!(
            linked.contains("data-action=\"deferred-prompt\""),
            "{linked}"
        );
        assert!(linked.contains(">[see full prompt]</button>"), "{linked}");
        assert!(linked.contains("data-tool-group=\"shell\""), "{linked}");
        // The first run's memory, before the user's first message, joins
        // them; a later one stays in the transcript.
        let memory = |id, seq| TranscriptItem::ModelInput {
            id,
            version: 0,
            seq,
            kind: cookie_agent_client_state::model_input::ModelInputKind::Memory,
            header: "memory · 2 lines".into(),
            text: "# Memory".into(),
        };
        state.transcript.push(memory(1, 3));
        assert_eq!(
            super::opening_memory(&state).map(TranscriptItem::id),
            Some(1)
        );
        let (_, with_memory) = pinned_rows(&state, &expanded, None).unwrap();
        assert!(
            with_memory.contains("data-pinned=\"model-input:3\""),
            "{with_memory}"
        );
        let mut later = SessionState::default();
        later.transcript.push(TranscriptItem::User {
            id: 2,
            version: 0,
            markdown: Default::default(),
            seq: 4,
        });
        later.transcript.push(memory(3, 5));
        assert!(super::opening_memory(&later).is_none());
    }

    /// A session whose one reply has a folded thinking block, a finished
    /// call, and text still streaming, and the call's ID.
    fn streaming_reply() -> (SessionState, cookie_agent_protocol::ToolCallId) {
        use cookie_agent_client_state::{AssistantChild, FrozenAssistantAttribution};
        use cookie_agent_protocol::{
            AdaptorId, AgentId, ModelSelection, ProviderId, ProviderModelId, ResolvedModelRef,
            Sha256Digest,
        };

        let call = run("Run `ls`", "ls");
        let call_id = call.id;
        let selection = ModelSelection {
            model: "gateway/model".parse().expect("model key"),
            variant: None,
        };
        let attribution = FrozenAssistantAttribution {
            agent: AgentId::new("primary").expect("agent"),
            acp_model: None,
            resolved_model: ResolvedModelRef {
                provider_id: ProviderId::new("gateway").expect("provider"),
                model_id: ProviderModelId::new("model").expect("model"),
                adapter_id: AdaptorId::OPENAI_COMPATIBLE,
                selection_fingerprint: Sha256Digest::of_bytes(b"selection"),
                selection,
            },
        };
        let mut markdown = cookie_agent_client_state::markdown::MarkdownDocument::default();
        markdown.append("# Settled\n\nA settled paragraph.\n\nthe open tail");
        let state = SessionState {
            transcript: vec![TranscriptItem::Assistant {
                id: 1,
                version: 0,
                attribution,
                committed_turn_seq: None,
                child_times: Vec::new(),
                children: vec![
                    AssistantChild::Thinking {
                        id: 2,
                        version: 0,
                        text: "weighing".into(),
                    },
                    AssistantChild::Tool { call_id },
                    AssistantChild::Text {
                        id: 3,
                        version: 0,
                        markdown,
                    },
                ],
            }],
            tools: [(call_id, call)].into_iter().collect(),
            ..SessionState::default()
        };
        (state, call_id)
    }

    /// The reply row of `state` as the reduced mode draws it with
    /// `expanded`, its parts' HTML joined.
    fn reduced_reply(state: &SessionState, expanded: &Expanded) -> String {
        let names = ModelDisplayNames::default();
        let view = TranscriptView {
            session_id: cookie_agent_protocol::SessionId::new_v7(),
            state,
            names: &names,
            minimum_level: EventLevel::Warning,
            expanded,
            delegates: &NO_DELEGATES,
            homes: &NO_HOMES,
            machines: &NO_MACHINES,
            thread_owners: &[],
            transcript: TranscriptMode::Reduced,
            now: jiff::Timestamp::UNIX_EPOCH,
            compaction_waits: 0,
        };
        let rows = super::transcript_rows(&view, None, &mut super::RowCache::default());
        reply_parts(&rows)
            .into_iter()
            .map(|(_, part)| match part {
                super::PartHtml::Html(html) => html.to_string(),
                super::PartHtml::Markdown(blocks) => blocks.concat(),
            })
            .collect()
    }

    #[test]
    fn a_reduced_reply_folds_its_work_into_one_row_that_opens_it() {
        let (state, _) = streaming_reply();
        let folded = reduced_reply(&state, &Expanded::default());
        assert!(folded.contains("data-work=\"done\""), "{folded}");
        assert!(folded.contains("Worked for"), "{folded}");
        assert!(folded.contains("aria-expanded=\"false\""), "{folded}");
        assert!(folded.contains("the open tail"), "{folded}");
        assert!(!folded.contains("data-tool"), "{folded}");
        assert!(!folded.contains("thought"), "{folded}");

        let opened = reduced_reply(&state, &Expanded::from_iter([super::work_key(FIRST_FOLD)]));
        assert!(opened.contains("aria-expanded=\"true\""), "{opened}");
        assert!(opened.contains("data-tool"), "{opened}");
        assert!(opened.contains("thought"), "{opened}");
        assert!(opened.contains("the open tail"), "{opened}");

        // Folding every work row leaves other opened blocks open.
        let mut expanded =
            Expanded::from_iter([super::work_key(FIRST_FOLD), "thinking:2".to_owned()]);
        expanded.fold_work();
        assert!(!expanded.work(FIRST_FOLD));
        assert!(expanded.thinking(2));
    }

    #[test]
    fn a_run_split_by_a_background_command_folds_into_one_work_row() {
        let (mut state, _) = streaming_reply();
        // What the first block writes between its call and the next block's
        // work is filler, which folds with the work.
        let TranscriptItem::Assistant { children, .. } = &mut state.transcript[0] else {
            unreachable!()
        };
        let mut note = cookie_agent_client_state::markdown::MarkdownDocument::default();
        note.append("…");
        children[2] = cookie_agent_client_state::AssistantChild::Text {
            id: 3,
            version: 0,
            markdown: note,
        };
        let TranscriptItem::Assistant { attribution, .. } = &state.transcript[0] else {
            unreachable!()
        };
        let attribution = attribution.clone();
        let mut answer = cookie_agent_client_state::markdown::MarkdownDocument::default();
        answer.append("All done.");
        state.transcript.extend([
            TranscriptItem::AgentBackgroundEnded {
                id: 5,
                seq: 5,
                ended_at: jiff::Timestamp::UNIX_EPOCH,
                ended: serde_json::from_value(serde_json::json!({
                    "tool_call_id": cookie_agent_protocol::ToolCallId::new_v7(),
                    "tool": "Bash",
                    "display": "npm run dev",
                    "started_at": "2026-10-29T10:00:00Z"
                }))
                .expect("background ended"),
            },
            TranscriptItem::Assistant {
                id: 6,
                version: 0,
                attribution,
                committed_turn_seq: None,
                child_times: Vec::new(),
                children: vec![
                    cookie_agent_client_state::AssistantChild::Thinking {
                        id: 7,
                        version: 0,
                        text: "checking".into(),
                    },
                    cookie_agent_client_state::AssistantChild::Text {
                        id: 8,
                        version: 0,
                        markdown: answer,
                    },
                ],
            },
        ]);
        let run = cookie_agent_protocol::RunId::new_v7();
        state.assistant_runs = [(1, run), (6, run)].into_iter().collect();
        let names = ModelDisplayNames::default();
        let draw = |expanded: &Expanded| {
            let view = TranscriptView {
                session_id: cookie_agent_protocol::SessionId::new_v7(),
                state: &state,
                names: &names,
                minimum_level: EventLevel::Warning,
                expanded,
                delegates: &NO_DELEGATES,
                homes: &NO_HOMES,
                machines: &NO_MACHINES,
                thread_owners: &[],
                transcript: TranscriptMode::Reduced,
                now: jiff::Timestamp::UNIX_EPOCH,
                compaction_waits: 0,
            };
            let rows = super::transcript_rows(&view, None, &mut super::RowCache::default());
            rows.order
                .iter()
                .map(|id| match &rows.html[id] {
                    super::RowHtml::Html(html) => html.to_string(),
                    super::RowHtml::Reply { header, parts, .. } => {
                        let mut html = header.to_string();
                        for (_, part) in parts.iter() {
                            match part {
                                super::PartHtml::Html(part) => html.push_str(part),
                                super::PartHtml::Markdown(blocks) => {
                                    html.push_str(&blocks.concat())
                                }
                            }
                        }
                        html
                    }
                })
                .collect::<Vec<_>>()
        };
        let folded = draw(&Expanded::default());
        // The two blocks, the background row hidden between them.
        assert_eq!(folded.len(), 2, "{folded:?}");
        let all = folded.concat();
        assert_eq!(all.matches("data-work=").count(), 1, "{all}");
        assert!(all.contains("Worked for"), "{all}");
        assert!(!all.contains("npm run dev"), "{all}");
        assert!(
            !all.contains("…"),
            "the first block's filler is work: {all}"
        );
        assert!(folded[1].contains("All done."), "{}", folded[1]);
        assert!(
            !folded[1].contains("primary"),
            "the later block has no header: {}",
            folded[1]
        );

        let opened = draw(&Expanded::from_iter([super::work_key(FIRST_FOLD)]));
        assert_eq!(opened.len(), 3, "{opened:?}");
        let all = opened.concat();
        assert!(all.contains("npm run dev"), "{all}");
        assert!(all.contains("…"), "{all}");
    }

    #[test]
    fn a_text_between_calls_shows_between_two_work_rows() {
        let (mut state, _) = streaming_reply();
        let TranscriptItem::Assistant { children, .. } = &mut state.transcript[0] else {
            unreachable!()
        };
        // Its text runs over more lines: an answer, which the next work
        // follows.
        children.push(cookie_agent_client_state::AssistantChild::Thinking {
            id: 9,
            version: 0,
            text: "checking".into(),
        });
        let mut done = cookie_agent_client_state::markdown::MarkdownDocument::default();
        done.append("All done.");
        children.push(cookie_agent_client_state::AssistantChild::Text {
            id: 10,
            version: 0,
            markdown: done,
        });
        let html = reduced_reply(&state, &Expanded::default());
        assert_eq!(html.matches("data-work=").count(), 2, "{html}");
        let (first, second) = (
            html.find("data-work=").expect("a row"),
            html.rfind("data-work=").expect("a row"),
        );
        let answer = html.find("the open tail").expect("the text shows");
        assert!(first < answer && answer < second, "{html}");
        assert!(html.contains("All done."), "{html}");
    }

    #[test]
    fn a_reply_keys_apart_in_each_mode() {
        let (state, _) = streaming_reply();
        let names = ModelDisplayNames::default();
        let expanded = Expanded::default();
        let view = |transcript| TranscriptView {
            session_id: cookie_agent_protocol::SessionId::new_v7(),
            state: &state,
            names: &names,
            minimum_level: EventLevel::Warning,
            expanded: &expanded,
            delegates: &NO_DELEGATES,
            homes: &NO_HOMES,
            machines: &NO_MACHINES,
            thread_owners: &[],
            transcript,
            now: jiff::Timestamp::UNIX_EPOCH,
            compaction_waits: 0,
        };
        let reduced = view(TranscriptMode::Reduced);
        let full = TranscriptView {
            session_id: reduced.session_id,
            ..view(TranscriptMode::Full)
        };
        let item = &state.transcript[0];
        assert_ne!(item_key(&reduced, item), item_key(&full, item));
    }

    /// The reply row's parts.
    fn reply_parts(rows: &super::Rows) -> Vec<(u64, super::PartHtml)> {
        assert_eq!(rows.order.len(), 1);
        match &rows.html[&rows.order[0]] {
            super::RowHtml::Reply { parts, .. } => parts.to_vec(),
            super::RowHtml::Html(html) => panic!("not a reply: {html}"),
        }
    }

    /// Streams `text` into the reply's text and `thinking` into its folded
    /// thinking block, as deltas do.
    fn stream(state: &mut SessionState, text: &str, thinking: &str) {
        use cookie_agent_client_state::AssistantChild;
        let TranscriptItem::Assistant {
            version, children, ..
        } = &mut state.transcript[0]
        else {
            unreachable!()
        };
        *version += 1;
        for child in children {
            match child {
                AssistantChild::Text {
                    version, markdown, ..
                } => {
                    *version += 1;
                    markdown.append(text);
                }
                AssistantChild::Thinking {
                    version, text: own, ..
                } => {
                    *version += 1;
                    own.push_str(thinking);
                }
                _ => {}
            }
        }
    }

    #[test]
    fn a_streaming_reply_draws_again_only_its_open_tail() {
        let (mut state, _) = streaming_reply();
        let names = ModelDisplayNames::default();
        let expanded = Expanded::default();
        let session_id = cookie_agent_protocol::SessionId::new_v7();
        let mut cache = super::RowCache::default();
        let draw = |state: &SessionState, cache: &mut super::RowCache| {
            let view = TranscriptView {
                session_id,
                state,
                names: &names,
                minimum_level: EventLevel::Warning,
                expanded: &expanded,
                delegates: &NO_DELEGATES,
                homes: &NO_HOMES,
                machines: &NO_MACHINES,
                thread_owners: &[],
                transcript: TranscriptMode::Full,
                now: jiff::Timestamp::UNIX_EPOCH,
                compaction_waits: 0,
            };
            super::transcript_rows(&view, None, cache)
        };
        let first = draw(&state, &mut cache);
        let drawn = cache.drawn;
        stream(&mut state, " grows\n\nand settles", " further");
        let second = draw(&state, &mut cache);
        // The reply drew again; its folded thinking and its call did not.
        assert_eq!(cache.drawn - drawn, 1);
        assert_eq!(first.order, second.order, "the row keeps its ID");
        let (before, after) = (reply_parts(&first), reply_parts(&second));
        assert_eq!(before.len(), after.len());
        for ((id, old), (new_id, new)) in before.iter().zip(&after) {
            assert_eq!(id, new_id, "a part keeps its ID");
            match (old, new) {
                (super::PartHtml::Html(old), super::PartHtml::Html(new)) => {
                    assert!(std::sync::Arc::ptr_eq(old, new), "{new}");
                }
                (super::PartHtml::Markdown(old), super::PartHtml::Markdown(new)) => {
                    // The settled blocks keep their HTML; the tail moved on.
                    assert!(std::sync::Arc::ptr_eq(&old[0], &new[0]));
                    assert!(std::sync::Arc::ptr_eq(&old[1], &new[1]));
                    assert_ne!(old[2], new[2]);
                    assert!(new[2].contains("the open tail grows"), "{}", new[2]);
                    assert!(new.last().expect("a tail").contains("and settles"));
                }
                _ => panic!("a part changed its kind"),
            }
        }
        // Nothing changed: nothing draws, and the rows compare equal.
        let drawn = cache.drawn;
        assert_eq!(draw(&state, &mut cache), second);
        assert_eq!(cache.drawn, drawn);
    }

    #[test]
    fn opening_a_call_in_a_streaming_reply_draws_only_that_call() {
        let (mut state, call_id) = streaming_reply();
        let names = ModelDisplayNames::default();
        let session_id = cookie_agent_protocol::SessionId::new_v7();
        let mut cache = super::RowCache::default();
        let draw = |state: &SessionState, expanded: &Expanded, cache: &mut super::RowCache| {
            let view = TranscriptView {
                session_id,
                state,
                names: &names,
                minimum_level: EventLevel::Warning,
                expanded,
                delegates: &NO_DELEGATES,
                homes: &NO_HOMES,
                machines: &NO_MACHINES,
                thread_owners: &[],
                transcript: TranscriptMode::Full,
                now: jiff::Timestamp::UNIX_EPOCH,
                compaction_waits: 0,
            };
            super::transcript_rows(&view, None, cache)
        };
        let folded = Expanded::default();
        let open = Expanded::from_iter([call_id.to_string()]);
        let first = draw(&state, &folded, &mut cache);
        stream(&mut state, " more", " more");
        draw(&state, &folded, &mut cache);
        let drawn = cache.drawn;
        let opened = draw(&state, &open, &mut cache);
        // The reply and its call drew again, nothing else.
        assert_eq!(cache.drawn - drawn, 2);
        let (before, after) = (reply_parts(&first), reply_parts(&opened));
        let super::PartHtml::Html(call) = &after[1].1 else {
            panic!("the call is not HTML")
        };
        assert!(call.contains("aria-expanded=\"true\""), "{call}");
        let (super::PartHtml::Html(old), super::PartHtml::Html(new)) = (&before[0].1, &after[0].1)
        else {
            panic!("the thinking block is not HTML")
        };
        assert!(
            std::sync::Arc::ptr_eq(old, new),
            "the folded thinking drew again"
        );
    }

    #[test]
    fn an_acp_notice_and_a_steered_message_render() {
        let mut state = SessionState::default();
        state.acp.steered.insert(7);
        let names = ModelDisplayNames::default();
        let expanded = Expanded::default();
        let view = TranscriptView {
            session_id: cookie_agent_protocol::SessionId::new_v7(),
            state: &state,
            names: &names,
            minimum_level: EventLevel::Warning,
            expanded: &expanded,
            delegates: &NO_DELEGATES,
            homes: &NO_HOMES,
            machines: &NO_MACHINES,
            thread_owners: &[],
            transcript: TranscriptMode::Full,
            now: jiff::Timestamp::UNIX_EPOCH,
            compaction_waits: 0,
        };
        let user = item_html(
            &view,
            &TranscriptItem::User {
                id: 1,
                version: 0,
                markdown: cookie_agent_client_state::markdown::MarkdownDocument::new(
                    "look at notes.txt".into(),
                )
                .finished(),
                seq: 7,
            },
        )
        .unwrap();
        // A message steered into an ACP agent's turn is an ordinary bubble,
        // as a model run's steered input is: it reaches the transcript only
        // once the agent took it.
        assert!(!user.contains("data-steered"), "{user}");
        assert!(!user.contains("steered into"), "{user}");
        let notice = item_html(
            &view,
            &TranscriptItem::AcpNotice {
                id: 2,
                version: 0,
                notice: cookie_agent_protocol::AcpNotice {
                    severity: cookie_agent_protocol::AcpNoticeSeverity::Warning,
                    title: "Rate limited".into(),
                    description: Some("Retrying <soon>.".into()),
                },
            },
        )
        .expect("no level filter hides a notice");
        assert!(notice.contains("data-event-level=\"warning\""), "{notice}");
        assert!(notice.contains(">Rate limited</span>"), "{notice}");
        // Its description folds behind the title.
        assert!(notice.contains("data-block-key=\"notice:2\""), "{notice}");
        assert!(!notice.contains("Retrying"), "{notice}");
    }

    #[test]
    fn a_late_presentation_draws_its_call_again_with_the_new_title() {
        let (mut state, call_id) = streaming_reply();
        let names = ModelDisplayNames::default();
        let expanded = Expanded::default();
        let session_id = cookie_agent_protocol::SessionId::new_v7();
        let mut cache = super::RowCache::default();
        let draw = |state: &SessionState, cache: &mut super::RowCache| {
            let view = TranscriptView {
                session_id,
                state,
                names: &names,
                minimum_level: EventLevel::Warning,
                expanded: &expanded,
                delegates: &NO_DELEGATES,
                homes: &NO_HOMES,
                machines: &NO_MACHINES,
                thread_owners: &[],
                transcript: TranscriptMode::Full,
                now: jiff::Timestamp::UNIX_EPOCH,
                compaction_waits: 0,
            };
            super::transcript_rows(&view, None, cache)
        };
        let first = draw(&state, &mut cache);
        let drawn = cache.drawn;
        // The agent's raw input arrived after the call started.
        let mut store = cookie_agent_client_state::StateStore::default();
        store.sessions.insert(session_id, state);
        store.apply_event(cookie_agent_protocol::StoredEvent {
            engine_version: None,
            origin: None,
            session_id,
            run_id: None,
            seq: 1,
            timestamp: crate::clock::now(),
            payload: cookie_agent_protocol::EventPayload::AcpSessionUpdated {
                update: cookie_agent_protocol::AcpSessionUpdate {
                    tool_presentation: Some(cookie_agent_protocol::AcpToolPresentation {
                        tool_call_id: call_id,
                        presentation: cookie_agent_protocol::PreparedPresentation::new(
                            cookie_agent_protocol::SafeDisplayText::new("Read notes.txt")
                                .expect("title"),
                            None,
                        ),
                    }),
                    ..cookie_agent_protocol::AcpSessionUpdate::default()
                },
            },
        });
        state = store.sessions.remove(&session_id).expect("the session");
        let second = draw(&state, &mut cache);
        // The reply and its call drew again; the folded thinking did not.
        assert_eq!(cache.drawn - drawn, 2);
        assert_eq!(first.order, second.order);
        let (before, after) = (reply_parts(&first), reply_parts(&second));
        let super::PartHtml::Html(call) = &after[1].1 else {
            panic!("the call is not HTML")
        };
        assert!(call.contains("Read notes.txt"), "{call}");
        let (super::PartHtml::Html(old), super::PartHtml::Html(new)) = (&before[0].1, &after[0].1)
        else {
            panic!("the thinking block is not HTML")
        };
        assert!(std::sync::Arc::ptr_eq(old, new));
    }

    /// A reply's attach tag is a card where it is, as its attachment stands,
    /// and the part draws again when the attachment resolves.
    #[test]
    fn an_attach_tag_is_a_card_that_follows_its_attachment() {
        use cookie_agent_client_state::AssistantChild;
        let (mut state, _) = streaming_reply();
        let TranscriptItem::Assistant { children, .. } = &mut state.transcript[0] else {
            unreachable!()
        };
        let mut markdown = cookie_agent_client_state::markdown::MarkdownDocument::default();
        markdown.append(
            "Here:\n\n<attach src=\"runs/loss.png\"/>\n\nAnd `<attach src=\"x\"/>` is code.",
        );
        children[2] = AssistantChild::Text {
            id: 3,
            version: 0,
            markdown: markdown.finished(),
        };
        state.text_parts.insert(3, (5, 2));
        let names = ModelDisplayNames::default();
        let expanded = Expanded::default();
        let session_id = cookie_agent_protocol::SessionId::new_v7();
        let draw = |state: &SessionState| {
            let view = TranscriptView {
                session_id,
                state,
                names: &names,
                minimum_level: EventLevel::Warning,
                expanded: &expanded,
                delegates: &NO_DELEGATES,
                homes: &NO_HOMES,
                machines: &NO_MACHINES,
                thread_owners: &[],
                transcript: TranscriptMode::Full,
                now: jiff::Timestamp::UNIX_EPOCH,
                compaction_waits: 0,
            };
            (
                item_key(&view, &state.transcript[0]),
                reply_parts(&super::transcript_rows(
                    &view,
                    None,
                    &mut super::RowCache::default(),
                )),
            )
        };
        let html = |part: &super::PartHtml| match part {
            super::PartHtml::Html(html) => html.to_string(),
            super::PartHtml::Markdown(blocks) => blocks.concat(),
        };
        let (key, parts) = draw(&state);
        let text = html(&parts[2].1);
        // One card, attaching; the tag in code stays text.
        assert_eq!(text.matches("data-attach-row").count(), 1, "{text}");
        assert!(text.contains("data-attach-state=\"attaching\""), "{text}");
        assert!(
            text.contains("<code>&lt;attach src=\"x\"/&gt;</code>"),
            "{text}"
        );
        assert!(
            text.contains(">loss.png<"),
            "the card names its file: {text}"
        );
        // Attached, the card shows the file.
        let mut attachments = std::collections::BTreeMap::new();
        attachments.insert(
            0,
            cookie_agent_client_state::MessageAttachment {
                tag: cookie_agent_protocol::AttachTag {
                    source: cookie_agent_protocol::AttachSource::Path {
                        path: "runs/loss.png".into(),
                        machine: None,
                        main: None,
                    },
                    title: None,
                },
                outcome: cookie_agent_protocol::AttachmentOutcome::Failed {
                    reason: "it does not exist".into(),
                },
            },
        );
        state.attachments.insert((5, 2), attachments);
        let (failed_key, parts) = draw(&state);
        assert_ne!(failed_key, key, "a resolved attachment draws the row again");
        let text = html(&parts[2].1);
        assert!(text.contains("data-attach-state=\"failed\""), "{text}");
        assert!(text.contains("it does not exist"), "{text}");
    }

    #[test]
    fn a_reply_footer_that_lands_after_the_reply_settles_draws_it_again() {
        let (mut state, _) = streaming_reply();
        let names = ModelDisplayNames::default();
        let expanded = Expanded::default();
        let session_id = cookie_agent_protocol::SessionId::new_v7();
        let mut cache = super::RowCache::default();
        let draw = |state: &SessionState, cache: &mut super::RowCache| {
            let view = TranscriptView {
                session_id,
                state,
                names: &names,
                minimum_level: EventLevel::Warning,
                expanded: &expanded,
                delegates: &NO_DELEGATES,
                homes: &NO_HOMES,
                machines: &NO_MACHINES,
                thread_owners: &[],
                transcript: TranscriptMode::Full,
                now: jiff::Timestamp::UNIX_EPOCH,
                compaction_waits: 0,
            };
            (
                item_key(&view, &state.transcript[0]),
                super::transcript_rows(&view, None, cache),
            )
        };
        let (before_key, before) = draw(&state, &mut cache);
        // The reply's parts and its text's copy icon, while the run goes on.
        assert_eq!(
            reply_parts(&before).len(),
            4,
            "no footer before the run ends"
        );
        // The run ends and the usage arrives without the reply's version
        // moving.
        let run = cookie_agent_protocol::RunId::new_v7();
        state.assistant_runs.insert(1, run);
        state.run_finishes.insert(run, state.last_seq);
        state.run_last_blocks.insert(run, 1);
        let metrics = state.assistant_metrics.entry(1).or_default();
        metrics.timed_output_tokens = 421;
        metrics.generation = std::time::Duration::from_secs(10);
        metrics.timed_turns = 1;
        metrics.context_tokens = Some(12_500);
        metrics.estimated_cost_pico_usd = Some(4_000_000_000);
        let (metrics_key, metrics) = draw(&state, &mut cache);
        assert_ne!(
            metrics_key, before_key,
            "the run's end changes the row's key"
        );
        let footer = |rows: &super::Rows| match reply_parts(rows).last() {
            Some((_, super::PartHtml::Html(html))) => html.to_string(),
            other => panic!("no footer: {other:?}"),
        };
        assert!(
            footer(&metrics).contains("⚡ 42.1 tps · 12.5K ctx · $0.0040</span>")
                && footer(&metrics).contains("data-action=\"reply-revert\""),
            "{}",
            footer(&metrics)
        );
        state.interrupted_assistant_items.insert(1);
        let (interrupted_key, interrupted) = draw(&state, &mut cache);
        assert_ne!(interrupted_key, metrics_key);
        assert!(
            footer(&interrupted).contains("$0.0040 · interrupted</span>"),
            "{}",
            footer(&interrupted)
        );
    }

    #[test]
    fn a_sealed_thinking_block_says_how_long_it_thought() {
        let (mut state, _) = streaming_reply();
        let names = ModelDisplayNames::default();
        let expanded = Expanded::default();
        let session_id = cookie_agent_protocol::SessionId::new_v7();
        let mut cache = super::RowCache::default();
        let draw = |state: &SessionState, cache: &mut super::RowCache| {
            let view = TranscriptView {
                session_id,
                state,
                names: &names,
                minimum_level: EventLevel::Warning,
                expanded: &expanded,
                delegates: &NO_DELEGATES,
                homes: &NO_HOMES,
                machines: &NO_MACHINES,
                thread_owners: &[],
                transcript: TranscriptMode::Full,
                now: jiff::Timestamp::UNIX_EPOCH,
                compaction_waits: 0,
            };
            super::transcript_rows(&view, None, cache)
        };
        let thinking = |rows: &super::Rows| match &reply_parts(rows)[0].1 {
            super::PartHtml::Html(html) => html.to_string(),
            super::PartHtml::Markdown(_) => panic!("the thinking block is not HTML"),
        };
        let untimed = thinking(&draw(&state, &mut cache));
        assert!(untimed.contains(">thought</span>"), "{untimed}");
        state
            .thinking_durations
            .insert((1, 2), std::time::Duration::from_secs(65));
        let timed = thinking(&draw(&state, &mut cache));
        assert!(timed.contains(">thought for 1m 5s</span>"), "{timed}");
    }

    #[test]
    fn only_rows_and_parts_whose_new_html_holds_code_or_media_are_filled_in() {
        let (mut state, call_id) = streaming_reply();
        let names = ModelDisplayNames::default();
        let session_id = cookie_agent_protocol::SessionId::new_v7();
        let mut cache = super::RowCache::default();
        let draw = |state: &SessionState, expanded: &Expanded, cache: &mut super::RowCache| {
            let view = TranscriptView {
                session_id,
                state,
                names: &names,
                minimum_level: EventLevel::Warning,
                expanded,
                delegates: &NO_DELEGATES,
                homes: &NO_HOMES,
                machines: &NO_MACHINES,
                thread_owners: &[],
                transcript: TranscriptMode::Full,
                now: jiff::Timestamp::UNIX_EPOCH,
                compaction_waits: 0,
            };
            super::transcript_rows(&view, None, cache)
        };
        let folded = Expanded::default();
        let first = draw(&state, &folded, &mut cache);
        let row = first.order[0];
        let call = reply_parts(&first)[1].0;
        // Nothing in it to fill in, drawn or not; text fills itself in.
        assert!(super::to_fill_in(&super::Rows::default(), &first).is_empty());
        stream(&mut state, "\n\n```rust\nfn main() {}\n```\n\n", "");
        let coded = draw(&state, &folded, &mut cache);
        assert!(super::to_fill_in(&first, &coded).is_empty());
        // A call whose output shows media, opened.
        let tool = state.tools.get_mut(&call_id).expect("the call");
        tool.display = vec![cookie_agent_protocol::Open::Known(
            cookie_agent_protocol::DisplayBlock::Media {
                artifact: serde_json::from_value(serde_json::json!({
                    "sha256": "c".repeat(64),
                    "byte_length": 3,
                    "media_type": "image/png",
                }))
                .expect("artifact"),
                alt: None,
            },
        )];
        tool.revision += 1;
        let opened = Expanded::from_iter([call_id.to_string()]);
        let shown = draw(&state, &opened, &mut cache);
        assert_eq!(
            super::to_fill_in(&coded, &shown),
            [super::part_element_id(row, call)]
        );
        // Nothing changed: nothing to fill in.
        assert!(super::to_fill_in(&shown, &draw(&state, &opened, &mut cache)).is_empty());
    }

    /// The cost of one delta at the end of a reply of 4000 parts (half of
    /// them calls, half text), the pass a streaming frame makes. Run with
    /// `cargo test -p cookie_agent_web --release -- --ignored --nocapture
    /// a_delta_in_a_long_reply`.
    #[test]
    #[ignore = "a timing, not a check"]
    fn a_delta_in_a_long_reply() {
        use cookie_agent_client_state::AssistantChild;
        let (mut state, _) = streaming_reply();
        let mut calls = Vec::new();
        let TranscriptItem::Assistant { children, .. } = &mut state.transcript[0] else {
            unreachable!()
        };
        let tail = children.pop().expect("the text");
        for index in 0..2000u64 {
            let call = run("Run `ls`", "ls");
            children.push(AssistantChild::Tool { call_id: call.id });
            calls.push(call);
            let mut markdown = cookie_agent_client_state::markdown::MarkdownDocument::default();
            markdown.append(&format!("Step {index} looked at the **files**.\n\n"));
            children.push(AssistantChild::Text {
                id: 10 + index,
                version: 0,
                markdown: markdown.finished(),
            });
        }
        children.push(tail);
        state
            .tools
            .extend(calls.into_iter().map(|call| (call.id, call)));
        let names = ModelDisplayNames::default();
        let expanded = Expanded::default();
        let session_id = cookie_agent_protocol::SessionId::new_v7();
        let mut cache = super::RowCache::default();
        let draw = |state: &SessionState, cache: &mut super::RowCache| {
            let view = TranscriptView {
                session_id,
                state,
                names: &names,
                minimum_level: EventLevel::Warning,
                expanded: &expanded,
                delegates: &NO_DELEGATES,
                homes: &NO_HOMES,
                machines: &NO_MACHINES,
                thread_owners: &[],
                transcript: TranscriptMode::Full,
                now: jiff::Timestamp::UNIX_EPOCH,
                compaction_waits: 0,
            };
            super::transcript_rows(&view, None, cache)
        };
        draw(&state, &mut cache);
        let rounds = 200;
        let started = std::time::Instant::now();
        for _ in 0..rounds {
            let TranscriptItem::Assistant {
                version, children, ..
            } = &mut state.transcript[0]
            else {
                unreachable!()
            };
            *version += 1;
            if let Some(AssistantChild::Text {
                version, markdown, ..
            }) = children.last_mut()
            {
                *version += 1;
                markdown.append(" more");
            }
            std::hint::black_box(draw(&state, &mut cache));
        }
        let per_delta = started.elapsed() / rounds;
        println!("one delta in a 4000-part reply: {per_delta:?}");
    }

    #[test]
    fn history_not_loaded_is_a_button_that_reads_it() {
        let row = super::history_html(40, Some(12), false, None);
        assert!(row.contains("data-action=\"history\""), "{row}");
        assert!(row.contains("data-history=\"40\""), "{row}");
        assert!(row.contains("12"), "{row}");
        assert!(!row.contains("data-history-failed"), "{row}");
        // A failed read waits for a click: scrolling to it reads nothing.
        let failed = super::history_html(40, None, false, Some("timed out"));
        assert!(failed.contains("data-history-failed"), "{failed}");
        assert!(!row.contains("data-history-loading"), "{row}");
        let reading = super::history_html(40, None, true, None);
        assert!(reading.contains("data-history-loading"), "{reading}");
    }

    #[test]
    fn a_row_of_history_draws_again_when_its_page_lands_before_the_next_pass() {
        use std::sync::Arc;

        use cookie_agent_client_state::{DeliveryOutcome, StateStore};
        use cookie_agent_protocol::{EventsView, PageHeader, StoredEvent, display_view};
        use cookie_agent_protocol_transport::{
            ClientDelivery, EventsPage, ReplayHistory, ReplayWindow,
        };

        // The `coding` golden history, opened newest first: older history
        // is left out, and a page of it leaves more.
        let events = include_str!(
            "../../../engine/tests/fixtures/history/1/coding/01a152fa-2785-7822-b056-5a3ad818855f/events.jsonl"
        )
        .lines()
        .map(|line| Arc::new(serde_json::from_str::<StoredEvent>(line).unwrap()))
        .collect::<Vec<_>>();
        let session_id = events[0].session_id;
        let budget = 8 * 1024;
        let window = display_view::tail_window(&events, EventsView::Display, budget);
        let final_seq = window.events.last().unwrap().seq;
        let mut store = StateStore::default();
        let mut deliveries = vec![ClientDelivery::ReplayStart {
            session_id,
            generation: 0,
            final_seq,
            rebuild: true,
            history: Some(Box::new(ReplayHistory {
                window: Some(ReplayWindow {
                    header: window
                        .header
                        .iter()
                        .map(|event| (**event).clone())
                        .collect(),
                    older_cursor: window.older_cursor,
                    gap: window.gap,
                }),
                cut: window.cut.clone(),
            })),
        }];
        deliveries.extend(
            window
                .events
                .iter()
                .map(|event| ClientDelivery::ReplayEvent {
                    session_id,
                    generation: 0,
                    final_seq,
                    event: Box::new((**event).clone()),
                }),
        );
        deliveries.push(ClientDelivery::ReplayEnd {
            session_id,
            generation: 0,
            final_seq,
        });
        for delivery in deliveries {
            assert_eq!(store.apply_delivery(delivery), DeliveryOutcome::Applied);
        }

        let names = ModelDisplayNames::default();
        let expanded = Expanded::default();
        let mut cache = super::RowCache::default();
        // The `before` of each row of history not loaded: as the projection
        // holds it, and as the drawn rows ask for it.
        let held = |store: &StateStore| {
            store.sessions[&session_id]
                .transcript
                .iter()
                .filter_map(|item| match item {
                    TranscriptItem::History { before, .. } => Some(before.to_string()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let drawn = |store: &StateStore, cache: &mut super::RowCache| {
            let view = TranscriptView {
                session_id,
                state: &store.sessions[&session_id],
                names: &names,
                minimum_level: EventLevel::Warning,
                expanded: &expanded,
                delegates: &NO_DELEGATES,
                homes: &NO_HOMES,
                machines: &NO_MACHINES,
                thread_owners: &[],
                transcript: TranscriptMode::Full,
                now: jiff::Timestamp::UNIX_EPOCH,
                compaction_waits: 0,
            };
            let rows = super::transcript_rows(&view, None, cache);
            rows.order
                .iter()
                .filter_map(|id| match &rows.html[id] {
                    super::RowHtml::Html(html) => html
                        .split_once("data-history=\"")
                        .and_then(|(_, rest)| rest.split_once('"'))
                        .map(|(before, _)| before.to_owned()),
                    super::RowHtml::Reply { .. } => None,
                })
                .collect::<Vec<_>>()
        };
        let opened = held(&store);
        assert!(!opened.is_empty(), "the window leaves history out");
        assert_eq!(drawn(&store, &mut cache), opened);

        // A click reads a page, and its answer lands before the next frame
        // draws the rows: no pass sees the row loading.
        let before = store.next_history(session_id).unwrap();
        let (params, request) = store
            .request_history(
                session_id,
                before,
                cookie_agent_client_state::transcript_mode::TranscriptMode::Full,
            )
            .unwrap();
        assert_eq!(params.before, before);
        let page = display_view::older_page(&events, before, EventsView::Display, budget);
        store.apply_history_page(
            request,
            Ok(EventsPage {
                events: page
                    .events
                    .iter()
                    .map(|event| (**event).clone().into())
                    .collect(),
                header: page.header.iter().map(|event| (**event).clone()).collect(),
                header_kind: PageHeader::Full,
                older_cursor: page.older_cursor,
                cut: page.cut,
            }),
        );
        let paged = held(&store);
        assert!(!paged.is_empty(), "the page leaves older history out");
        assert_ne!(paged, opened, "the page moved the row of history");
        // The row asks for the history still left out, not the page read.
        assert_eq!(drawn(&store, &mut cache), paged);
    }

    #[test]
    fn a_cut_result_offers_its_whole_result_until_it_is_read() {
        use cookie_agent_client_state::history::{CutResult, CutState};
        assert_eq!(super::cut_result_html("call", None), "");
        let cut = |state| CutResult {
            seq: 9,
            bytes: 66_000,
            state,
        };
        let offer = super::cut_result_html("call", Some(&cut(CutState::Cut)));
        assert!(offer.contains("data-action=\"cut-result\""), "{offer}");
        assert!(offer.contains("data-call=\"call\""), "{offer}");
        let loading = super::cut_result_html("call", Some(&cut(CutState::Loading)));
        assert!(!loading.contains("data-action"), "{loading}");
        let failed = super::cut_result_html("call", Some(&cut(CutState::Failed("closed".into()))));
        assert!(failed.contains("data-action=\"cut-result\""), "{failed}");
    }

    #[test]
    fn a_tool_title_draws_its_code_spans_without_their_backticks() {
        let header = super::header_text("Run `a < b` now", "Run `a < b` now".len());
        assert!(!header.contains('`'), "{header}");
        assert!(header.contains("data-code>a &lt; b</span>"), "{header}");
        assert!(header.contains(">Run </span>"), "{header}");
    }
}

//! The connected page's state and what it does with the daemon: the session
//! list, the viewed session's projection (the shared reducer), its
//! subscriptions, the composer, approvals, the model draft, the permission
//! mode, and usage. It mirrors the TUI, with the same calls and the same
//! shared client behaviour from `cookie_agent_client_state`; timers run on
//! the browser's event loop.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    time::Duration,
};

use cookie_agent_client_state::{
    ComposerInput, DeliveryOutcome, EventLevel, FullContentState, RuntimeState, StateStore,
    model_draft::{DRAFT_PUBLISH_DELAY, DraftPublish, draft_to_show},
    outbox::Message,
    ownership::{SessionOwnershipOutcome, classify_session, resumes_on_open},
    queue_box::{QueueRow, QueueRowAction, queue_rows},
    subscriptions::{
        SUBSCRIPTION_RETRY_DELAY, Subscribe, SubscribeIntent, SubscriptionOutcome, Subscriptions,
    },
};
use cookie_agent_protocol::{
    AgentDescriptor, AgentMode, ApprovalListParams, ApprovalRespondParams, ApprovalStatus,
    ApprovalUserDecision, ArtifactReadParams, AvailableModelDescriptor, ClientResponseId,
    ClientRunId, EventPayload, InputDelivery, ModelSelection, PermissionMode, PermissionRuleKey,
    PermissionRuleSuggestion, RunCancelParams, RunSelection, SessionCreateParams, SessionId,
    SessionListParams, SessionMeta, SessionOrigin, SessionPermissionGetParams,
    SessionRecallInputParams, SessionRecallInputResult, SessionSelectModelParams,
    SessionSetPermissionModeParams, SessionUsageParams, SessionsChangedNotification, ToolCallId,
    UsageRollup,
};
use cookie_agent_protocol_transport::{Client, ClientDelivery, ClientError};
use leptos::{prelude::*, task::spawn_local};

use crate::{browser, connect::EVENT_LEVEL_KEY};

mod acp;
mod agent_documents;
mod archive;
mod assets;
pub use assets::{ASSET_LAYOUT_KEY, ASSET_ROWS};
mod attachments;
mod background;
mod cards;
mod cron;
mod drafts;
mod files;
pub(crate) mod files_edit;
pub(crate) mod files_manage;
mod forward;
mod goal;
mod history;
mod manage;
mod nav;
mod notifications;
mod oauth;
mod offline;
mod onboarding;
mod outbox;
mod permissions;
mod pins;
mod projects;
mod provider_sign_in;
mod reads;
mod rename;
mod restart;
mod selection;
mod shares;
mod skills;
mod star;
mod tool_groups;
mod tree;
mod unread;
mod update;
mod webhook;

pub use archive::ArchivedPage;

use drafts::ComposerSlot;

/// An approval as the page answers it: its session, ID, and the revision
/// it was shown at.
pub type ApprovalKey = (SessionId, cookie_agent_protocol::ApprovalId, u64);

pub fn approval_key(approval: &cookie_agent_client_state::ApprovalState) -> ApprovalKey {
    (
        approval.session_id,
        approval.approval_id,
        approval.request_revision,
    )
}

/// How long an approval's answer may go without the daemon's reply before
/// its card says so and offers Retry.
const APPROVAL_ANSWER_TIMEOUT: Duration = Duration::from_secs(20);

/// An answer sent for an approval: the button it came from, why it failed
/// when it did, and the request, which Retry sends again as it was.
#[derive(Clone, Debug, PartialEq)]
pub struct ApprovalAnswer {
    pub button: String,
    pub failed: Option<String>,
    request: ApprovalRespondParams,
}

pub use agent_documents::{AgentOpen, AgentTab};
pub use attachments::{
    AttachOffer, PendingUpload, ReadingFile, draft_thumbnail, waiting_for_uploads,
};
pub use cards::CardSet;
pub use cron::CronForm;
pub use files::{FilesSort, FilesState, names as files_names, recent_folders};
pub use forward::ForwardTab;
pub use history::{Confirm, MenuAnchor, PointAction, UserMenu};
pub use manage::{ConfigEdit, MemoryChoice, MemoryEdit, MemoryPending, RUNTIMES_POLL};
pub(crate) use notifications::release_push;
pub use onboarding::Onboarding;
pub use permissions::RuleRef;
pub(crate) use pins::{date_label, local_date, local_today};
pub use projects::{EditorFields, ProjectEditor};
pub use provider_sign_in::{PASTE_BACK_STEPS, ProviderSignIn, page_on_loopback};
pub use selection::{PickState, Picked};
pub use shares::ShareDialog;
pub use star::StarPhase;
pub use webhook::{WebhookConfirm, WebhookEventOpen, WebhookForm, WebhookRevealed, WebhookTab};

/// How long usage events settle before the status bar's cost is read again.
const COST_DEBOUNCE: Duration = Duration::from_millis(250);

/// A sheet the chat view shows: on the right of a wide window, from the
/// bottom of a phone's. The daemon-wide panels are views
/// ([`crate::layout::View`]) instead.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Panel {
    Agents,
    Models,
    Presets,
    Approvals,
    Usage,
    Events,
    Commands,
    Goal,
    /// Compacting the context, with an optional focus.
    Compact,
    Background,
    /// The open session's cron jobs (docs/site/specs/session-schedules.md).
    Schedules,
    /// The open session's webhooks.
    Webhooks,
    /// The open session's tree's forwards.
    Forwards,
    /// The files of the session's machines
    /// (docs/site/specs/file-browsing.md section 7.2).
    Files,
    Skills,
    Permissions,
    /// The permission mode picker.
    Modes,
    /// A user message's actions: copy, revert, fork.
    Message,
    /// The session's attached runtimes.
    Runtimes,
    /// "Move to project…" of the session in [`Workspace::moving`].
    MoveSession,
    /// The project editor ([`Workspace::project_editor`]).
    Project,
    /// The session's ACP agent options (model, mode, effort).
    AgentOptions,
    /// One of the ACP agent's commands ([`Workspace::agent_command`]),
    /// with a box for its optional input.
    AgentCommand,
    /// The deferred tools prompt, from the tools row's link.
    DeferredPrompt,
    /// A waiting producer message, whole ([`Workspace::queue_item`]).
    QueueItem,
    /// A phone's one sheet for the agent, the model and its level, and the
    /// permission mode (`docs/site/specs/web-polish.md`, P7).
    Composer,
}

/// Why the daemon did not create the new session, with the runtimes it was
/// asked for and the card fields they came from.
struct DraftRefusal {
    /// The error on one line, for a card.
    line: String,
    /// The error with its detail.
    message: String,
    requests: Vec<crate::cards::KeyedRequest>,
}

/// The `/usage` panel's content.
#[derive(Clone, Debug, PartialEq)]
pub struct UsageView {
    pub session: Result<UsageRollup, String>,
    /// The tree's rollup, how many sessions it adds up, and the bytes
    /// their files take on disk (absent from older daemons).
    pub tree: Result<(UsageRollup, u64, Option<u64>), String>,
}

/// The result of a manual refresh on this page. The catalog itself continues
/// to follow daemon notifications, including refreshes started elsewhere.
#[derive(Clone)]
pub(crate) enum CatalogRefresh {
    Idle,
    Pending,
    Finished(Result<cookie_agent_protocol::CatalogRefreshResult, String>),
}

/// A waiting producer message opened whole from the queue box
/// ([`Panel::QueueItem`]): its row's text until `session.queue.read`
/// answers, then the message's title and body.
#[derive(Clone, Debug, PartialEq)]
pub struct OpenQueueItem {
    pub session: SessionId,
    pub message: cookie_agent_protocol::ProducerMessageId,
    pub kind: cookie_agent_protocol::QueueItemKind,
    pub title: String,
    pub body: QueueItemBody,
}

/// What [`OpenQueueItem`] shows below its title.
#[derive(Clone, Debug, PartialEq)]
pub enum QueueItemBody {
    Loading,
    /// The message's text.
    Read(String),
    /// A run took it, or it was dismissed, before it was read.
    Gone,
    Failed(String),
}

/// The plugin whose settings are open: its name, and its form and values
/// once read.
pub type OpenPluginSettings = (
    String,
    Option<Result<cookie_agent_protocol::PluginsSettingsGetResult, String>>,
);

/// A panel of the New session page, under its chips.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftPanel {
    /// The runtime cards: where the session runs.
    Where,
    /// The tools the cards bring and the skills.
    Tools,
}

pub use cookie_agent_client_state::ownership::ReadOnly;

/// The connected page's state. Every field is a handle, so the struct is
/// `Copy` and closures capture it whole.
#[derive(Clone, Copy)]
pub struct Workspace {
    client: StoredValue<Option<Client>>,
    /// The shared reducer's projections; `revision` changes whenever it does.
    store: StoredValue<StateStore>,
    pub revision: RwSignal<u64>,
    /// Store changes held back while a batch of deliveries applies, so the
    /// batch bumps `revision` once.
    deferred: StoredValue<Option<bool>>,
    /// What the page shows of the viewed session besides its transcript,
    /// read once a store change.
    pub viewed: Memo<Viewed>,
    runtime: StoredValue<RuntimeState>,
    pub runtime_revision: RwSignal<u64>,
    /// Notified whenever the user sends a message (or steers or queues one):
    /// the transcript jumps to its end and follows it again.
    pub sent: Trigger,
    /// A row a link or a control brings into view: the transcript mounts it
    /// first (`docs/site/specs/web-transcript-virtualization.md`).
    pub reveal_row: RwSignal<Option<crate::transcript_window::RowTarget>>,
    pub sessions: RwSignal<Vec<SessionMeta>>,
    pub selected: RwSignal<Option<SessionId>>,
    /// The open session after a reconnect, until its replay caught up: the
    /// title bar says "Syncing…" meanwhile.
    pub syncing: RwSignal<Option<SessionId>>,
    /// Where each session's transcript was left while it did not follow
    /// its end, for when it opens again.
    pub scroll_marks: StoredValue<HashMap<SessionId, crate::scroll_mark::ScrollMark>>,
    /// The finished unread session opened in Chat, for list ordering only.
    pub held_unread: RwSignal<Option<SessionId>>,
    /// An open whose tree the page must locate by asking the daemon.
    opening_tree: StoredValue<Option<tree::OpeningTree>>,
    /// Composing a session that does not exist yet: the first message
    /// creates it.
    pub new_session: RwSignal<bool>,
    /// Sessions' attachments are listed, so a session listing none has none
    /// (not to a guest).
    pub lists_attachments: RwSignal<bool>,
    /// The runtime cards the new session is created with, shown above
    /// its composer: `global` alone, or its project's defaults, until the
    /// user changes them.
    pub selection: RwSignal<crate::cards::Selection>,
    /// Why a card's runtime refused the new session, by card key and field.
    pub card_errors: RwSignal<HashMap<(String, usize), String>>,
    /// The first message is creating the new session.
    pub creating: RwSignal<bool>,
    /// Why the first message did not create the new session, beside the
    /// composer.
    pub draft_error: RwSignal<Option<String>>,
    /// The machine groups the user opened or closed now, by machine; the
    /// browser remembers them too.
    pub group_open: RwSignal<HashMap<String, bool>>,
    /// The session list shows only sessions of this directory
    /// (`cwd_identity`); `None` for all.
    pub directory_filter: RwSignal<Option<String>>,
    /// The session list's search: `None` while its box is closed, else
    /// what the box holds.
    pub session_search: RwSignal<Option<String>>,
    /// The session list's filter: how far back it reaches, and its agents
    /// and machines (`docs/site/specs/session-pins-and-filters.md`).
    pub session_filter: RwSignal<cookie_agent_client_state::session_filter::SessionFilter>,
    /// Whether the filter's panel is open.
    pub filter_open: RwSignal<bool>,
    owned: StoredValue<HashSet<SessionId>>,
    /// The sessions that take no input here, and why: only those another
    /// process owns, or that this connection failed to resume. A session
    /// whose resume is still unanswered is not among them: input sent
    /// meanwhile is safe (see `Self::classify_again`).
    pub read_only: RwSignal<HashMap<SessionId, ReadOnly>>,
    ownership_classifications: StoredValue<HashMap<SessionId, u64>>,
    next_ownership_classification: StoredValue<u64>,
    subscriptions: StoredValue<Subscriptions>,
    /// What the page keeps of recent sessions in the browser.
    offline: StoredValue<offline::OfflineCache>,
    /// The sessions loading with nothing of them shown yet: the transcript
    /// shows a skeleton and how much has loaded until their replay ends.
    pub opening: RwSignal<HashSet<SessionId>>,
    pub draft: RwSignal<Option<RunSelection>>,
    pub preset: RwSignal<Option<String>>,
    draft_publish: StoredValue<DraftPublish>,
    pub permission_modes: RwSignal<HashMap<SessionId, PermissionMode>>,
    pub new_session_mode: RwSignal<Option<PermissionMode>>,
    pub usage: RwSignal<Option<UsageView>>,
    pub costs: RwSignal<HashMap<SessionId, f64>>,
    cost_debounce: StoredValue<HashMap<SessionId, u64>>,
    pub level: RwSignal<EventLevel>,
    /// How the transcript shows agent work, kept in the browser.
    pub transcript: RwSignal<cookie_agent_client_state::transcript_mode::TranscriptMode>,
    /// What the user opened in each session's transcript: tool calls by
    /// ID, other rows by their block key. It outlives a switch to another
    /// session, not a reload.
    pub expanded: RwSignal<HashMap<SessionId, crate::render::transcript::Expanded>>,
    pub composer: RwSignal<String>,
    /// Voice input's limits while the daemon has `[speech]` backends, from
    /// its status; `None` hides the microphone.
    pub speech: RwSignal<Option<cookie_agent_protocol::SpeechStatus>>,
    /// The composer's dictation.
    pub dictation: crate::dictation::Dictation,
    pub status: RwSignal<String>,
    /// The answers sent for approvals the page still shows, by approval:
    /// the card disables its buttons while one is on its way and shows
    /// why one failed, with Retry.
    pub answering: RwSignal<HashMap<ApprovalKey, ApprovalAnswer>>,
    /// Whether the page shows `status` now (`views::follow_status`).
    pub status_live: RwSignal<bool>,
    pub panel: RwSignal<Option<Panel>>,
    /// The agent's command [`Panel::AgentCommand`] asks the input of.
    pub agent_command: RwSignal<Option<cookie_agent_protocol::AcpCommand>>,
    /// The waiting message [`Panel::QueueItem`] shows.
    pub queue_item: RwSignal<Option<OpenQueueItem>>,
    /// The latest metadata `sessions.changed` announced of the subagents in
    /// the viewed tree, whose queue box draws from it: the session list
    /// keeps only roots, and the tree is not read again on every change.
    live_metas: RwSignal<HashMap<SessionId, SessionMeta>>,
    /// The viewed session's tree (`session.tree` of its root).
    pub tree: RwSignal<Option<cookie_agent_protocol::SessionTree>>,
    pub tree_root: RwSignal<Option<SessionId>>,
    /// Whether the open session's tree shows every subagent, not only
    /// the active ones.
    pub tree_expanded: RwSignal<bool>,
    pub collapsed: RwSignal<HashSet<SessionId>>,
    /// The sessions whose idle and archived subagents show, unfolded from
    /// behind their counts.
    pub unfolded_groups: RwSignal<HashSet<SessionId>>,
    /// The trees of the listed roots that are not open, read for their rows
    /// while they show them: expanded, or with subagents running or waiting
    /// on background work.
    pub row_trees: RwSignal<HashMap<SessionId, cookie_agent_protocol::SessionTree>>,
    /// Those trees' reads: one at a time per root, and what each was read
    /// for.
    row_tree_reads: StoredValue<HashMap<SessionId, tree::RowTreeRead>>,
    /// Notified when a root that is not open is expanded or collapsed,
    /// which the browser remembers.
    pub row_tree_toggled: Trigger,
    /// The tree read in flight, and whether the tree changed since it was
    /// sent: one read at a time, and one more after it when it did.
    tree_refresh: StoredValue<tree::TreeRefresh>,
    /// The reads change notices start, so only the newest one's answer is
    /// installed.
    reads: StoredValue<reads::Reads>,
    /// `session.list`'s reads, with the `session.changed` that came while
    /// one was on its way.
    session_list: StoredValue<crate::session_list::ListReads>,
    /// How far back the session list reaches: as far as the filter's date
    /// says, or rolled back to the newest session's days.
    session_window: StoredValue<cookie_agent_client_state::session_window::SessionWindow>,
    /// Whether the daemon has sessions older than the list shows.
    pub has_older_sessions: RwSignal<bool>,
    /// The newest session's last activity, while the default window found
    /// nothing of its own and lists the days up to it instead.
    pub session_rollback: RwSignal<Option<jiff::Timestamp>>,
    pub user_menu: RwSignal<Option<UserMenu>>,
    /// The text a touch screen's long press on an agent's text opened its
    /// menu on, to copy.
    pub text_menu: RwSignal<Option<String>>,
    pub goal_draft: RwSignal<String>,
    pub skills: RwSignal<Option<Result<Vec<cookie_agent_protocol::SkillDescriptor>, String>>>,
    /// The viewed session's tool groups and skills with their states
    /// (`session.tools.get`), which the Runtimes and Skills tabs show.
    pub session_tools:
        RwSignal<Option<Result<cookie_agent_protocol::SessionToolsGetResult, String>>>,
    /// The new session's tool group and skill choices: its project's
    /// defaults (marked `from_project`) until the user changes one.
    pub draft_exposure: RwSignal<cookie_agent_protocol::ToolExposure>,
    /// The new session's page is scrolled to its skills, not its cards.
    pub draft_at_skills: RwSignal<bool>,
    /// The New session panel open under its chips: where it runs, or its
    /// tools and skills (`docs/site/specs/web-polish.md`, P2).
    pub draft_panel: RwSignal<Option<DraftPanel>>,
    /// The project editor's tool group and skill choices for new sessions.
    pub editor_exposure: RwSignal<cookie_agent_protocol::ToolExposure>,
    /// What each runtime capability offers (`runtime.groups`), by
    /// runtime, capability, and workspace; `None` while it is read.
    pub runtime_groups: RwSignal<
        HashMap<
            tool_groups::GroupsKey,
            Option<Result<cookie_agent_protocol::RuntimeGroupsResult, String>>,
        >,
    >,
    pub skill_query: RwSignal<String>,
    /// The Skills view's listing: the daemon's skills, or with
    /// [`Self::skill_list_session`] the open session's, its workspace's
    /// included.
    pub skill_list: RwSignal<Option<Result<Vec<cookie_agent_protocol::SkillDescriptor>, String>>>,
    /// Whether the Skills view lists the open session's skills.
    pub skill_list_session: RwSignal<bool>,
    /// The Skills view's search.
    pub skill_list_query: RwSignal<String>,
    /// What the Assets tab lists, whether it was opened, and whether its
    /// filter is open.
    pub asset_filter: RwSignal<cookie_agent_client_state::assets::AssetFilter>,
    pub assets_opened: RwSignal<bool>,
    pub asset_filter_open: RwSignal<bool>,
    /// The Assets tab's listing, and how many of its rows it shows.
    pub asset_list: RwSignal<Option<Result<cookie_agent_protocol::AssetsSearchResult, String>>>,
    pub asset_rows: RwSignal<usize>,
    /// The latest `asset.changed`, which the tab waits a moment after to
    /// list again, once for a burst.
    pub assets_changed_at: StoredValue<u64>,
    /// The Assets tab's search, and the kind it shows.
    pub asset_query: RwSignal<String>,
    pub asset_kind: RwSignal<Option<cookie_agent_client_state::assets::AssetKind>>,
    /// Whether the tab shows its assets as a list rather than a grid
    /// (`docs/site/specs/asset-opening.md` section 3), as the browser
    /// remembers.
    pub asset_list_layout: RwSignal<bool>,
    /// The asset open on its own page (section 5), in place of the list.
    pub asset_page: RwSignal<Option<cookie_agent_protocol::Asset>>,
    /// The asset whose ⋯ menu is open, and the one a right-click opened
    /// the menu of, and where.
    pub asset_menu: RwSignal<Option<cookie_agent_protocol::AssetId>>,
    pub asset_context: RwSignal<Option<(cookie_agent_protocol::AssetId, f64, f64)>>,
    /// The asset being renamed and its title, and the one whose deletion
    /// waits for its confirmation, each in a dialog.
    pub asset_renaming: RwSignal<Option<(cookie_agent_protocol::Asset, String)>>,
    pub asset_deleting: RwSignal<Option<cookie_agent_protocol::Asset>>,
    /// Whether share links are offered (not to a guest), the base the
    /// daemon's handshake gave links, and the address of its page, which
    /// a link without a URL of its own is put after.
    pub has_shares: RwSignal<bool>,
    /// Whether the GitHub star card is offered (not to a guest), and where it
    /// is.
    pub has_star: RwSignal<bool>,
    pub star: RwSignal<StarPhase>,
    pub update: RwSignal<cookie_agent_protocol::UpdateStatusResult>,
    pub update_dialog: RwSignal<bool>,
    /// This connection is a guest's (`docs/site/specs/conversation-shares.md`
    /// section 6): the link it came through, and what the link allows.
    pub guest: RwSignal<Option<cookie_agent_protocol::GuestHello>>,
    /// The conversation share dialog.
    pub session_share_dialog: RwSignal<Option<shares::SessionShareDialog>>,
    pub share_url: RwSignal<Option<String>>,
    /// The daemon's address as its configuration has it, once read.
    pub address: RwSignal<Option<cookie_agent_client_state::address::SavedAddress>>,
    /// The address form is open over whatever asked for it.
    pub address_dialog: RwSignal<bool>,
    /// The mode a new session starts in unless one is picked: the
    /// daemon's `[approval] default_mode`, from the handshake.
    pub default_permission_mode: RwSignal<PermissionMode>,
    pub share_page_base: RwSignal<String>,
    /// The live links, as `share.list` last answered.
    pub share_list: RwSignal<Option<Result<cookie_agent_protocol::SharesListResult, String>>>,
    /// The share dialog, while it is open.
    pub share_dialog: RwSignal<Option<shares::ShareDialog>>,
    /// *Revoke all* waits for its confirmation.
    pub share_revoking_all: RwSignal<bool>,
    /// What the last refresh of the official skills did, and whether it
    /// failed; `None` while one is on its way or before any.
    pub skills_update_note: RwSignal<Option<(String, bool)>>,
    pub skills_updating: RwSignal<bool>,
    pub skill_pick: RwSignal<Option<cookie_agent_protocol::SkillDescriptor>>,
    pub skill_args: RwSignal<String>,
    /// The `/permissions` table's rules: the viewed session's, or the new
    /// session draft's preview.
    pub permissions:
        RwSignal<Option<Result<Vec<cookie_agent_protocol::EffectivePermissionAction>, String>>>,
    /// The viewed session's presets for offering rules on future approvals.
    pub permission_suggestions: RwSignal<Option<Result<Vec<PermissionRuleSuggestion>, String>>>,
    suggestion_writes: RwSignal<HashSet<SessionId>>,
    /// The rules a new session is created with.
    pub draft_rules: RwSignal<Vec<cookie_agent_protocol::PermissionRule>>,
    /// The new session draft's choices for its ACP agent's options (its
    /// model and effort among them), sent with `session.create`.
    pub draft_agent_options: RwSignal<cookie_agent_client_state::acp::DraftAgentOptions>,
    permission_request: StoredValue<u64>,
    /// The files the next message attaches.
    pub attachments: RwSignal<Vec<cookie_agent_protocol::ArtifactRef>>,
    /// Files going up, each a chip in its session's composer.
    pub uploads: RwSignal<Vec<PendingUpload>>,
    /// Files the page reads before it attaches them, each a chip too.
    pub reading: RwSignal<Vec<ReadingFile>>,
    next_upload: StoredValue<u64>,
    /// The bytes of a new session's files, uploaded once its first message
    /// created it.
    draft_files: StoredValue<Vec<attachments::DraftFile>>,
    /// The drafts of the sessions not shown, and whose draft `composer`
    /// and `attachments` are.
    composer_drafts: StoredValue<drafts::ComposerDrafts>,
    next_draft_file: StoredValue<u64>,
    pub attach_offers: RwSignal<VecDeque<AttachOffer>>,
    /// `runtime.list`: read on connect and whenever runtimes or machines
    /// change, for the runtime cards and every runtime's home.
    pub runtimes: RwSignal<Option<cookie_agent_protocol::RuntimesListResult>>,
    /// Every runtime's home, from `runtimes`: one map every row that shows
    /// a path reads, worked out again only when the runtimes change.
    pub runtime_homes: Memo<cookie_agent_client_state::paths::RuntimeHomes>,
    /// Each runtime's machine, from `runtimes`, which labels tool calls; `None`
    /// before a listing answers.
    pub runtime_machines: Memo<Option<cookie_agent_client_state::call_machines::RuntimeMachines>>,
    /// The runtimes a `runtime.connect` or `runtime.disconnect` is on its
    /// way for.
    pub connecting: RwSignal<std::collections::BTreeSet<cookie_agent_protocol::RuntimeId>>,
    pub machines: RwSignal<Option<Result<cookie_agent_protocol::MachinesListResult, String>>>,
    pub mcp_servers: RwSignal<Option<Result<Vec<cookie_agent_protocol::McpServerInfo>, String>>>,
    /// The MCP servers offer sign-in through the page's own address as the
    /// OAuth redirect (not to a guest).
    pub can_sign_in: RwSignal<bool>,
    /// ACP agents may be declared for every runtime, once connected.
    pub shares_acp_agents: RwSignal<bool>,
    /// `agent.documents`, for the Agents view's panel
    /// (`docs/site/specs/acp-onboarding.md` section 7); `None` before it.
    pub agent_documents:
        RwSignal<Option<Result<Vec<cookie_agent_protocol::AgentDocumentInfo>, String>>>,
    /// The sign-ins this browser started that still wait, as
    /// `(state, server)`.
    pub sign_ins: RwSignal<Vec<(String, String)>>,
    /// How the last sign-in ended: `Ok` with the server signed in to, or
    /// the error.
    pub sign_in_outcome: RwSignal<Option<Result<String, String>>>,
    /// A callback to finish once the page is connected: the server, the
    /// address, and the sign-in's state.
    sign_in_waiting: StoredValue<Option<(String, String, Option<String>)>>,
    pub(crate) supports_catalog_refresh: RwSignal<bool>,
    pub(crate) catalog_refresh: RwSignal<CatalogRefresh>,
    pub provider_operations: RwSignal<
        HashMap<
            cookie_agent_protocol::ProviderId,
            cookie_agent_client_state::providers::ProviderOperation,
        >,
    >,
    pub config: RwSignal<Option<Result<cookie_agent_protocol::ConfigGetResult, String>>>,
    /// Edits the daemon refused, by path, to be fixed and applied again.
    pub config_drafts: RwSignal<HashMap<String, ConfigEdit>>,
    pub config_error: RwSignal<Option<String>>,
    /// The Configuration form's edits not applied yet: field text by dotted
    /// key, blank removing the key.
    pub config_form_drafts: RwSignal<std::collections::BTreeMap<String, String>>,
    /// The document open in the editor.
    pub config_edit: RwSignal<Option<ConfigEdit>>,
    /// The agent the Agents view shows read-only: one with no document of
    /// the user's, or an official document a chain pill opened
    /// (`docs/site/specs/agent-shortcuts.md` section 3.1).
    pub agent_open: RwSignal<Option<AgentOpen>>,
    /// The tab an open agent document shows.
    pub agent_tab: RwSignal<AgentTab>,
    pub memory: RwSignal<Option<Result<cookie_agent_protocol::MemoryListResult, String>>>,
    /// The memory open in the editor.
    pub memory_edit: RwSignal<Option<MemoryEdit>>,
    /// A write that was not saved, waiting for the user's choice.
    pub memory_pending: RwSignal<Option<MemoryPending>>,
    /// The memory a transcript line opened the view at: shown, and marked.
    pub memory_focus: RwSignal<Option<String>>,
    pub plugins: RwSignal<Option<Result<Vec<cookie_agent_protocol::PluginInfo>, String>>>,
    /// Whether cron jobs are offered (not to a guest).
    pub has_crons: RwSignal<bool>,
    /// `cron.list`: read on connect and on every `cron.changed`.
    pub crons: RwSignal<Option<Result<cookie_agent_protocol::CronsListResult, String>>>,
    /// Whether webhooks are offered (not to a guest).
    pub has_webhooks: RwSignal<bool>,
    /// `webhook.list`: read on connect and on every `webhook.changed`.
    pub webhooks: RwSignal<Option<Result<cookie_agent_protocol::WebhooksListResult, String>>>,
    /// The webhook the Webhooks view shows on its page
    /// (docs/site/specs/webhooks-view.md, H2).
    pub webhook_selected: RwSignal<Option<cookie_agent_protocol::WebhookId>>,
    /// The open webhook's tab.
    pub webhook_tab: RwSignal<WebhookTab>,
    /// What a webhook's page asks before acting, from its ⋯ in any list.
    pub webhook_confirm: RwSignal<Option<(cookie_agent_protocol::WebhookId, WebhookConfirm)>>,
    /// The webhook form, while it is open.
    pub webhook_form: RwSignal<Option<WebhookForm>>,
    pub webhook_submitting: RwSignal<bool>,
    /// Why the form was not sent, or a webhook action failed.
    pub webhook_error: RwSignal<Option<String>>,
    /// A secret the daemon returned, shown until dismissed: the webhook's
    /// ID and the secret, or its new URL's note.
    pub webhook_revealed: RwSignal<Option<WebhookRevealed>>,
    /// The event open in the Webhooks view: the webhook, the event, and
    /// `webhook.event` once read.
    pub webhook_event: RwSignal<Option<WebhookEventOpen>>,
    /// Whether browsing files is offered (not to a guest).
    pub has_files: RwSignal<bool>,
    /// The Files view's place, folder, listing, and preview.
    pub files: files::FilesState,
    /// The session panel's Files tab's.
    pub session_files: files::FilesState,
    /// Whether changing files, copies, moves, and uploads are offered (not
    /// to a guest).
    pub files_change: RwSignal<bool>,
    /// The page's clipboard of files.
    pub files_clipboard: RwSignal<Option<files_manage::FilesClip>>,
    /// The operations running and those that ended lately, newest first.
    pub files_ops: RwSignal<Vec<cookie_agent_protocol::FilesOp>>,
    /// The operations tray is open.
    pub files_tray: RwSignal<bool>,
    /// The rows a drag carries, while one is under way.
    pub files_drag: RwSignal<Option<files_manage::FilesClip>>,
    /// Whether forwards are offered, once connected.
    pub has_forwards: RwSignal<bool>,
    /// `forward.list`: read on connect and on every `forward.changed`;
    /// a guest's are its session's.
    pub forwards: RwSignal<Option<Result<cookie_agent_protocol::ForwardsListResult, String>>>,
    /// The forward the Forwards view shows on its page, by handle.
    pub forward_selected: RwSignal<Option<String>>,
    /// The open forward's tab.
    pub forward_tab: RwSignal<ForwardTab>,
    /// The forward whose Delete asks first.
    pub forward_confirm: RwSignal<Option<String>>,
    /// The New forward form, while it is open.
    pub forward_form: RwSignal<bool>,
    /// Why the form was not sent, or a forward's action failed.
    pub forward_error: RwSignal<Option<String>>,
    /// Push notifications are offered (not to a guest).
    pub has_push: RwSignal<bool>,
    /// Whether sessions are marked unread (not for a guest).
    pub keeps_unread: RwSignal<bool>,
    /// Whether sessions are pinned (not for a guest).
    pub keeps_pins: RwSignal<bool>,
    /// `attachment.delivery` and `artifact.thumbnail` are asked, once
    /// connected.
    pub answers_delivery: RwSignal<bool>,
    /// What the next message would give its model of each draft file, by
    /// digest, as the daemon last answered for the draft's selection.
    pub deliveries:
        RwSignal<std::collections::HashMap<String, cookie_agent_protocol::AttachmentDelivery>>,
    /// Counts `attachment.delivery` requests, so only the latest answer is
    /// kept.
    delivery_request: StoredValue<u64>,
    /// The session list's select mode and its selection.
    pub picking: selection::Picking,
    /// `notification.get`, once read.
    pub notifications:
        RwSignal<Option<Result<cookie_agent_protocol::NotificationsGetResult, String>>>,
    /// What the browser says about push, as last read.
    pub push_context: RwSignal<crate::push::PushContext>,
    /// Turning notifications on or off is under way.
    pub push_busy: RwSignal<bool>,
    pub push_error: RwSignal<Option<String>>,
    /// What the last test push came to.
    pub push_test: RwSignal<Option<String>>,
    /// What the page last told the daemon it shows; `None` before it
    /// told this connection anything.
    presence_sent: StoredValue<Option<Option<SessionId>>>,
    /// When the user last used the page, in milliseconds since the epoch.
    last_input: StoredValue<f64>,
    /// The job the Scheduled prompts view shows the details of.
    pub cron_selected: RwSignal<Option<cookie_agent_protocol::CronJobId>>,
    /// The job form, while it is open.
    pub cron_form: RwSignal<Option<CronForm>>,
    pub cron_submitting: RwSignal<bool>,
    /// Why the form was not sent, or a job action failed.
    pub cron_error: RwSignal<Option<String>>,
    /// Deleting sessions is offered (not to a guest).
    pub can_delete: RwSignal<bool>,
    /// A delete the daemon refused: the root session and its message.
    pub delete_error: RwSignal<Option<(SessionId, String)>>,
    /// Why the daemon refused to archive a root, under its row.
    pub archive_error: RwSignal<Option<(SessionId, String)>>,
    /// The open session's Archived page, shown instead of its transcript
    /// (`docs/site/specs/large-sessions.md` section 3.4).
    pub archived_page: RwSignal<Option<ArchivedPage>>,
    /// The newest open of a session the page knew nothing of, which asks
    /// the daemon whether it is archived first.
    archive_check: StoredValue<u64>,
    /// The title bar's title field, while it is open: what it holds.
    pub title_edit: RwSignal<Option<String>>,
    /// A rename the daemon refused: the session and its message.
    pub rename_error: RwSignal<Option<(SessionId, String)>>,
    /// The view the rail shows.
    pub view: RwSignal<crate::layout::View>,
    /// The Settings section open; `None` for the section list on a phone,
    /// the first section on a wider window.
    pub settings_section: RwSignal<Option<crate::layout::SettingsSection>>,
    /// Below desktop widths, the sidebar shown as the page, over the view.
    pub sidebar_open: RwSignal<bool>,
    /// A desktop window shows the sidebar beside the view; kept in the
    /// browser.
    pub sidebar_pinned: RwSignal<bool>,
    /// The window is phone-sized.
    pub narrow: RwSignal<bool>,
    /// The window is a desktop's: the sidebar can stand beside the view.
    pub desktop: RwSignal<bool>,
    /// Whether projects are offered (not to a guest).
    pub has_projects: RwSignal<bool>,
    /// `project.list`, in name order.
    pub projects: RwSignal<Vec<cookie_agent_protocol::ProjectInfo>>,
    /// The project sections folded or opened on this page, by section key;
    /// the browser keeps them.
    pub sections_open: RwSignal<HashMap<String, bool>>,
    /// The project the new session is created in.
    pub new_project: RwSignal<Option<cookie_agent_protocol::ProjectId>>,
    /// The session "Move to project…" moves.
    pub moving: RwSignal<Option<SessionId>>,
    /// The project editor, while it is open.
    pub project_editor: RwSignal<Option<ProjectEditor>>,
    /// The project editor's runtime cards.
    pub editor_selection: RwSignal<crate::cards::Selection>,
    /// A project change the daemon refused, under its header: the
    /// section key and the message.
    pub project_error: RwSignal<Option<(String, String)>>,
    /// The layers the browser's history holds an entry for, innermost last.
    history: StoredValue<Vec<crate::layout::Layer>>,
    /// The page went back in the history and waits for the browser to get
    /// there.
    traversing: StoredValue<bool>,
    /// A small overlay is open (a row's menu, a context menu, the media
    /// viewer): Back closes it first, with what it left here.
    transient: RwSignal<bool>,
    transient_close: StoredValue<Option<Callback<()>>>,
    /// Bumped by every connection the page adopts, so work for an older one
    /// stops.
    connection: StoredValue<u64>,
    /// Restarting the daemon is offered (not to a guest).
    pub can_restart: RwSignal<bool>,
    /// The daemon's configuration status, for the restart banner.
    pub config_status: RwSignal<Option<cookie_agent_protocol::ConfigStatus>>,
    /// The restart confirmation is open.
    pub restart_confirm: RwSignal<bool>,
    /// The image or video open in the media viewer.
    pub media_viewer: RwSignal<Option<crate::media::Viewing>>,
    /// The files the media viewer steps through with the one it shows: a
    /// shelf's deck; empty for a file alone.
    pub media_group: RwSignal<Vec<crate::media::Viewing>>,
    /// The asset the side panel shows beside the chat.
    pub asset_panel: RwSignal<Option<crate::assets::OpenAsset>>,
    /// Whether the connected daemon serves this page, so its plugin pages
    /// open below it (`docs/site/specs/plugin-web-ui.md` section 7).
    pub plugin_pages_here: RwSignal<bool>,
    /// The plugin whose pages Settings › Plugins shows in its frame: its
    /// name and `ui_path`.
    pub plugin_page: RwSignal<Option<(String, String)>>,
    /// The plugin whose settings Settings › Plugins shows, and its form and
    /// values once read (client protocol 1.81.0).
    pub plugin_settings: RwSignal<Option<OpenPluginSettings>>,
    /// A restart the daemon scheduled, as the page says it, until the
    /// connection closes.
    pub restarting: RwSignal<Option<String>>,
    /// The first-run sheet and the daemon's onboarding answer.
    pub onboarding: Onboarding,
}

impl Default for Workspace {
    fn default() -> Self {
        Self::new()
    }
}

/// What the page shows of the viewed session's projection besides its
/// transcript. Its readers (the composer's buttons, the working spinner,
/// the context size) hear of a store change only when one of these moved.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Viewed {
    /// A run, or a call still running.
    pub running: bool,
    /// A run or a compaction to stop.
    pub stoppable: bool,
    pub context_tokens: Option<u64>,
    /// The window `context_tokens` fills, when the session says it (an ACP
    /// agent's).
    pub context_window: Option<u64>,
    /// The latest request's prompt cache, for the cache badge.
    pub cache_clock: Option<cookie_agent_client_state::cache::CacheClock>,
}

impl Workspace {
    pub fn new() -> Self {
        let store = StoredValue::new(StateStore::default());
        let revision = RwSignal::new(0);
        let selected = RwSignal::new(None::<SessionId>);
        let runtimes = RwSignal::new(None::<cookie_agent_protocol::RuntimesListResult>);
        let runtime_homes = Memo::new(move |_| {
            runtimes
                .with(|listing| {
                    listing
                        .as_ref()
                        .map(cookie_agent_client_state::paths::RuntimeHomes::from_listing)
                })
                .unwrap_or_default()
        });
        let runtime_machines = Memo::new(move |_| {
            runtimes.with(|listing| {
                listing
                    .as_ref()
                    .map(cookie_agent_client_state::call_machines::RuntimeMachines::from_listing)
            })
        });
        let viewed = Memo::new(move |_| {
            let Some(session_id) = selected.get() else {
                return Viewed::default();
            };
            revision.track();
            store.with_value(|store: &StateStore| {
                store
                    .sessions
                    .get(&session_id)
                    .map(|state| Viewed {
                        running: state.active_run.is_some()
                            || state.tools.values().any(|tool| {
                                tool.status == cookie_agent_client_state::ToolStatus::Running
                            }),
                        stoppable: state.active_run.is_some() || state.is_compacting(),
                        context_tokens: state.context_tokens,
                        context_window: state.context_window,
                        cache_clock: state.cache_clock,
                    })
                    .unwrap_or_default()
            })
        });
        let workspace = Self {
            client: StoredValue::new(None),
            store,
            revision,
            deferred: StoredValue::new(None),
            viewed,
            runtime: StoredValue::new(RuntimeState::default()),
            runtime_revision: RwSignal::new(0),
            sent: Trigger::new(),
            reveal_row: RwSignal::new(None),
            sessions: RwSignal::new(Vec::new()),
            selected,
            syncing: RwSignal::new(None),
            scroll_marks: StoredValue::new(HashMap::new()),
            held_unread: RwSignal::new(None),
            opening_tree: StoredValue::new(None),
            new_session: RwSignal::new(true),
            lists_attachments: RwSignal::new(false),
            selection: RwSignal::new(crate::cards::Selection::global_only()),
            card_errors: RwSignal::new(HashMap::new()),
            creating: RwSignal::new(false),
            draft_error: RwSignal::new(None),
            group_open: RwSignal::new(HashMap::new()),
            directory_filter: RwSignal::new(None),
            session_search: RwSignal::new(None),
            session_filter: RwSignal::new(Default::default()),
            filter_open: RwSignal::new(false),
            owned: StoredValue::new(HashSet::new()),
            read_only: RwSignal::new(HashMap::new()),
            ownership_classifications: StoredValue::new(HashMap::new()),
            next_ownership_classification: StoredValue::new(0),
            subscriptions: StoredValue::new(Subscriptions::default()),
            offline: StoredValue::new(offline::OfflineCache::default()),
            opening: RwSignal::new(HashSet::new()),
            draft: RwSignal::new(None),
            preset: RwSignal::new(None),
            draft_publish: StoredValue::new(DraftPublish::default()),
            permission_modes: RwSignal::new(HashMap::new()),
            new_session_mode: RwSignal::new(None),
            usage: RwSignal::new(None),
            costs: RwSignal::new(HashMap::new()),
            cost_debounce: StoredValue::new(HashMap::new()),
            level: RwSignal::new(level_from_storage(
                browser::load(EVENT_LEVEL_KEY).as_deref(),
            )),
            transcript: RwSignal::new(crate::connect::transcript_from_storage(
                browser::load(crate::connect::TRANSCRIPT_KEY).as_deref(),
            )),
            expanded: RwSignal::new(HashMap::new()),
            composer: RwSignal::new(String::new()),
            speech: RwSignal::new(None),
            dictation: crate::dictation::Dictation::new(),
            status: RwSignal::new(String::new()),
            answering: RwSignal::new(HashMap::new()),
            status_live: RwSignal::new(false),
            panel: RwSignal::new(None),
            agent_command: RwSignal::new(None),
            queue_item: RwSignal::new(None),
            live_metas: RwSignal::new(HashMap::new()),
            tree: RwSignal::new(None),
            tree_root: RwSignal::new(None),
            tree_expanded: RwSignal::new(false),
            collapsed: RwSignal::new(HashSet::new()),
            unfolded_groups: RwSignal::new(HashSet::new()),
            row_trees: RwSignal::new(HashMap::new()),
            row_tree_reads: StoredValue::new(HashMap::new()),
            row_tree_toggled: Trigger::new(),
            tree_refresh: StoredValue::new(tree::TreeRefresh::default()),
            reads: StoredValue::new(reads::Reads::default()),
            session_list: StoredValue::new(Default::default()),
            session_window: StoredValue::new(
                cookie_agent_client_state::session_window::SessionWindow::recent(
                    cookie_agent_client_state::session_filter::ActiveWithin::default().days(),
                ),
            ),
            has_older_sessions: RwSignal::new(false),
            session_rollback: RwSignal::new(None),
            user_menu: RwSignal::new(None),
            text_menu: RwSignal::new(None),
            goal_draft: RwSignal::new(String::new()),
            skills: RwSignal::new(None),
            session_tools: RwSignal::new(None),
            draft_exposure: RwSignal::new(Default::default()),
            draft_at_skills: RwSignal::new(false),
            draft_panel: RwSignal::new(None),
            editor_exposure: RwSignal::new(Default::default()),
            runtime_groups: RwSignal::new(HashMap::new()),
            skill_query: RwSignal::new(String::new()),
            skill_list: RwSignal::new(None),
            skill_list_session: RwSignal::new(false),
            skill_list_query: RwSignal::new(String::new()),
            asset_filter: RwSignal::new(Default::default()),
            assets_opened: RwSignal::new(false),
            asset_filter_open: RwSignal::new(false),
            asset_list: RwSignal::new(None),
            asset_rows: RwSignal::new(ASSET_ROWS),
            assets_changed_at: StoredValue::new(0),
            asset_query: RwSignal::new(String::new()),
            asset_kind: RwSignal::new(None),
            asset_list_layout: RwSignal::new(
                crate::browser::load(crate::workspace::ASSET_LAYOUT_KEY).as_deref() == Some("list"),
            ),
            asset_page: RwSignal::new(None),
            asset_menu: RwSignal::new(None),
            asset_context: RwSignal::new(None),
            asset_renaming: RwSignal::new(None),
            asset_deleting: RwSignal::new(None),
            has_shares: RwSignal::new(false),
            has_star: RwSignal::new(false),
            star: RwSignal::new(StarPhase::Hidden),
            update: RwSignal::new(Default::default()),
            update_dialog: RwSignal::new(false),
            guest: RwSignal::new(None),
            session_share_dialog: RwSignal::new(None),
            share_url: RwSignal::new(None),
            address: RwSignal::new(None),
            address_dialog: RwSignal::new(false),
            default_permission_mode: RwSignal::new(PermissionMode::default()),
            share_page_base: RwSignal::new(String::new()),
            share_list: RwSignal::new(None),
            share_dialog: RwSignal::new(None),
            share_revoking_all: RwSignal::new(false),
            skills_update_note: RwSignal::new(None),
            skills_updating: RwSignal::new(false),
            skill_pick: RwSignal::new(None),
            skill_args: RwSignal::new(String::new()),
            permissions: RwSignal::new(None),
            permission_suggestions: RwSignal::new(None),
            suggestion_writes: RwSignal::new(HashSet::new()),
            draft_rules: RwSignal::new(Vec::new()),
            draft_agent_options: RwSignal::new(Default::default()),
            permission_request: StoredValue::new(0),
            attachments: RwSignal::new(Vec::new()),
            uploads: RwSignal::new(Vec::new()),
            reading: RwSignal::new(Vec::new()),
            next_upload: StoredValue::new(0),
            draft_files: StoredValue::new(Vec::new()),
            composer_drafts: StoredValue::new(drafts::ComposerDrafts::default()),
            next_draft_file: StoredValue::new(0),
            attach_offers: RwSignal::new(VecDeque::new()),
            runtimes,
            runtime_homes,
            runtime_machines,
            connecting: RwSignal::new(std::collections::BTreeSet::new()),
            machines: RwSignal::new(None),
            mcp_servers: RwSignal::new(None),
            can_sign_in: RwSignal::new(false),
            shares_acp_agents: RwSignal::new(false),
            agent_documents: RwSignal::new(None),
            sign_ins: RwSignal::new(crate::oauth::waiting()),
            sign_in_outcome: RwSignal::new(None),
            sign_in_waiting: StoredValue::new(None),
            supports_catalog_refresh: RwSignal::new(false),
            catalog_refresh: RwSignal::new(CatalogRefresh::Idle),
            provider_operations: RwSignal::new(HashMap::new()),
            config: RwSignal::new(None),
            config_drafts: RwSignal::new(HashMap::new()),
            config_error: RwSignal::new(None),
            config_form_drafts: RwSignal::new(std::collections::BTreeMap::new()),
            config_edit: RwSignal::new(None),
            agent_open: RwSignal::new(None),
            agent_tab: RwSignal::new(AgentTab::Resolved),
            memory: RwSignal::new(None),
            memory_edit: RwSignal::new(None),
            memory_pending: RwSignal::new(None),
            memory_focus: RwSignal::new(None),
            plugins: RwSignal::new(None),
            has_crons: RwSignal::new(false),
            crons: RwSignal::new(None),
            has_webhooks: RwSignal::new(false),
            webhooks: RwSignal::new(None),
            webhook_selected: RwSignal::new(None),
            webhook_tab: RwSignal::new(WebhookTab::Setup),
            webhook_confirm: RwSignal::new(None),
            webhook_form: RwSignal::new(None),
            webhook_submitting: RwSignal::new(false),
            webhook_error: RwSignal::new(None),
            webhook_revealed: RwSignal::new(None),
            webhook_event: RwSignal::new(None),
            has_files: RwSignal::new(false),
            files: files::FilesState::default(),
            session_files: files::FilesState::default(),
            files_change: RwSignal::new(false),
            files_clipboard: RwSignal::new(None),
            files_ops: RwSignal::new(Vec::new()),
            files_tray: RwSignal::new(false),
            files_drag: RwSignal::new(None),
            has_forwards: RwSignal::new(false),
            forwards: RwSignal::new(None),
            forward_selected: RwSignal::new(None),
            forward_tab: RwSignal::new(ForwardTab::Overview),
            forward_confirm: RwSignal::new(None),
            forward_form: RwSignal::new(false),
            forward_error: RwSignal::new(None),
            has_push: RwSignal::new(false),
            keeps_unread: RwSignal::new(false),
            keeps_pins: RwSignal::new(false),
            answers_delivery: RwSignal::new(false),
            deliveries: RwSignal::new(std::collections::HashMap::new()),
            delivery_request: StoredValue::new(0),
            picking: selection::Picking::new(),
            notifications: RwSignal::new(None),
            push_context: RwSignal::new(crate::push::PushContext::default()),
            push_busy: RwSignal::new(false),
            push_error: RwSignal::new(None),
            push_test: RwSignal::new(None),
            presence_sent: StoredValue::new(None),
            last_input: StoredValue::new(browser::now_ms()),
            cron_selected: RwSignal::new(None),
            cron_form: RwSignal::new(None),
            cron_submitting: RwSignal::new(false),
            cron_error: RwSignal::new(None),
            can_delete: RwSignal::new(false),
            delete_error: RwSignal::new(None),
            archive_error: RwSignal::new(None),
            archived_page: RwSignal::new(None),
            archive_check: StoredValue::new(0),
            title_edit: RwSignal::new(None),
            rename_error: RwSignal::new(None),
            view: RwSignal::new(crate::layout::View::Chat),
            settings_section: RwSignal::new(None),
            sidebar_open: RwSignal::new(false),
            sidebar_pinned: RwSignal::new(crate::connect::sidebar_shown(
                browser::load(crate::connect::SIDEBAR_KEY).as_deref(),
            )),
            narrow: RwSignal::new(browser::matches(browser::PHONE_QUERY)),
            desktop: RwSignal::new(browser::matches(browser::DESKTOP_QUERY)),
            has_projects: RwSignal::new(false),
            projects: RwSignal::new(Vec::new()),
            sections_open: RwSignal::new(HashMap::new()),
            new_project: RwSignal::new(None),
            moving: RwSignal::new(None),
            project_editor: RwSignal::new(None),
            editor_selection: RwSignal::new(crate::cards::Selection::default()),
            project_error: RwSignal::new(None),
            history: StoredValue::new(Vec::new()),
            traversing: StoredValue::new(false),
            transient: RwSignal::new(false),
            transient_close: StoredValue::new(None),
            connection: StoredValue::new(0),
            can_restart: RwSignal::new(false),
            config_status: RwSignal::new(None),
            restart_confirm: RwSignal::new(false),
            media_viewer: RwSignal::new(None),
            media_group: RwSignal::new(Vec::new()),
            asset_panel: RwSignal::new(None),
            plugin_pages_here: RwSignal::new(false),
            plugin_page: RwSignal::new(None),
            plugin_settings: RwSignal::new(None),
            restarting: RwSignal::new(None),
            onboarding: Onboarding::default(),
        };
        workspace.restore_outbox();
        workspace
    }

    /// The connection, `None` while the page reconnects: what needs it
    /// then does nothing (the reconnecting banner says why), and a redial
    /// reads again what is open ([`Workspace::reread_open`]), rather
    /// than a read failing on the closed connection and its error staying.
    pub(crate) fn client(self) -> Option<Client> {
        self.client.get_value()
    }

    /// Reads the projections; tracks `revision` when called reactively.
    pub fn with_store<T>(self, read: impl FnOnce(&StateStore) -> T) -> T {
        self.revision.track();
        self.store.with_value(read)
    }

    fn update_store<T>(self, update: impl FnOnce(&mut StateStore) -> T) -> T {
        let result = self
            .store
            .try_update_value(update)
            .expect("the store lives");
        let deferred = self
            .deferred
            .try_update_value(|deferred| deferred.as_mut().map(|changed| *changed = true))
            .flatten();
        if deferred.is_none() {
            self.revision
                .update(|revision| *revision = revision.wrapping_add(1));
        }
        result
    }

    /// Applies a batch of deliveries (`apply`) with one store change for
    /// the page to hear of, however many of them changed the store.
    pub fn batch(self, apply: impl FnOnce()) {
        self.deferred.set_value(Some(false));
        apply();
        if self.deferred.try_update_value(Option::take).flatten() == Some(true) {
            self.revision
                .update(|revision| *revision = revision.wrapping_add(1));
        }
    }

    /// Reads the runtime snapshot; tracks `runtime_revision`.
    pub fn with_runtime<T>(self, read: impl FnOnce(&RuntimeState) -> T) -> T {
        self.runtime_revision.track();
        self.runtime.with_value(read)
    }

    fn owned(self, session_id: SessionId) -> bool {
        self.owned.with_value(|owned| owned.contains(&session_id))
    }

    fn is_current(self, connection: u64) -> bool {
        self.connection.get_value() == connection
    }

    /// Adopts a connection: the first one, or a redialed one after a drop.
    /// A redial rebuilds what the old connection fed, as the TUI does: the
    /// viewed session from a full replay, the lists, approvals, and mode.
    pub fn adopt(self, client: Client) {
        let reconnected = self.connection.get_value() > 0;
        // A page shown from the cache reads on from it as a redial reads on
        // from what the page held.
        let resumed = reconnected || self.take_launched_from_cache();
        self.connection.update_value(|connection| *connection += 1);
        // This connection counts its subscriptions' generations from the
        // first: what the last one rebuilt, or the cache folded, continues.
        self.update_store(StateStore::restart_generations);
        // What the status line says now came before this connection: an
        // error of a request the old one dropped, or that the page was not
        // connected. Requests on the old connection all failed as it
        // closed, so what is said from here on is about this one.
        if reconnected && self.status.with_untracked(|status| !status.is_empty()) {
            self.status.set(String::new());
        }
        // A guest reaches its one session, so nothing daemon-wide is offered.
        let full = self.guest.get_untracked().is_none();
        for offered in [
            self.can_delete,
            self.lists_attachments,
            self.has_projects,
            self.can_sign_in,
            self.has_crons,
            self.has_webhooks,
            self.has_files,
            self.files_change,
            self.can_restart,
            self.has_push,
            self.keeps_unread,
            self.keeps_pins,
            self.has_shares,
            self.has_star,
        ] {
            offered.set(full);
        }
        self.shares_acp_agents.set(true);
        self.has_forwards.set(true);
        self.answers_delivery.set(true);
        self.share_list.set(None);
        // A new connection has heard nothing of what the page shows.
        self.presence_sent.set_value(None);
        self.restarting.set(None);
        self.restart_confirm.set(false);
        self.supports_catalog_refresh
            .set(full && client.supports_catalog_refresh());
        self.catalog_refresh.set(CatalogRefresh::Idle);
        self.client.set_value(Some(client));
        self.refresh_config_status();
        self.refresh_shares();
        self.refresh_star();
        self.update_dialog.set(false);
        self.update.set(Default::default());
        self.read_update(None);
        self.subscriptions
            .update_value(|subscriptions| subscriptions.reset());
        self.finish_waiting_sign_in();
        self.resend_outbox();
        let selected = self.selected.get_untracked();
        self.refresh_onboarding(!reconnected);
        // Below desktop widths the page opens on its sessions, over a new
        // session: what it is opened for is mostly a session already going,
        // and only a desktop has room for the sidebar and the new session
        // side by side. A notification's session, opened next,
        // closes them.
        if !reconnected
            && self.guest.get_untracked().is_none()
            && !browser::matches(browser::DESKTOP_QUERY)
            && self.new_session.get_untracked()
            && self.view.get_untracked() == crate::layout::View::Chat
        {
            self.sidebar_open.set(true);
        }
        self.report_presence();
        if reconnected {
            self.reread_open();
        }
        if reconnected {
            // The daemon may be a new process, which owns none of the
            // sessions the last one did: a session it does not own answers
            // `event.subscribe` with a snapshot that no tail keeps current.
            // Each is classified (taken) again, as opening it does.
            self.owned.set_value(HashSet::new());
        }
        // The open session reads first, before the lists: what the user
        // looks at catches up soonest, and says "Syncing…" until it has.
        // An Archived page reads its archive again: it may have been
        // unarchived meanwhile. Nothing of it is subscribed.
        let archived = selected.filter(|session_id| {
            self.archived_page.with_untracked(|page| {
                page.as_ref()
                    .is_some_and(|page| page.session == *session_id)
            })
        });
        if resumed && let Some(session_id) = archived {
            self.syncing.set(None);
            self.read_archived_page(session_id);
        } else if resumed && let Some(session_id) = selected {
            self.syncing.set(Some(session_id));
            // What the page holds of a settled session is still good, so
            // it reads on from there. One with a run going reads again:
            // only a read from the start gets the reply streaming now.
            let settled = self.store.with_value(|store| {
                store.sessions.get(&session_id).is_some_and(|state| {
                    state.active_run.is_none() && state.last_event_at.is_some()
                })
            });
            let subscribe = self
                .subscriptions
                .try_update_value(|subscriptions| {
                    if settled {
                        subscriptions.subscribe_from_cursor(session_id, false)
                    } else {
                        subscriptions.subscribe_from_scratch(session_id, false)
                    }
                })
                .expect("the subscriptions live");
            self.send_subscribe(subscribe);
            // Owned again, the snapshot subscription becomes live.
            if self.resumes_on_open(session_id) {
                self.classify_again(session_id);
            }
            // A replay that never says it ended leaves no "Syncing…" up.
            set_timeout(
                move || {
                    if self.syncing.try_get_untracked().flatten() == Some(session_id) {
                        self.syncing.set(None);
                    }
                },
                std::time::Duration::from_secs(30),
            );
        } else {
            self.syncing.set(None);
        }
        spawn_local(async move {
            if resumed
                && let Some(session_id) = selected
                && archived.is_none()
            {
                self.refresh_approvals(session_id);
                self.load_permission_mode(session_id);
                self.refresh_cost(session_id);
            }
            self.refresh_lists().await;
            if !reconnected && let Some(guest) = self.guest.get_untracked() {
                self.open_session(guest.session);
            }
        });
    }

    /// The connection dropped: nothing is subscribed on it any more, and
    /// nothing is sent on it until a redial is adopted.
    pub fn disconnected(self) {
        self.client.set_value(None);
        self.subscriptions
            .update_value(|subscriptions| subscriptions.reset());
        self.opening.update(HashSet::clear);
    }

    /// Reads the session list, as far back as its window reaches, and the
    /// runtime snapshot again.
    pub async fn refresh_lists(self) {
        let Some(client) = self.client() else {
            return;
        };
        self.read_session_list(&client).await;
        self.refresh_projects();
        self.poll_runtimes();
        self.poll_crons();
        self.poll_webhooks();
        self.poll_forwards();
        self.poll_files_ops();
        match client.runtime_snapshot().await {
            Ok(result) => {
                self.runtime
                    .update_value(|runtime| runtime.install_initial(result.snapshot));
                self.runtime_revision.update(|revision| *revision += 1);
                if self.draft.get_untracked().is_none() {
                    self.draft.set(self.default_draft());
                }
            }
            Err(error) => self.status.set(format!(
                "runtime snapshot unavailable: {}",
                crate::errors::describe(&error)
            )),
        }
    }

    /// Reads the session list, as far back as its window reaches. The
    /// default window that finds none of its own sessions (only pinned,
    /// unread, and busy ones) rolls back to the days up to the newest
    /// session's last activity, and reads again.
    async fn read_session_list(self, client: &Client) {
        use cookie_agent_client_state::session_window::{SessionWindow, holds_nothing_recent};
        if let Some(guest) = self.guest.get_untracked() {
            let params = cookie_agent_protocol::SessionGetParams {
                session: guest.session,
            };
            match client.get_session(params).await {
                Ok(result) => {
                    self.note_metas([&result.session]);
                    self.sessions.set(vec![result.session]);
                }
                Err(error) => self.status.set(crate::errors::describe(&error)),
            }
            return;
        }
        let read = self.session_list.try_update_value(|list| list.begin());
        let base = self
            .session_filter
            .with_untracked(cookie_agent_client_state::session_filter::SessionFilter::list_params);
        let read_params =
            |window: SessionWindow| window.read_params(base.clone(), crate::clock::now());
        let params = self
            .session_window
            .with_value(|window| read_params(*window));
        let mut answer = client.list_sessions(params.clone()).await;
        let days = self.session_filter.with_untracked(|filter| {
            (*filter == Default::default())
                .then_some(filter.within.days())
                .flatten()
        });
        if let (Ok(result), Some(since), Some(days)) = (&answer, params.active_since, days)
            && self.session_window.with_value(SessionWindow::is_recent)
            && result.older.is_some()
            && holds_nothing_recent(&result.sessions, since)
            && let Some(newest) = newest_older(client, result.older).await
        {
            let window = SessionWindow::rolled_back(newest, days);
            self.session_window.set_value(window);
            answer = client.list_sessions(read_params(window)).await;
        }
        self.session_rollback.set(
            self.session_window
                .with_value(SessionWindow::rolled_back_to),
        );
        if let Some(read) = read {
            match answer {
                Ok(result) => {
                    self.session_window
                        .update_value(|window| window.read(result.older));
                    self.has_older_sessions.set(result.older.is_some());
                    if let Some(sessions) = self
                        .session_list
                        .try_update_value(|list| list.land(read, result.sessions, base.archived))
                        .flatten()
                        && self.sessions.with_untracked(|shown| *shown != sessions)
                    {
                        self.note_metas(&sessions);
                        self.sessions.set(sessions);
                    }
                    self.cache_list_read();
                    // Subagents may have changed while nobody listened.
                    self.refresh_row_trees();
                }
                Err(error) => {
                    self.session_list.update_value(|list| list.fail(read));
                    self.status.set(crate::errors::describe(&error));
                }
            }
        }
    }

    /// Applies one delivery of the connection's stream.
    pub fn handle(self, delivery: ClientDelivery) {
        self.cache_observe(&delivery);
        match &delivery {
            ClientDelivery::SessionsChanged(change) => {
                self.apply_sessions_change((**change).clone());
                return;
            }
            ClientDelivery::RuntimeChanged(changed) => {
                let applied = self
                    .runtime
                    .try_update_value(|runtime| {
                        let duplicate = runtime.revision() == Some(&changed.snapshot.revision);
                        runtime.apply_notification((**changed).clone()) || duplicate
                    })
                    .unwrap_or(true);
                self.runtime_revision.update(|revision| *revision += 1);
                if !applied {
                    // Outside the predecessor chain: fetch the current one.
                    self.resync_runtime();
                }
                self.config_may_have_changed(&changed.reasons);
                return;
            }
            ClientDelivery::RecoveryFailed { session_id, error } => {
                self.note_recovery_failed(*session_id);
                self.status.set(format!("recovery failed: {error}"));
                return;
            }
            ClientDelivery::ProjectsChanged(_) => {
                self.refresh_projects();
                return;
            }
            ClientDelivery::CronsChanged(_) => {
                self.poll_crons();
                return;
            }
            ClientDelivery::WebhooksChanged(_) => {
                self.poll_webhooks();
                return;
            }
            ClientDelivery::ForwardsChanged(_) => {
                self.poll_forwards();
                return;
            }
            ClientDelivery::FilesOpChanged(op) => {
                self.install_files_op(op.as_ref().clone());
                return;
            }
            ClientDelivery::NotificationsChanged(_) => {
                if self.notifications.with_untracked(Option::is_some) {
                    self.poll_notifications();
                }
                return;
            }
            ClientDelivery::OnboardingChanged(status) => {
                self.apply_onboarding_change((**status).clone());
                return;
            }
            ClientDelivery::PluginEvent(event) => {
                if self.selected.get_untracked() == Some(event.session_id) {
                    self.status
                        .set(cookie_agent_client_state::plugins::plugin_event_status(
                            event,
                        ));
                }
                return;
            }
            ClientDelivery::MemoryChanged(_) if self.has_projects.get_untracked() => {
                // A project's memory count follows its memories.
                self.refresh_projects();
                self.refresh_open_panel(&delivery);
                return;
            }
            ClientDelivery::AssetsChanged(_) => {
                crate::assets::refresh(self);
                if self.assets_opened.get_untracked() {
                    self.assets_changed_later();
                }
                return;
            }
            ClientDelivery::SharesChanged(_) => {
                self.refresh_shares();
                return;
            }
            ClientDelivery::UpdateChanged(_) => {
                self.read_update(None);
                return;
            }
            ClientDelivery::StarChanged(_) => {
                self.refresh_star();
                return;
            }
            ClientDelivery::McpChanged(_)
            | ClientDelivery::RuntimesChanged(_)
            | ClientDelivery::PluginsChanged(_)
            | ClientDelivery::MachinesChanged(_)
            | ClientDelivery::MemoryChanged(_) => {
                // The cards, every path's home, and an open runtimes
                // panel or Machines view follow the runtimes.
                if matches!(
                    delivery,
                    ClientDelivery::RuntimesChanged(_) | ClientDelivery::MachinesChanged(_)
                ) {
                    self.poll_runtimes();
                }
                // An open panel refreshes now instead of at its next poll.
                self.refresh_open_panel(&delivery);
                return;
            }
            ClientDelivery::Disconnected { .. } | ClientDelivery::Diagnostic { .. } => return,
            _ => {}
        }
        let selected = self.selected.get_untracked();
        // What the rest needs to know of the event, read before the store
        // takes it: the store reduces the event it is handed without a copy.
        let event = match &delivery {
            ClientDelivery::Live { message, .. } => match message.as_ref() {
                cookie_agent_protocol::EventSubscriptionMessage::Event { event } => {
                    Some(event.as_ref())
                }
                _ => None,
            },
            ClientDelivery::ReplayEvent { event, .. } => Some(event.as_ref()),
            _ => None,
        };
        let live = matches!(&delivery, ClientDelivery::Live { .. });
        let run_ended = event.and_then(|event| {
            (live && matches!(&event.payload, EventPayload::RunFinished { .. }))
                .then_some(event.session_id)
        });
        let cost_changed = event.and_then(|event| {
            matches!(
                event.payload,
                EventPayload::ModelUsageRecorded { .. }
                    | EventPayload::InternalAgentUsageRecorded { .. }
            )
            .then_some(event.session_id)
        });
        let replay_ended = match &delivery {
            ClientDelivery::ReplayEnd { session_id, .. } => Some(*session_id),
            _ => None,
        };
        // A delegation's lifecycle is how a child's status reaches the
        // tree; a link, a run end, or a finished replay can change it too.
        let tree_changed = replay_ended.is_some_and(|session_id| self.in_viewed_tree(session_id))
            || event.is_some_and(|event| {
                matches!(
                    &event.payload,
                    EventPayload::ToolCallLinked { .. }
                        | EventPayload::RunFinished { .. }
                        | EventPayload::DelegationProgressed { .. }
                        | EventPayload::DelegationFinished { .. }
                        | EventPayload::DelegateChildTerminated { .. }
                ) && self.in_viewed_tree(event.session_id)
            });
        // A guest's listing holds only what its session attaches.
        let guest_attached = self.is_guest()
            && event.is_some_and(|event| {
                matches!(&event.payload, EventPayload::RuntimeAttached { .. })
            });
        let permissions_changed = self.panel.get_untracked() == Some(Panel::Permissions)
            && !self.new_session.get_untracked()
            && (replay_ended.is_some_and(|session_id| selected == Some(session_id))
                || (live
                    && event.is_some_and(|event| {
                        selected == Some(event.session_id)
                            && (event.payload.session_permission_overlay().is_some()
                                || matches!(
                                    event.payload,
                                    EventPayload::SessionPermissionSuggestionsSet { .. }
                                ))
                    })));
        let outcome = self.update_store(|store| store.apply_delivery(delivery));
        if guest_attached {
            self.poll_runtimes();
        }
        if let Some(session_id) = replay_ended {
            self.opening.update(|opening| {
                opening.remove(&session_id);
            });
            if self.syncing.get_untracked() == Some(session_id) {
                self.syncing.set(None);
            }
        }
        if let Some(session_id) = run_ended
            && !self.release_if_left(session_id)
        {
            self.trim_watched(session_id);
        }
        // A session whose tree left the recent set during its replay, which
        // kept it then, goes once the replay ends.
        if let Some(session_id) = replay_ended
            && !self.release_if_left(session_id)
        {
            let owned = self.owned(session_id);
            if let Some(subscribe) = self
                .subscriptions
                .try_update_value(|subscriptions| subscriptions.note_replay_end(session_id, owned))
                .flatten()
            {
                self.send_subscribe(subscribe);
            }
        }
        if tree_changed {
            self.refresh_tree();
        }
        match outcome {
            DeliveryOutcome::Applied => {
                if permissions_changed {
                    self.load_permissions();
                }
                self.sync_draft();
                self.restore_voided_inputs();
                if let Some(session_id) = cost_changed {
                    self.refresh_cost(session_id);
                }
            }
            DeliveryOutcome::Gap { cursor, .. } => {
                self.status
                    .set(format!("event gap after sequence {cursor}; replaying"));
            }
            DeliveryOutcome::ReplayFailed { session_id } => {
                self.status
                    .set("incomplete replay; retrying recovery".into());
                if let Some(client) = self.client() {
                    client.recover_session(session_id, true);
                }
                let owned = self.owned(session_id);
                self.subscriptions
                    .update_value(|subscriptions| subscriptions.recover(session_id, owned));
            }
        }
    }

    /// Hands the store `sessions`' listings: their settings are what a
    /// session's model and tool exposure show. The draft follows the viewed
    /// session's.
    fn note_metas<'a>(self, sessions: impl IntoIterator<Item = &'a SessionMeta>) {
        self.update_store(|store| {
            for session in sessions {
                store.note_session_meta(session);
            }
        });
        self.sync_draft();
    }

    /// [`Self::note_metas`] for every session of `tree`.
    fn note_tree(self, tree: &cookie_agent_protocol::SessionTree) {
        self.update_store(|store| store.note_session_tree(tree));
        self.sync_draft();
    }

    fn apply_sessions_change(self, change: SessionsChangedNotification) {
        // A `session.list` answer on its way may predate this change.
        self.session_list.update_value(|list| list.note(&change));
        // The viewed session's model moved: another client's pick wins over
        // this one's unsent pick, and the draft follows the session.
        if let SessionsChangedNotification::Upserted { session } = &change {
            let moved = self.update_store(|store| store.note_session_meta(session));
            if moved && self.selected.get_untracked() == Some(session.session_id) {
                let model = session.settings.model.as_ref();
                let foreign = self
                    .draft_publish
                    .try_update_value(|publish| {
                        let foreign = publish.is_foreign_pick(model);
                        if foreign {
                            publish.yield_to_foreign_pick();
                        }
                        foreign
                    })
                    .unwrap_or_default();
                if foreign {
                    self.status
                        .set("the model was picked by another client".into());
                }
            }
            self.sync_draft();
        }
        // A child that joined the shown tree with no event of its parent's,
        // as an ACP agent's own subagent does, shows once the tree is read
        // again.
        if let SessionsChangedNotification::Upserted { session } = &change
            && self.tree.with_untracked(|tree| {
                cookie_agent_client_state::tree::joins(
                    self.tree_root.get_untracked(),
                    tree.as_ref(),
                    session,
                )
            })
        {
            self.refresh_tree();
        }
        // A subagent of a root whose row shows its tree changed: the row
        // reads the tree again.
        if let SessionsChangedNotification::Upserted { session } = &change
            && let SessionOrigin::Delegated {
                root_session_id, ..
            } = session.origin
        {
            self.refresh_row_tree(root_session_id);
            self.note_live_meta(root_session_id, session);
        }
        if let SessionsChangedNotification::Upserted { session } = &change {
            self.note_archiving(session);
            if session.archived_at.is_some() {
                self.cache_drop(session.session_id);
            }
        }
        match change {
            SessionsChangedNotification::Upserted { .. } => {
                // A project's session count follows its sessions, which
                // `project.changed` does not announce.
                // A session announced as the list holds it wakes no row.
                let archived = self.session_filter.with_untracked(|filter| filter.archived);
                let mut applied = crate::session_list::Applied::default();
                self.sessions.maybe_update(|sessions| {
                    applied = crate::session_list::apply_change(sessions, &change, archived);
                    applied.changed
                });
                if applied.moved {
                    self.refresh_projects();
                }
            }
            SessionsChangedNotification::Removed { session_id } => {
                self.forget_removed(session_id);
                self.refresh_projects();
            }
            SessionsChangedNotification::ApprovalsChanged {
                root_session_id, ..
            } => {
                // The daemon names the tree by its root; a subagent of it
                // may be the one open.
                if self
                    .selected
                    .get_untracked()
                    .is_some_and(|selected| self.root_of(selected) == root_session_id)
                {
                    self.refresh_approvals(root_session_id);
                }
            }
            SessionsChangedNotification::PermissionModeChanged {
                root_session_id,
                mode,
                ..
            } => {
                // Newer than a `session.permission.get` on its way.
                self.supersede_reads(|reads| {
                    reads.permission_modes.entry(root_session_id).or_default()
                });
                self.permission_modes.update(|modes| {
                    modes.insert(root_session_id, mode);
                });
            }
            SessionsChangedNotification::Resync => {
                let selected = self.selected.get_untracked();
                spawn_local(async move {
                    self.refresh_lists().await;
                    if let Some(session_id) = selected {
                        self.refresh_approvals(session_id);
                        self.load_permission_mode(session_id);
                    }
                });
            }
        }
    }

    /// A session the daemon removed (deleted with its tree): out of the
    /// list and the store; a page viewing it starts a new session instead.
    fn forget_removed(self, session_id: SessionId) {
        self.cache_drop(session_id);
        self.sessions.maybe_update(|sessions| {
            let before = sessions.len();
            sessions.retain(|session| session.session_id != session_id);
            sessions.len() != before
        });
        let viewed = self.selected.get_untracked() == Some(session_id)
            || self.tree_root.get_untracked() == Some(session_id);
        if viewed && !self.new_session.get_untracked() {
            self.start_new_session();
        }
        self.forget_composer_draft(session_id);
        self.forget_session_state(session_id);
        self.forget_row_tree(session_id);
        self.unpick(session_id);
        // The daemon dropped its subscription already: nothing to send.
        self.subscriptions.update_value(|subscriptions| {
            subscriptions.release(session_id);
        });
        self.update_store(|store| store.forget_session(session_id));
        if self.delete_error.with_untracked(|error| {
            error
                .as_ref()
                .is_some_and(|(failed, _)| *failed == session_id)
        }) {
            self.delete_error.set(None);
        }
    }

    /// Drops what the page kept by `session_id`, removed: its reads, its
    /// mode, cost, opened rows, and ownership. A map that holds nothing of
    /// it is left alone, waking none of its readers.
    fn forget_session_state(self, session_id: SessionId) {
        fn forget<V: Send + Sync + 'static>(
            map: RwSignal<HashMap<SessionId, V>>,
            session_id: SessionId,
        ) {
            if map.with_untracked(|map| map.contains_key(&session_id)) {
                map.update(|map| {
                    map.remove(&session_id);
                });
            }
        }
        self.reads
            .update_value(|reads| reads.forget_session(session_id));
        self.cost_debounce.update_value(|debounce| {
            debounce.remove(&session_id);
        });
        forget(self.permission_modes, session_id);
        forget(self.costs, session_id);
        forget(self.expanded, session_id);
        self.owned.update_value(|owned| {
            owned.remove(&session_id);
        });
        if self
            .read_only
            .with_untracked(|read_only| read_only.contains_key(&session_id))
        {
            self.read_only.update(|read_only| {
                read_only.remove(&session_id);
            });
        }
    }

    /// Deletes the root session `session_id` and its subagents, as the
    /// list showed it when the user confirmed. The list loses it when the
    /// daemon says `session.changed` `removed`; a refusal shows the
    /// daemon's message.
    pub fn delete_session(self, session_id: SessionId) {
        use cookie_agent_client_state::session_delete::{SessionDeleteOutcome, delete_session};
        let Some(session) = self.sessions.with_untracked(|sessions| {
            sessions
                .iter()
                .find(|session| session.session_id == session_id)
                .cloned()
        }) else {
            return;
        };
        let Some(client) = self.client() else {
            return;
        };
        self.delete_error.set(None);
        spawn_local(async move {
            let message = match delete_session(&client, &session).await {
                SessionDeleteOutcome::Deleted(deleted) => {
                    let subagents = deleted.len().saturating_sub(1);
                    self.status.set(match subagents {
                        0 => "deleted the session".to_owned(),
                        1 => "deleted the session and its subagent".to_owned(),
                        count => format!("deleted the session and its {count} subagents"),
                    });
                    return;
                }
                SessionDeleteOutcome::Failed(error) => crate::errors::describe(&error),
            };
            self.delete_error.set(Some((session_id, message)));
        });
    }

    fn resync_runtime(self) {
        let Some(client) = self.client() else {
            return;
        };
        // Each rejected notification asks for one; the newest wins.
        let read = self.begin_read(|reads| &mut reads.runtime);
        spawn_local(async move {
            if let Ok(result) = client.runtime_snapshot().await
                && self.read_is_current(|reads| &mut reads.runtime, read)
            {
                self.runtime.update_value(|runtime| {
                    runtime.install_current(result.snapshot);
                });
                self.runtime_revision.update(|revision| *revision += 1);
            }
        });
    }

    /// The root agents of the preset in use, as `/agent` offers them.
    /// The daemon's `[agents] default`: the agent a new session starts with
    /// when nothing else chooses one.
    pub fn default_agent(self) -> cookie_agent_protocol::AgentId {
        self.with_runtime(|runtime| {
            cookie_agent_client_state::default_agent_id(
                runtime
                    .snapshot()
                    .and_then(|snapshot| snapshot.default_agent.as_ref()),
            )
        })
    }

    pub fn selectable_agents(self) -> Vec<AgentDescriptor> {
        let preset = self.preset.get();
        self.with_runtime(|runtime| {
            runtime
                .snapshot()
                .map(|snapshot| {
                    snapshot
                        .agents
                        .iter()
                        .filter(|agent| {
                            agent.runnable_as_root
                                && agent.mode != AgentMode::Internal
                                && agent.preset == preset
                        })
                        .cloned()
                        .collect()
                })
                .unwrap_or_default()
        })
    }

    /// Every preset the agents name.
    pub fn presets(self) -> Vec<String> {
        self.with_runtime(|runtime| {
            let mut presets = runtime
                .snapshot()
                .map(|snapshot| {
                    snapshot
                        .agents
                        .iter()
                        .filter_map(|agent| agent.preset.clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            presets.sort();
            presets.dedup();
            presets
        })
    }

    /// Every model the daemon offers.
    pub fn models(self) -> Vec<AvailableModelDescriptor> {
        self.with_runtime(|runtime| {
            runtime
                .snapshot()
                .map(|snapshot| snapshot.models.clone())
                .unwrap_or_default()
        })
    }

    /// The draft a fresh session starts from: the daemon's default agent
    /// (else the first), its first live model (else the first model), as
    /// the TUI picks.
    fn default_draft(self) -> Option<RunSelection> {
        let agents = self.selectable_agents();
        let default = self.default_agent();
        let agent = agents
            .iter()
            .find(|agent| agent.id == default)
            .or_else(|| agents.first())?;
        let models = self.models();
        let live = |selection: &ModelSelection| {
            models.iter().any(|model| {
                model.key == selection.model
                    && selection.variant.as_ref().is_none_or(|variant| {
                        model
                            .variants
                            .iter()
                            .any(|candidate| candidate.id == *variant)
                    })
            })
        };
        let model = cookie_agent_client_state::acp::acp_model(agent)
            .or_else(|| {
                agent
                    .resolved_fallback
                    .iter()
                    .find(|selection| live(selection))
                    .cloned()
            })
            .or_else(|| {
                models.first().map(|model| ModelSelection {
                    model: model.key.clone(),
                    variant: model.default_variant.clone(),
                })
            })?;
        Some(RunSelection {
            agent: agent.id.clone(),
            model,
            preset: agent.preset.clone(),
            acp_runtime: None,
        })
    }

    /// The draft follows the viewed session's selection while it is one
    /// this daemon can run.
    fn sync_draft(self) {
        let Some(session_id) = self.selected.get_untracked() else {
            return;
        };
        if self.new_session.get_untracked() {
            return;
        }
        let selection = self.store.with_value(|store| {
            store
                .sessions
                .get(&session_id)
                .and_then(|state| state.selection().cloned())
        });
        // A pick still on its way stays (UX review #7).
        let draft = self.draft.get_untracked();
        let shown = self
            .draft_publish
            .try_update_value(|publish| {
                draft_to_show(publish, draft.as_ref(), selection.as_ref()).cloned()
            })
            .flatten();
        if let Some(shown) = shown
            && draft.as_ref() != Some(&shown)
        {
            self.draft.set(Some(shown));
        }
    }

    /// Picks `agent` (and its preferred model) for the draft. An ACP agent
    /// runs its synthetic model; one that is unavailable is refused.
    pub fn pick_agent(self, agent: &AgentDescriptor) {
        let attached = untrack(|| self.agent_runtimes());
        if !cookie_agent_client_state::acp::pickable(agent, &attached, None) {
            self.status
                .set(cookie_agent_client_state::acp::unpickable_reason(
                    agent, &attached, None,
                ));
            return;
        }
        // With no attached runtime offering it, it runs where it can, which
        // the daemon attaches (`docs/site/specs/acp-several-runtimes.md`
        // section 3.7).
        let acp_runtime = matches!(
            cookie_agent_client_state::acp::placement(agent, &attached, None),
            Some(cookie_agent_client_state::acp::AcpPlacement::NeedsOneOf(_))
        )
        .then(|| cookie_agent_client_state::acp::default_runtime(agent, &attached))
        .flatten();
        let model = self
            .draft
            .get_untracked()
            .map(|draft| draft.model)
            .filter(|model| !cookie_agent_client_state::acp::is_acp_model(model))
            .or_else(|| self.default_draft().map(|draft| draft.model))
            .filter(|model| !cookie_agent_client_state::acp::is_acp_model(model));
        let Some(model) = cookie_agent_client_state::acp::acp_model(agent)
            .or_else(|| agent.resolved_fallback.first().cloned())
            .or(model)
        else {
            return;
        };
        self.set_draft(RunSelection {
            agent: agent.id.clone(),
            model,
            preset: agent.preset.clone(),
            acp_runtime,
        });
    }

    /// Picks `model` (and a variant of it) for the draft.
    pub fn pick_model(self, model: ModelSelection) {
        let Some(mut draft) = self.draft.get_untracked().or_else(|| self.default_draft()) else {
            return;
        };
        draft.model = model;
        self.set_draft(draft);
    }

    /// Picks the preset new sessions' agents come from.
    pub fn pick_preset(self, preset: Option<String>) {
        self.preset.set(preset);
        self.draft.set(self.default_draft());
    }

    /// Picks ACP agent `agent` to run on `runtime`, which the daemon
    /// attaches when the session does not
    /// (`docs/site/specs/acp-several-runtimes.md` section 3.7).
    pub fn pick_agent_on(self, agent: &AgentDescriptor, runtime: cookie_agent_protocol::RuntimeId) {
        self.pick_agent(agent);
        let Some(mut draft) = self.draft.get_untracked() else {
            return;
        };
        if draft.agent != agent.id {
            return;
        }
        draft.acp_runtime = Some(runtime);
        self.set_draft(draft);
    }

    fn set_draft(self, selection: RunSelection) {
        self.draft.set(Some(selection));
        if self.new_session.get_untracked() {
            return;
        }
        let Some(session_id) = self.selected.get_untracked() else {
            return;
        };
        // Shared once the pick settles; a later pick or another client's
        // supersedes it.
        let generation = self
            .draft_publish
            .try_update_value(DraftPublish::schedule)
            .unwrap_or_default();
        set_timeout(
            move || {
                if !self
                    .draft_publish
                    .with_value(|publish| publish.is_current(generation))
                {
                    return;
                }
                // Another session is in view: the pick is dropped.
                if self.selected.get_untracked() != Some(session_id) {
                    self.draft_publish
                        .update_value(|publish| publish.failed(generation));
                    return;
                }
                let (Some(client), Some(selection)) = (self.client(), self.draft.get_untracked())
                else {
                    self.draft_publish
                        .update_value(|publish| publish.failed(generation));
                    return;
                };
                self.draft_publish
                    .update_value(|publish| publish.sent(selection.clone()));
                spawn_local(async move {
                    match client
                        .select_model(SessionSelectModelParams {
                            session: session_id,
                            selection,
                        })
                        .await
                    {
                        // The session already had it: no upsert confirms it.
                        Ok(result) if !result.changed => {
                            self.draft_publish
                                .update_value(|publish| publish.failed(generation));
                            self.sync_draft();
                        }
                        // The upsert that moves the session's settings to it
                        // confirms it (`sync_draft`).
                        Ok(_) => {}
                        Err(error) => {
                            self.status.set(format!(
                                "model selection not shared with other clients: {}",
                                crate::errors::describe(&error)
                            ));
                            self.draft_publish
                                .update_value(|publish| publish.failed(generation));
                            self.sync_draft();
                        }
                    }
                });
            },
            DRAFT_PUBLISH_DELAY,
        );
    }

    /// Starts composing a new session: its runtime cards with only
    /// `global` selected, and the composer under them, whose first message
    /// creates the session. A project's defaults prefill the cards.
    /// Nothing else is remembered from an earlier draft: the composer
    /// brings back the text and files typed for a new session before.
    pub fn start_new_session(self) {
        if self.is_guest() {
            return;
        }
        self.selection.set(crate::cards::Selection::global_only());
        self.new_project.set(None);
        self.card_errors.set(HashMap::new());
        self.creating.set(false);
        self.draft_error.set(None);
        self.poll_runtimes();
        self.new_session.set(true);
        self.clear_unread_hold();
        self.opening_tree.set_value(None);
        self.selected.set(None);
        self.tree_root.set(None);
        self.live_metas.set(HashMap::new());
        self.tree.set(None);
        self.follow_composer_slot();
        self.draft_rules.set(Vec::new());
        self.draft_exposure.set(Default::default());
        self.draft_at_skills.set(false);
        self.draft_panel.set(None);
        // What runtimes offer is read again for each draft.
        self.runtime_groups.set(HashMap::new());
        self.draft_agent_options.set(Default::default());
        self.draft.set(self.default_draft());
        self.panel.set(None);
        self.sidebar_open.set(false);
        self.view.set(crate::layout::View::Chat);
    }

    /// Opens the session of the viewed tree the model knows by `handle`
    /// (`explore_1a2b3c4d`), as a message sent to it names it.
    pub fn open_session_by_handle(self, handle: &str) {
        fn find(tree: &cookie_agent_protocol::SessionTree, handle: &str) -> Option<SessionId> {
            if tree.session.short_id.as_deref() == Some(handle) {
                return Some(tree.session.session_id);
            }
            tree.children.iter().find_map(|child| find(child, handle))
        }
        let found = self
            .tree
            .with_untracked(|tree| tree.as_ref().and_then(|tree| find(tree, handle)));
        if let Some(session_id) = found {
            self.open_session(session_id);
        }
    }

    /// Opens `session_id`: an archived one on its Archived page, any other
    /// as `Self::open_live` does. A session the page knows nothing of
    /// (a link's, a notification's) is asked about first.
    pub fn open_session(self, session_id: SessionId) {
        self.archive_check
            .update_value(|check| *check = check.wrapping_add(1));
        match self.known_archived(session_id) {
            archive::Known::Archived => self.open_archived(session_id, None),
            archive::Known::Live => self.open_live(session_id),
            archive::Known::Unknown => self.open_unknown(session_id, false),
        }
    }

    /// Opens `session_id`, which is not archived: classifies who owns it,
    /// subscribes it, and reads its approvals and permission mode.
    fn open_live(self, session_id: SessionId) {
        if self.archived_page.with_untracked(Option::is_some) {
            self.archived_page.set(None);
        }
        let capture_unread = self.hold_opened_unread(session_id);
        // A pick held for the session left behind is not this one's.
        self.draft_publish.update_value(DraftPublish::release);
        self.new_session.set(false);
        self.selected.set(Some(session_id));
        self.follow_composer_slot();
        self.panel.set(None);
        self.sidebar_open.set(false);
        self.view.set(crate::layout::View::Chat);
        self.usage.set(None);
        self.user_menu.set(None);
        self.text_menu.set(None);
        // A settled subagent is only shown: the daemon takes it for the
        // first input sent to it.
        let resumes = self.resumes_on_open(session_id);
        let generation = if resumes {
            self.begin_ownership_classification(session_id)
        } else {
            self.next_ownership_generation()
        };
        let connection = self.connection.get_value();
        // A root still being asked for is recorded once the daemon
        // answers, rather than as the tree shown before.
        if let Some(root) = self.locate_tree(session_id, generation, capture_unread) {
            self.note_viewed(root);
        }
        let owned = self.owned(session_id);
        if let Some(subscribe) = self
            .subscriptions
            .try_update_value(|subscriptions| {
                subscriptions.subscribe(session_id, owned, SubscribeIntent::Open)
            })
            .flatten()
        {
            self.send_subscribe(subscribe);
        }
        self.sync_draft();
        self.refresh_approvals(session_id);
        self.load_permission_mode(session_id);
        self.refresh_cost(session_id);
        self.cache_touch(session_id);
        let Some(client) = self.client() else {
            // Opened between connections, as a notification's session is,
            // it shows what the browser kept of it, or loads behind the
            // skeleton once the redial subscribes it.
            if self
                .store
                .with_value(|store| !store.sessions.contains_key(&session_id))
            {
                self.opening.update(|opening| {
                    opening.insert(session_id);
                });
                spawn_local(async move {
                    self.seed_session(session_id).await;
                });
            }
            return;
        };
        if !resumes {
            return;
        }
        spawn_local(async move {
            let outcome = classify_session(&client, session_id).await;
            if self.is_current(connection) {
                self.apply_ownership_classification(session_id, generation, outcome);
            }
        });
    }

    /// Whether opening `session_id` resumes it
    /// ([`cookie_agent_client_state::ownership::resumes_on_open`]), as the
    /// page last heard of it.
    fn resumes_on_open(self, session_id: SessionId) -> bool {
        if let Some(resumes) = self.live_metas.with_untracked(|metas| {
            metas
                .get(&session_id)
                .map(|meta| resumes_on_open(Some(meta)))
        }) {
            return resumes;
        }
        self.tree.with_untracked(|tree| {
            resumes_on_open(
                tree.as_ref()
                    .and_then(|tree| crate::tree::find(tree, session_id)),
            )
        })
    }

    /// Takes in what the answer to input sent to `session_id` says of who
    /// owns it ([`cookie_agent_client_state::ownership::owned_after_send`]):
    /// a settled subagent shown as a snapshot goes live.
    pub(super) fn note_sent(self, session_id: SessionId, owned: Option<bool>) {
        match owned {
            Some(true) if !self.owned(session_id) => {
                self.owned.update_value(|owned| {
                    owned.insert(session_id);
                });
                if let Some(subscribe) = self
                    .subscriptions
                    .try_update_value(|subscriptions| {
                        subscriptions.subscribe(session_id, true, SubscribeIntent::Follow)
                    })
                    .flatten()
                {
                    self.send_subscribe(subscribe);
                }
            }
            Some(false) => self.classify_again(session_id),
            _ => {}
        }
    }

    /// Records the tree rooted at `root` as the most recently viewed: its
    /// sessions stay subscribed, and the tree this pushes out has its
    /// settled sessions released.
    pub(super) fn note_viewed(self, root: SessionId) {
        let released = self
            .subscriptions
            .try_update_value(|subscriptions| {
                subscriptions.note_viewed_tree(
                    root,
                    |session| self.root_of(session),
                    |session| self.is_settled(session),
                )
            })
            .unwrap_or_default();
        for session in released {
            self.release(session);
        }
    }

    /// Classifies `session_id`'s ownership on the current connection; once
    /// owned, its subscription becomes live
    /// ([`Self::apply_ownership_classification`]). The session keeps the
    /// input it took before the connection dropped while the daemon is
    /// asked: a composer disabled for that round trip loses the focus, and
    /// with it what the user types or the Enter they press meanwhile. Input
    /// sent before the answer is safe: the daemon takes the session for it,
    /// or refuses it and the message goes back to the draft.
    fn classify_again(self, session_id: SessionId) {
        let Some(client) = self.client() else {
            return;
        };
        let generation = self.track_ownership_classification(session_id);
        let connection = self.connection.get_value();
        spawn_local(async move {
            let outcome = classify_session(&client, session_id).await;
            if self.is_current(connection) {
                self.apply_ownership_classification(session_id, generation, outcome);
            }
        });
    }

    /// Starts classifying a session as it opens. Until the daemon answers,
    /// the session keeps what it was known to be: nothing for one never
    /// classified, so its composer takes input (sent input is safe, see
    /// [`Self::classify_again`]).
    fn begin_ownership_classification(self, session_id: SessionId) -> u64 {
        self.track_ownership_classification(session_id)
    }

    /// Asks the daemon again to resume `session_id`, whose resume failed:
    /// the failure leaves the composer while the daemon is asked.
    pub fn retry_resume(self, session_id: SessionId) {
        if self.read_only.with_untracked(|read_only| {
            matches!(read_only.get(&session_id), Some(ReadOnly::Failed(_)))
        }) {
            self.read_only.update(|read_only| {
                read_only.remove(&session_id);
            });
        }
        self.classify_again(session_id);
    }

    /// Makes the classification started now `session_id`'s current one: an
    /// earlier one's answer is dropped.
    fn track_ownership_classification(self, session_id: SessionId) -> u64 {
        let generation = self.next_ownership_generation();
        self.ownership_classifications
            .update_value(|classifications| {
                classifications.insert(session_id, generation);
            });
        generation
    }

    /// A number no classification or tree opening has used.
    fn next_ownership_generation(self) -> u64 {
        self.next_ownership_classification
            .update_value(|next| *next = next.wrapping_add(1));
        self.next_ownership_classification.get_value()
    }

    fn apply_ownership_classification(
        self,
        session_id: SessionId,
        generation: u64,
        outcome: SessionOwnershipOutcome,
    ) {
        let current = self
            .ownership_classifications
            .with_value(|classifications| classifications.get(&session_id) == Some(&generation));
        if !current {
            return;
        }
        self.ownership_classifications
            .update_value(|classifications| {
                classifications.remove(&session_id);
            });
        let mut read_only = None;
        let owned = match outcome {
            SessionOwnershipOutcome::Owned(session) => {
                self.sessions.maybe_update(|sessions| {
                    match sessions
                        .iter_mut()
                        .find(|existing| existing.session_id == session_id)
                    {
                        Some(existing) if *existing != *session => {
                            *existing = *session;
                            true
                        }
                        _ => false,
                    }
                });
                true
            }
            // The composer says it, offering a fork.
            SessionOwnershipOutcome::Foreign => {
                read_only = Some(ReadOnly::Foreign);
                false
            }
            // The composer says it, with a retry.
            SessionOwnershipOutcome::Failed(error) => {
                read_only = Some(ReadOnly::Failed(error));
                false
            }
        };
        self.owned.update_value(|owned_sessions| {
            if owned {
                owned_sessions.insert(session_id);
            } else {
                owned_sessions.remove(&session_id);
            }
        });
        self.read_only.update(|sessions| match read_only {
            Some(why) => {
                sessions.insert(session_id, why);
            }
            None => {
                sessions.remove(&session_id);
            }
        });
        // Owned now: subscribe, or upgrade a snapshot subscription made
        // before ownership to a live one.
        if let Some(subscribe) = self
            .subscriptions
            .try_update_value(|subscriptions| {
                subscriptions.subscribe(session_id, owned, SubscribeIntent::Follow)
            })
            .flatten()
        {
            self.send_subscribe(subscribe);
        }
    }

    fn send_subscribe(self, subscribe: Subscribe) {
        let Some(client) = self.client() else {
            return;
        };
        let Subscribe {
            session_id,
            attempt,
            from_scratch,
        } = subscribe;
        if self
            .store
            .with_value(|store| !store.sessions.contains_key(&session_id))
        {
            self.opening.update(|opening| {
                opening.insert(session_id);
            });
        }
        let connection = self.connection.get_value();
        // A session opens at its newest messages, behind a skeleton until
        // they arrive; older history loads as the user scrolls up.
        client.use_history(cookie_agent_protocol_transport::HistoryReading::Newest);
        spawn_local(async move {
            // A session the page holds nothing of yet reads on from what
            // the browser kept of it.
            if !from_scratch {
                self.seed_session(session_id).await;
            }
            let (cursor, cursor_timestamp) = if from_scratch {
                (None, None)
            } else {
                self.store.with_value(|store| {
                    store
                        .sessions
                        .get(&session_id)
                        .map_or((None, None), |state| {
                            (Some(state.last_seq), state.last_event_at)
                        })
                })
            };
            // From a cursor, the daemon answers the events after it if they
            // fit a window, and a tail if they do not.
            let subscribed = match cursor {
                Some(cursor) if cursor > 0 => {
                    client
                        .subscribe_events_resuming(session_id, cursor, cursor_timestamp, None)
                        .await
                }
                _ => {
                    client
                        .subscribe_events_at(session_id, cursor, cursor_timestamp)
                        .await
                }
            };
            // Archived while the page was away (or shown from the browser's
            // copy): the open session turns into its Archived page, and any
            // other is let go, as a `session.changed` would have done.
            if let Err(error) = &subscribed
                && error.error_code() == Some("session_archived")
            {
                if self.is_current(connection) {
                    let open = self.selected.get_untracked() == Some(session_id)
                        && !self.new_session.get_untracked();
                    if open && !self.shows_archived(session_id) {
                        self.open_archived(session_id, None);
                    } else {
                        self.let_go_archived(session_id);
                    }
                }
                return;
            }
            let outcome = match subscribed {
                Ok(()) => {
                    // Background calls are not in the event log: read them
                    // once subscribed; `background.changed` follows, and one
                    // that lands first is newer than this answer.
                    let mark = self
                        .store
                        .with_value(|store| store.background_mark(session_id));
                    if let Ok(listed) = client.list_background(session_id).await {
                        self.update_store(|store| {
                            store.install_background_listing(session_id, mark, listed.calls)
                        });
                    }
                    if client.subscription_is_live(session_id).await {
                        SubscriptionOutcome::Live
                    } else {
                        SubscriptionOutcome::Established
                    }
                }
                Err(ClientError::ReplayInProgress) => SubscriptionOutcome::ReplayInProgress,
                Err(error) => SubscriptionOutcome::Failed(crate::errors::describe(&error)),
            };
            if !self.is_current(connection) {
                return;
            }
            if let SubscriptionOutcome::Failed(error) = &outcome {
                self.opening.update(|opening| {
                    opening.remove(&session_id);
                });
                if self.selected.get_untracked() == Some(session_id) {
                    self.status.set(error.clone());
                }
            }
            let owned = self.owned(session_id);
            if let Some(next) = self
                .subscriptions
                .try_update_value(|subscriptions| {
                    subscriptions.finish(session_id, attempt, &outcome, owned)
                })
                .flatten()
            {
                self.send_subscribe(next);
            }
        });
    }

    /// Releases `session_id` once its tree is no longer recent, or it is a
    /// subagent of the open tree that is not open itself and waits on no
    /// background work, and the store may let it go ([`Self::is_settled`]).
    /// Returns whether it did. A settled subagent's projection shows nothing
    /// in its parent's transcript, and opening the tree afresh would not
    /// subscribe it: kept, every subagent a long-open tree ran would stay
    /// in memory.
    fn release_if_left(self, session_id: SessionId) -> bool {
        let subagent = self.selected.get_untracked() != Some(session_id)
            && self.tree.with_untracked(|tree| {
                tree.as_ref()
                    .and_then(|tree| crate::tree::find(tree, session_id))
                    .is_some_and(|meta| {
                        matches!(meta.origin, SessionOrigin::Delegated { .. })
                            && !cookie_agent_client_state::activity::session_waits_on_background_work(meta)
                    })
            });
        let released = (subagent || !self.is_recent(session_id))
            && self.is_settled(session_id)
            && self
                .subscriptions
                .try_update_value(|subscriptions| subscriptions.release(session_id))
                .unwrap_or(false);
        if released {
            self.release(session_id);
        }
        released
    }

    /// Drops the oldest runs of a session watched for long
    /// ([`StateStore::trim_history`]), unless the user is scrolled up in it,
    /// or left it so, or is selecting text.
    fn trim_watched(self, session_id: SessionId) {
        let scrolled = self
            .scroll_marks
            .with_value(|marks| marks.contains_key(&session_id));
        let selecting = self.selected.get_untracked() == Some(session_id)
            && web_sys::window()
                .and_then(|window| window.get_selection().ok().flatten())
                .is_some_and(|selection| !selection.is_collapsed());
        if !scrolled && !selecting {
            self.update_store(|store| store.trim_history(session_id));
        }
    }

    /// Ends the live tail of a session whose subscription was released,
    /// and drops its projection: nothing shows it, and opening it again
    /// replays it from the start. A projection the store keeps (a replay
    /// staged, a run or input still owed to its view) keeps its tail: the
    /// events it waits for still come.
    fn release(self, session_id: SessionId) {
        let refused = self
            .store
            .try_update_value(|store| {
                !store.evict_session(session_id) && !store.can_evict(session_id)
            })
            .unwrap_or(true);
        if refused {
            return;
        }
        self.cache_release(session_id);
        if let Some(client) = self.client() {
            spawn_local(async move {
                let _ = client.unsubscribe_events(session_id).await;
            });
        }
    }

    /// The protocol client gave up recovering `session_id` (every
    /// subscription when `None`): the next open subscribes it afresh, and
    /// the viewed one is tried again once the connection had time to
    /// settle.
    fn note_recovery_failed(self, session_id: Option<SessionId>) {
        let selected = self.selected.get_untracked();
        let Some(retry) = self
            .subscriptions
            .try_update_value(|subscriptions| subscriptions.recovery_failed(session_id, selected))
            .flatten()
        else {
            return;
        };
        set_timeout(
            move || {
                let owned = self.owned(retry);
                let selected = self.selected.get_untracked();
                let subscribe = self
                    .subscriptions
                    .try_update_value(|subscriptions| subscriptions.retry(retry, selected, owned))
                    .flatten();
                if let Some(subscribe) = subscribe {
                    self.send_subscribe(subscribe);
                }
            },
            SUBSCRIPTION_RETRY_DELAY,
        );
    }

    /// Whether `session_id` keeps its subscription once it settles: it is
    /// the viewed session, or its tree was viewed recently. The recent set
    /// holds roots, so a subagent counts by its root's.
    fn is_recent(self, session_id: SessionId) -> bool {
        let root = self.root_of(session_id);
        self.selected.get_untracked() == Some(session_id)
            || self
                .subscriptions
                .with_value(|subscriptions| subscriptions.is_recent_tree(root))
    }

    /// Whether the store would let `session_id` go: nothing in it is still
    /// owed to its view (no run, no pending or queued input) and no replay
    /// of it is staged.
    fn is_settled(self, session_id: SessionId) -> bool {
        self.store.with_value(|store| store.can_evict(session_id))
    }

    /// Whether this connection is a guest's.
    pub fn is_guest(self) -> bool {
        self.guest.with(Option::is_some)
    }

    /// What the daemon keeps that some commands need, tracked.
    pub fn keeps(self) -> crate::commands::Keeps {
        crate::commands::Keeps {
            crons: self.has_crons.get(),
            webhooks: self.has_webhooks.get(),
            forwards: self.has_forwards.get(),
            files: self.has_files.get(),
        }
    }

    /// [`Self::keeps`], untracked.
    pub fn keeps_untracked(self) -> crate::commands::Keeps {
        crate::commands::Keeps {
            crons: self.has_crons.get_untracked(),
            webhooks: self.has_webhooks.get_untracked(),
            forwards: self.has_forwards.get_untracked(),
            files: self.has_files.get_untracked(),
        }
    }

    /// Whether what changes the viewed session's setup is offered: its
    /// permissions, runtimes, tools, and options are the owner's. Acting in
    /// the session is [`Self::writable`].
    pub fn configurable(self) -> bool {
        !self.is_guest() && self.writable()
    }

    /// Whether the composer may submit to the viewed session.
    /// Why the viewed session takes no input, for the status line.
    pub fn input_refused(self) -> &'static str {
        self.selected
            .get_untracked()
            .and_then(|session_id| {
                self.read_only
                    .with_untracked(|read_only| read_only.get(&session_id).cloned())
            })
            .map_or("You can view this session but not send to it.", |why| {
                why.input_refused()
            })
    }

    pub fn writable(self) -> bool {
        if let Some(allowed) = self.guest.with(|guest| {
            guest
                .as_ref()
                .map(|guest| guest.can_send && self.selected.get() == Some(guest.session))
        }) && !allowed
        {
            return false;
        }
        self.new_session.get()
            || self.selected.get().is_some_and(|session_id| {
                !self
                    .read_only
                    .with(|read_only| read_only.contains_key(&session_id))
            })
    }

    /// Submits the composer's text: to the viewed session (steering or
    /// queueing behind a running run), or creating the new session first.
    /// Text that starts with `/` is a message too: commands are in the
    /// session's ⋮ menu.
    pub fn submit(self, delivery: InputDelivery) {
        let text = self.composer.get_untracked();
        let files = self.attachments.get_untracked();
        let uploading = untrack(|| self.draft_uploads());
        if uploading > 0 {
            self.status.set(attachments::waiting_for_uploads(uploading));
            return;
        }
        if text.trim().is_empty() && files.is_empty() {
            return;
        }
        if !self.writable() {
            self.status.set(self.input_refused().into());
            return;
        }
        if let Some(refusal) = self.selected.get_untracked().and_then(|session_id| {
            self.with_store(|store| {
                store
                    .sessions
                    .get(&session_id)
                    .and_then(|state| state.acp.refusal())
            })
        }) {
            self.status.set(refusal);
            return;
        }
        if self.new_session.get_untracked() && !self.may_create() {
            return;
        }
        let Some(content) = (ComposerInput {
            text: text.clone(),
            files: files.clone(),
        })
        .content() else {
            return;
        };
        self.composer.set(String::new());
        self.attachments.set(Vec::new());
        self.send_content(content, delivery, text, files);
    }

    /// Sends `content` to the viewed session, or creates the new session
    /// with it. On failure `text` and `files` go back to an empty composer.
    pub fn send_content(
        self,
        content: cookie_agent_protocol::UserContent,
        delivery: InputDelivery,
        text: String,
        files: Vec<cookie_agent_protocol::ArtifactRef>,
    ) {
        let new_session = self.new_session.get_untracked();
        let slot = if new_session {
            Some(ComposerSlot::NewSession)
        } else {
            self.selected.get_untracked().map(ComposerSlot::Session)
        };
        let Some(slot) = slot else {
            self.return_to_draft(ComposerSlot::NewSession, text, files);
            self.status.set("no session to send the message to".into());
            return;
        };
        // A guest's run uses the session's selection: it is the owner's to
        // change.
        let selection = self.draft.get_untracked();
        let run_selection = selection.clone().filter(|_| !self.is_guest());
        // A message to a session shows at once as a pending bubble and goes
        // out from the outbox, which keeps it, with its key, until the
        // session records it: offline, it waits for the connection.
        if let ComposerSlot::Session(session_id) = slot {
            let key = client_run_id();
            self.update_store(|store| {
                store.outbox.push(Message {
                    key: key.clone(),
                    session: Some(session_id),
                    content,
                    input: ComposerInput { text, files },
                    mode: delivery,
                    selection: run_selection,
                    reset_fallback: false,
                });
            });
            self.sent.notify();
            self.deliver(key);
            return;
        }
        // With no connection (the daemon restarting, say) a new session's
        // message stays: back in its draft, with why, never dropped.
        let Some(client) = self.client() else {
            self.return_to_draft(slot, text, files);
            self.status.set(
                cookie_agent_client_state::send::Unsent::NotConnected.describe(|_| String::new()),
            );
            return;
        };
        if new_session && !self.may_create() {
            self.return_to_draft(ComposerSlot::NewSession, text, files);
            return;
        }
        self.sent.notify();
        spawn_local(async move {
            let mut content = content;
            let mut files = files;
            let session_id = if new_session {
                self.creating.set(true);
                self.draft_error.set(None);
                self.card_errors.set(HashMap::new());
                let created = self.create_session(&client, selection.clone()).await;
                self.creating.set(false);
                let session_id = match created {
                    Ok(session_id) => session_id,
                    Err(refusal) => {
                        self.refuse_draft(refusal, text, files);
                        return;
                    }
                };
                // The draft's files go into the session now, and the
                // message names them by their own references.
                if self.holds_draft_files(&files) {
                    match self.upload_draft_files(&client, session_id, files).await {
                        Ok(uploaded) => {
                            files = uploaded;
                            let rebuilt = ComposerInput {
                                text: text.clone(),
                                files: files.clone(),
                            }
                            .content();
                            match rebuilt {
                                Some(rebuilt) => content = rebuilt,
                                // Its files all cancelled, with no text:
                                // nothing is left to send.
                                None => return,
                            }
                        }
                        Err(uploaded) => {
                            // As a failed submit: the message goes back to
                            // the session's draft.
                            self.return_to_draft(ComposerSlot::Session(session_id), text, uploaded);
                            return;
                        }
                    }
                }
                session_id
            } else {
                let ComposerSlot::Session(session_id) = slot else {
                    unreachable!("an existing session's slot names it");
                };
                session_id
            };
            let key = client_run_id();
            self.update_store(|store| {
                store.outbox.push(Message {
                    key: key.clone(),
                    session: Some(session_id),
                    content,
                    input: ComposerInput { text, files },
                    mode: delivery,
                    selection: run_selection,
                    reset_fallback: false,
                });
            });
            self.deliver(key);
        });
    }

    /// Whether the first message may create the new session now: not while
    /// it is being created, nor while a selected card cannot be used, which
    /// the composer's notice then says.
    fn may_create(self) -> bool {
        if self.creating.get_untracked() {
            self.status.set("the new session is being created…".into());
            return false;
        }
        let cards = untrack(|| self.cards());
        match self
            .selection
            .with_untracked(|selection| selection.blocker(&cards))
        {
            Some(blocker) => {
                self.status.set(blocker.clone());
                self.draft_error.set(Some(blocker));
                false
            }
            None => true,
        }
    }

    /// The daemon did not create the new session: the draft stays as it
    /// was, the message goes back into the composer, and the error shows on
    /// the card of the runtime it names, else beside the composer.
    fn refuse_draft(
        self,
        refusal: DraftRefusal,
        text: String,
        files: Vec<cookie_agent_protocol::ArtifactRef>,
    ) {
        self.return_to_draft(ComposerSlot::NewSession, text, files);
        // The page left the draft meanwhile: the message waits in it, and
        // the status line says why.
        if !self.new_session.get_untracked() {
            self.status.set(format!(
                "the new session was not created: {}",
                refusal.message
            ));
            return;
        }
        let card = crate::cards::failing_request(&refusal.message, &refusal.requests);
        match card {
            Some((key, index)) => {
                let label = untrack(|| self.cards())
                    .into_iter()
                    .find(|card| card.key() == key)
                    .map_or_else(|| key.clone(), |card| card.label());
                let notice =
                    format!("No session was created: {label} did not start; see its card.");
                self.status.set(notice.clone());
                self.draft_error.set(Some(notice));
                self.card_errors
                    .set(HashMap::from([((key.clone(), index), refusal.line)]));
                crate::browser::reveal(&format!("#new-session [data-card=\"{key}\"]"));
            }
            None => {
                self.status.set(format!(
                    "the new session was not created: {}",
                    refusal.message
                ));
                self.draft_error.set(Some(refusal.message));
            }
        }
    }

    /// What the new session is created with: whether it attaches `global`,
    /// and its runtimes, each with the card field it came from; `None` for
    /// a draft still on its project's defaults, which the daemon attaches.
    fn draft_requests(self) -> (bool, Option<Vec<crate::cards::KeyedRequest>>) {
        let selection = self.selection.get_untracked();
        if let Some(defaults) = untrack(|| self.draft_project_defaults())
            && selection
                == crate::cards::Selection::of_project(&defaults, &untrack(|| self.homes()))
        {
            return (true, None);
        }
        let (global, requests) = selection.keyed_requests(&untrack(|| self.cards()));
        (global, Some(requests))
    }

    async fn create_session(
        self,
        client: &Client,
        selection: Option<RunSelection>,
    ) -> Result<SessionId, DraftRefusal> {
        let refused = |message: String| DraftRefusal {
            line: message.clone(),
            message,
            requests: Vec::new(),
        };
        let selection = selection
            .or_else(|| self.default_draft())
            .ok_or_else(|| refused("no agent and model to start a session with".into()))?;
        // The selected cards, in card order, at the workspaces as typed: the
        // daemon starts every runtime that is not running and resolves each
        // workspace, or creates nothing. A draft still on its project's
        // defaults leaves them to the daemon.
        let project = self
            .new_project
            .get_untracked()
            .filter(|_| self.has_projects.get_untracked());
        let (global, keyed) = self.draft_requests();
        let runtimes = keyed.as_ref().map(|keyed| {
            keyed
                .iter()
                .map(|(_, _, request)| request.clone())
                .collect::<Vec<_>>()
        });
        let created = client
            .create_session(SessionCreateParams {
                permission_mode: self.new_session_mode.get_untracked(),
                permission_rules: self.draft_rules.get_untracked(),
                runtimes,
                global,
                project,
                agent_options: self
                    .draft_agent_options
                    .with_untracked(|draft| draft.for_agent(&selection.agent).to_vec()),
                exposure: self.draft_exposure_to_send(),
                ..SessionCreateParams::new(selection)
            })
            .await
            .map_err(|error| DraftRefusal {
                line: crate::errors::describe(&error),
                message: crate::errors::describe_full(&error),
                requests: keyed.unwrap_or_default(),
            })?;
        // This browser suggests the workspaces it opened next time.
        for attachment in &created.runtimes {
            if let Some(workspace) = &attachment.workspace {
                let key = crate::cards::recent_key(attachment.runtime_id.as_str());
                let recent = crate::cards::recent_from_storage(browser::load(&key).as_deref());
                if let Ok(stored) =
                    serde_json::to_string(&crate::cards::remember(&recent, workspace))
                {
                    browser::store(&key, &stored);
                }
            }
        }
        let session_id = created.session.session_id;
        if created.session.project.is_some() {
            self.refresh_projects();
        }
        self.owned.update_value(|owned| {
            owned.insert(session_id);
        });
        self.note_metas([&created.session]);
        self.sessions.update(|sessions| {
            if !sessions
                .iter()
                .any(|session| session.session_id == session_id)
            {
                sessions.push(created.session.clone());
            }
        });
        let mode = self
            .new_session_mode
            .get_untracked()
            .unwrap_or_else(|| self.default_permission_mode.get_untracked());
        self.permission_modes.update(|modes| {
            modes.insert(session_id, mode);
        });
        self.new_session_mode.set(None);
        self.draft_rules.set(Vec::new());
        self.draft_exposure.set(Default::default());
        self.draft_agent_options.set(Default::default());
        self.draft_error.set(None);
        self.card_errors.set(HashMap::new());
        self.new_session.set(false);
        self.selected.set(Some(session_id));
        self.composer_follows_created(session_id);
        self.reroot_tree(session_id);
        self.note_viewed(session_id);
        let subscribe = self
            .subscriptions
            .try_update_value(|subscriptions| {
                subscriptions.subscribe(session_id, true, SubscribeIntent::Follow)
            })
            .flatten();
        if let Some(subscribe) = subscribe {
            self.send_subscribe(subscribe);
        }
        Ok(session_id)
    }

    /// Unsent input a run end left without a destination comes back into
    /// the composer of the client that wrote it.
    fn restore_voided_inputs(self) {
        let Some(session_id) = self.selected.get_untracked() else {
            return;
        };
        let own = self.client().and_then(|client| client.origin());
        let inputs = self
            .store
            .try_update_value(|store| store.take_voided_inputs(session_id, own.as_ref()))
            .unwrap_or_default();
        if inputs.is_empty() {
            return;
        }
        // Each input goes ahead of the current draft. Keep queue order.
        for input in inputs.into_iter().rev() {
            self.return_to_draft(ComposerSlot::Session(session_id), input.text, input.files);
        }
        self.status
            .set("unsent message restored to the composer".into());
    }

    /// The viewed session's metadata as the daemon last announced it: a
    /// root's from the session list, a subagent's from `sessions.changed`,
    /// else from the tree as last read.
    fn viewed_meta<T>(self, read: impl Fn(&SessionMeta) -> T) -> Option<T> {
        let session_id = self.selected.get()?;
        if let Some(value) = self.sessions.with(|sessions| {
            sessions
                .iter()
                .find(|session| session.session_id == session_id)
                .map(&read)
        }) {
            return Some(value);
        }
        if let Some(value) = self
            .live_metas
            .with(|metas| metas.get(&session_id).map(&read))
        {
            return Some(value);
        }
        self.tree.with(|tree| {
            tree.as_ref()
                .and_then(|tree| crate::tree::find(tree, session_id))
                .map(&read)
        })
    }

    /// Keeps `session`'s announced metadata while it is a subagent of the
    /// viewed tree (rooted at `root`), forgetting other trees' subagents.
    fn note_live_meta(self, root: SessionId, session: &SessionMeta) {
        if self.tree_root.get_untracked() != Some(root) {
            return;
        }
        self.live_metas.update(|metas| {
            metas.retain(|_, meta| {
                matches!(
                    meta.origin,
                    SessionOrigin::Delegated { root_session_id, .. } if root_session_id == root
                )
            });
            metas.insert(session.session_id, session.clone());
        });
    }

    /// The viewed session's queue box (`docs/site/specs/restart-recovery.md`
    /// section 5): everything that waits for its model, in the order the
    /// model gets it, from its `SessionMeta::queue`.
    pub fn queue(self) -> Vec<QueueRow> {
        let own = self.client().as_ref().and_then(Client::origin);
        self.viewed_meta(|meta| queue_rows(&meta.queue, own.as_ref()))
            .unwrap_or_default()
    }

    /// Takes back this client's newest pending or queued input.
    pub fn recall_newest(self) {
        match newest_own_take_back(&self.queue()) {
            Some(seq) => self.recall(seq),
            None => self
                .status
                .set("no pending message of yours to recall".into()),
        }
    }

    /// Opens waiting producer message `message` whole
    /// (`session.queue.read`), titled `title` until it is read.
    pub fn open_queue_item(
        self,
        message: cookie_agent_protocol::ProducerMessageId,
        kind: cookie_agent_protocol::QueueItemKind,
        title: String,
    ) {
        let (Some(client), Some(session)) = (self.client(), self.selected.get_untracked()) else {
            return;
        };
        self.queue_item.set(Some(OpenQueueItem {
            session,
            message,
            kind,
            title,
            body: QueueItemBody::Loading,
        }));
        self.panel.set(Some(Panel::QueueItem));
        spawn_local(async move {
            let read = client
                .read_queue_item(cookie_agent_protocol::SessionQueueReadParams { session, message })
                .await;
            self.queue_item.update(|open| {
                // The sheet moved on to another message meanwhile.
                let Some(open) = open
                    .as_mut()
                    .filter(|open| open.session == session && open.message == message)
                else {
                    return;
                };
                open.body = match read {
                    Ok(cookie_agent_protocol::SessionQueueReadResult::Read { title, content }) => {
                        if !title.is_empty() {
                            open.title = title;
                        }
                        QueueItemBody::Read(cookie_agent_client_state::user_content_text(&content))
                    }
                    Ok(_) => QueueItemBody::Gone,
                    Err(error) => QueueItemBody::Failed(crate::errors::describe(&error)),
                };
            });
        });
    }

    /// Dismisses waiting message `message`, the restart notice
    /// (`session.queue.dismiss`): the next run goes without it.
    pub fn dismiss_queue_item(self, message: cookie_agent_protocol::ProducerMessageId) {
        let (Some(client), Some(session)) = (self.client(), self.selected.get_untracked()) else {
            return;
        };
        spawn_local(async move {
            match client
                .dismiss_queue_item(cookie_agent_protocol::SessionQueueDismissParams {
                    session,
                    message,
                })
                .await
            {
                Ok(_) => {
                    if self.queue_item.with_untracked(|open| {
                        open.as_ref().is_some_and(|open| open.message == message)
                    }) && self.panel.get_untracked() == Some(Panel::QueueItem)
                    {
                        self.panel.set(None);
                    }
                }
                Err(error) => self.status.set(crate::errors::describe(&error)),
            }
        });
    }

    /// Takes back the pending or queued input `seq` into this client's
    /// composer (`session.recall_input`): this client's, or another's where
    /// the daemon allows it.
    pub fn recall(self, seq: u64) {
        let (Some(client), Some(session_id)) = (self.client(), self.selected.get_untracked())
        else {
            return;
        };
        spawn_local(async move {
            match client
                .recall_input(SessionRecallInputParams {
                    session: session_id,
                    seq,
                })
                .await
            {
                Ok(SessionRecallInputResult::Recalled { content }) => {
                    let ComposerInput { text, files } = ComposerInput::of(&content);
                    self.return_to_draft(ComposerSlot::Session(session_id), text, files);
                }
                Ok(SessionRecallInputResult::Gone) => {
                    self.status.set("that message is no longer pending".into());
                }
                Err(error) => self.status.set(crate::errors::describe(&error)),
            }
        });
    }

    /// Sends the user's queued message `seq` now: takes it back, and sends
    /// it again as a steer, which goes in at the running run's next step.
    pub fn send_now(self, seq: u64) {
        let (Some(client), Some(session_id)) = (self.client(), self.selected.get_untracked())
        else {
            return;
        };
        spawn_local(async move {
            match client
                .recall_input(SessionRecallInputParams {
                    session: session_id,
                    seq,
                })
                .await
            {
                Ok(SessionRecallInputResult::Recalled { content }) => {
                    if self.selected.get_untracked() != Some(session_id) {
                        // Another session is in view: the message goes back
                        // to this one's draft rather than to the wrong one.
                        let ComposerInput { text, files } = ComposerInput::of(&content);
                        self.return_to_draft(ComposerSlot::Session(session_id), text, files);
                        return;
                    }
                    let ComposerInput { text, files } = ComposerInput::of(&content);
                    self.send_content(content, InputDelivery::Steer, text, files);
                }
                Ok(SessionRecallInputResult::Gone) => {
                    self.status.set("that message is no longer waiting".into());
                }
                Err(error) => self.status.set(crate::errors::describe(&error)),
            }
        });
    }

    /// Whether the viewed session compacts its context now.
    pub fn selected_compacting(self) -> bool {
        self.selected.get().is_some_and(|session_id| {
            self.with_store(|store| {
                store
                    .sessions
                    .get(&session_id)
                    .is_some_and(cookie_agent_client_state::SessionState::is_compacting)
            })
        })
    }

    /// The viewed session's running run.
    pub fn active_run(self) -> Option<cookie_agent_protocol::RunId> {
        let session_id = self.selected.get()?;
        self.with_store(|store| store.sessions.get(&session_id)?.active_run)
    }

    /// Opens or closes `key` (a tool call, or a row's block key) in the
    /// viewed session's transcript.
    pub fn toggle_expanded(self, key: String) {
        let Some(session_id) = self.selected.get_untracked() else {
            return;
        };
        self.expanded.update(|expanded| {
            expanded.entry(session_id).or_default().toggle(&key);
        });
    }

    /// Whether the viewed session has a run or a compaction to stop, as
    /// the composer's Stop and Escape do.
    pub fn stoppable(self) -> bool {
        self.viewed.with(|viewed| viewed.stoppable)
    }

    /// Whether the viewed session runs an ACP agent that cannot take a
    /// message into its running turn: a steered message waits for its next
    /// turn, so the Steer button reads as queueing.
    pub fn unsteerable(self) -> bool {
        let Some(session_id) = self.selected.get() else {
            return false;
        };
        self.with_store(|store| {
            store.sessions.get(&session_id).is_some_and(|state| {
                state.acp.steers_into_turn(state.run_agent.as_ref()) == Some(false)
            })
        })
    }

    /// Cancels the viewed session's running run (`run.cancel`).
    /// Why the viewed session is held, while it is
    /// (`docs/site/specs/held-sessions.md`); what waits shows in the queue
    /// box below it.
    pub fn held_reason(
        self,
    ) -> Option<cookie_agent_protocol::Open<cookie_agent_protocol::HeldReason>> {
        let session_id = self.selected.get()?;
        // Its agent being gone is in its listing, not its log.
        let listed = self.viewed_meta(Clone::clone);
        self.with_store(|store| {
            cookie_agent_client_state::held::banner_reason(
                store.sessions.get(&session_id)?.held.as_ref(),
                listed.as_ref(),
            )
            .cloned()
        })
    }

    /// Whether the viewed session is a subagent.
    fn viewing_subagent(self) -> bool {
        self.viewed_meta(|meta| !matches!(meta.origin, SessionOrigin::Root))
            .unwrap_or(false)
    }

    /// The held banner's line ([`Self::held_reason`]).
    pub fn held_line(self) -> Option<String> {
        let reason = self.held_reason()?;
        Some(cookie_agent_client_state::queue_box::held_banner(
            &reason,
            self.viewing_subagent(),
        ))
    }

    /// Whether the viewed session is held because its agent is gone, which
    /// no Resume clears (`docs/site/specs/session-setup.md` section 7).
    pub fn agent_missing(self) -> bool {
        self.held_reason()
            .is_some_and(|reason| cookie_agent_client_state::held::missing_agent(&reason).is_some())
    }

    /// Whether the viewed root waits for another agent: its banner opens the
    /// agent picker. A subagent's agent can only come back.
    pub fn picks_agent(self) -> bool {
        self.agent_missing() && !self.viewing_subagent()
    }

    /// Resume: sends the draft, if any, which clears the hold as any message
    /// does, else clears it (`session.held.resume`) so what waits runs.
    pub fn resume_held(self) {
        let has_input = self.composer.with_untracked(|text| !text.trim().is_empty())
            || !self.attachments.with_untracked(Vec::is_empty);
        if has_input {
            self.submit(InputDelivery::Steer);
            return;
        }
        let (Some(client), Some(session_id)) = (self.client(), self.selected.get_untracked())
        else {
            return;
        };
        spawn_local(async move {
            match client
                .resume_held_session(cookie_agent_protocol::SessionHeldResumeParams {
                    session: session_id,
                })
                .await
            {
                Ok(result) if !result.resumed => {
                    self.status.set("the session was not held".into());
                }
                Ok(_) => {}
                Err(error) => self.status.set(crate::errors::describe(&error)),
            }
        });
    }

    pub fn cancel(self) {
        let (Some(client), Some(run_id)) = (self.client(), self.active_run()) else {
            if self.compacting() {
                self.cancel_compaction();
            } else {
                self.status.set("nothing is running".into());
            }
            return;
        };
        spawn_local(async move {
            match client.cancel_run(RunCancelParams { run_id }).await {
                Ok(_) => {}
                Err(error) => self.status.set(crate::errors::describe(&error)),
            }
        });
    }

    /// Reads the escalated approvals of `session_id`'s tree, which the
    /// daemon lists by the tree's root.
    pub fn refresh_approvals(self, session_id: SessionId) {
        let Some(client) = self.client() else {
            return;
        };
        let root_session_id = self.root_of(session_id);
        let read = self.begin_read(|reads| reads.approvals.entry(root_session_id).or_default());
        spawn_local(async move {
            let result = client
                .list_approvals(ApprovalListParams {
                    session: root_session_id,
                    status: Some(ApprovalStatus::Escalated),
                })
                .await;
            if !self.read_is_current(
                |reads| reads.approvals.entry(root_session_id).or_default(),
                read,
            ) {
                return;
            }
            match result {
                Ok(result) => {
                    // The tree's sessions as shown: an approval answered
                    // elsewhere leaves a subagent's list too.
                    let mut tree_sessions = vec![root_session_id];
                    if self.tree_root.get_untracked() == Some(root_session_id) {
                        self.tree.with_untracked(|tree| {
                            if let Some(tree) = tree {
                                crate::tree::collect_session_ids(tree, &mut tree_sessions);
                            }
                        });
                    }
                    tree_sessions.sort_unstable();
                    tree_sessions.dedup();
                    self.update_store(|store| store.apply_approval_list(&tree_sessions, result));
                }
                Err(error) => self.status.set(format!(
                    "approval list refresh failed: {}",
                    crate::errors::describe(&error)
                )),
            }
        });
    }

    /// The viewed session and the sessions below it in the shown tree:
    /// whose approvals and questions the page shows, so a subagent's reach
    /// the session that started it.
    fn shown_subtree(self) -> Vec<SessionId> {
        let Some(session_id) = self.selected.get() else {
            return Vec::new();
        };
        self.tree
            .with(|tree| cookie_agent_client_state::tree::subtree(tree.as_ref(), session_id))
    }

    /// The label of the subagent `session_id` names when it is not the
    /// viewed session but one below it: whose approval or question the
    /// viewed session shows.
    pub fn shown_subagent(
        self,
        session_id: SessionId,
    ) -> Option<(String, Option<crate::icons::Icon>)> {
        if self.selected.get() == Some(session_id) {
            return None;
        }
        self.tree.with(|tree| {
            crate::tree::find(tree.as_ref()?, session_id).map(|session| {
                (
                    crate::tree::subagent_label(session),
                    crate::brands::session_agent(&session.creation_selection.model),
                )
            })
        })
    }

    /// The approvals waiting for an answer in the viewed session and its
    /// subagents.
    pub fn approvals(self) -> Vec<cookie_agent_client_state::ApprovalState> {
        let sessions = self.shown_subtree();
        self.with_store(|store| store.waiting_approvals(&sessions))
    }

    /// The agents' questions waiting in the viewed session and its
    /// subagents, each session's oldest first.
    pub fn questions(self) -> Vec<cookie_agent_client_state::elicitation::QuestionState> {
        let sessions = self.shown_subtree();
        self.with_store(|store| store.waiting_questions(&sessions))
    }

    /// Answers `question` with `action` (and an accepted form's
    /// `content`). `failed` gets what to show beside the question when
    /// the daemon refused the answer and the question still waits, `None`
    /// once it was answered or no longer waits; `elicitation_resolved`
    /// then takes it off the page.
    pub fn answer_question(
        self,
        question: &cookie_agent_client_state::elicitation::QuestionState,
        action: cookie_agent_protocol::ElicitationAction,
        content: Option<cookie_agent_protocol::ElicitationContent>,
        failed: impl Fn(Option<String>) + 'static,
    ) {
        let Some(client) = self.client() else {
            failed(Some("not connected to the daemon".into()));
            return;
        };
        let params = cookie_agent_protocol::ElicitationRespondParams {
            session: question.session_id,
            elicitation_id: question.request.elicitation_id,
            action,
            content,
        };
        spawn_local(async move {
            match client.respond_elicitation(params).await {
                Ok(_) => failed(None),
                Err(error) if error.error_code() == Some("elicitation_not_pending") => {
                    self.status.set("the question no longer waits".into());
                    failed(None);
                }
                Err(error) => failed(Some(crate::errors::ErrorText::of(&error).line())),
            }
        });
    }

    /// Answers an approval at the revision and fingerprint it was shown at:
    /// with an ACP agent's option, `agent_option`, when it offers its own,
    /// with a note for the agent when it rejects, or with a session rule
    /// saved atomically with an approve-once decision. `button` names the
    /// answer the card shows as on its way until the approval resolves.
    #[allow(clippy::too_many_arguments)]
    pub fn respond(
        self,
        approval: cookie_agent_client_state::ApprovalState,
        decision: ApprovalUserDecision,
        agent_option: Option<String>,
        note: Option<String>,
        session_rule: Option<PermissionRuleKey>,
        button: &str,
    ) {
        let feedback = note
            .filter(|_| decision == ApprovalUserDecision::Reject)
            .map(|note| note.trim().to_owned())
            .filter(|note| !note.is_empty())
            .map(|note| cookie_agent_protocol::ApprovalFeedback {
                message: cookie_agent_protocol::diagnostics::headline(&note),
            });
        let key = approval_key(&approval);
        let request = ApprovalRespondParams {
            session: approval.session_id,
            approval_id: approval.approval_id,
            request_revision: approval.request_revision,
            operation_fingerprint: approval.operation_fingerprint,
            client_response_id: ClientResponseId::new(uuid::Uuid::now_v7().to_string())
                .expect("a uuid is a client response id"),
            decision,
            feedback,
            agent_option,
            session_rule,
        };
        self.send_answer(
            key,
            ApprovalAnswer {
                button: button.to_owned(),
                failed: None,
                request,
            },
        );
    }

    /// Sends a failed answer again, with its response ID, so the daemon
    /// takes it once even if the first one reached it after all.
    pub fn retry_answer(self, key: ApprovalKey) {
        if let Some(answer) = self
            .answering
            .with_untracked(|answering| answering.get(&key).cloned())
        {
            self.send_answer(
                key,
                ApprovalAnswer {
                    failed: None,
                    ..answer
                },
            );
        }
    }

    fn send_answer(self, key: ApprovalKey, answer: ApprovalAnswer) {
        let request = answer.request.clone();
        // Answers to approvals that left the page are done with.
        let shown: HashSet<ApprovalKey> = self.approvals().iter().map(approval_key).collect();
        self.answering.update(|answering| {
            answering.retain(|key, _| shown.contains(key));
            answering.insert(key, answer);
        });
        let failed = move |error: String| {
            self.answering.update(|answering| {
                if let Some(answer) = answering.get_mut(&key) {
                    answer.failed = Some(error);
                }
            });
        };
        let Some(client) = self.client() else {
            failed("not connected to the daemon".into());
            return;
        };
        spawn_local(async move {
            let answer = std::pin::pin!(client.respond_approval(request));
            let timeout = gloo_timers::future::sleep(APPROVAL_ANSWER_TIMEOUT);
            match futures_util::future::select(answer, timeout).await {
                // The approval leaves the page once the daemon resolved
                // it; the card stays busy until then.
                futures_util::future::Either::Left((Ok(_), _)) => {}
                futures_util::future::Either::Left((Err(error), _)) => {
                    failed(crate::errors::ErrorText::of(&error).line());
                }
                futures_util::future::Either::Right(_) => failed(format!(
                    "the daemon didn’t answer in {} s",
                    APPROVAL_ANSWER_TIMEOUT.as_secs()
                )),
            }
            if let Some(session_id) = self.selected.get_untracked() {
                self.refresh_approvals(session_id);
            }
        });
    }

    /// Reads the permission mode of `session_id`'s tree, which the daemon
    /// keeps, and announces, by the tree's root.
    pub(super) fn load_permission_mode(self, session_id: SessionId) {
        let Some(client) = self.client() else {
            return;
        };
        let session_id = self.root_of(session_id);
        let read = self.begin_read(|reads| reads.permission_modes.entry(session_id).or_default());
        spawn_local(async move {
            if let Ok(result) = client
                .get_session_permissions(SessionPermissionGetParams {
                    session: session_id,
                })
                .await
                && let Some(mode) = result.current_mode
                && self.read_is_current(
                    |reads| reads.permission_modes.entry(session_id).or_default(),
                    read,
                )
            {
                self.permission_modes.update(|modes| {
                    modes.insert(session_id, mode);
                });
            }
        });
    }

    /// The mode the status bar shows: the new session's while one is being
    /// composed, else the viewed session's tree's.
    pub fn permission_mode(self) -> PermissionMode {
        if self.new_session.get() {
            return self
                .new_session_mode
                .get()
                .unwrap_or_else(|| self.default_permission_mode.get());
        }
        let Some(session_id) = self.selected.get() else {
            return PermissionMode::default();
        };
        // Its root may come to be known as the tree or the list is read.
        self.tree.track();
        self.sessions.track();
        let root = self.root_of(session_id);
        self.permission_modes
            .with(|modes| modes.get(&root).copied())
            .unwrap_or_default()
    }

    /// Sets the permission mode: the new session's, or the viewed
    /// session tree's (`session.permission.set_mode`).
    pub fn set_permission_mode(self, mode: PermissionMode) {
        if self.new_session.get_untracked() {
            self.new_session_mode.set(Some(mode));
            return;
        }
        let (Some(client), Some(selected)) = (self.client(), self.selected.get_untracked()) else {
            return;
        };
        // The mode is the tree's, kept by its root.
        let session_id = self.root_of(selected);
        let previous = self
            .permission_modes
            .with_untracked(|modes| modes.get(&session_id).copied());
        // The mode picked here is newer than a read on its way.
        self.supersede_reads(|reads| reads.permission_modes.entry(session_id).or_default());
        self.permission_modes.update(|modes| {
            modes.insert(session_id, mode);
        });
        spawn_local(async move {
            if let Err(error) = client
                .set_permission_mode(SessionSetPermissionModeParams {
                    session: session_id,
                    mode,
                })
                .await
            {
                self.permission_modes.update(|modes| match previous {
                    Some(previous) => {
                        modes.insert(session_id, previous);
                    }
                    None => {
                        modes.remove(&session_id);
                    }
                });
                self.status.set(format!(
                    "permission mode update failed: {}",
                    crate::errors::describe(&error)
                ));
            }
        });
    }

    /// Reads the session's cost again once usage events settle.
    fn refresh_cost(self, session_id: SessionId) {
        self.cost_debounce.update_value(|debounce| {
            *debounce.entry(session_id).or_default() += 1;
        });
        let generation = self
            .cost_debounce
            .with_value(|debounce| debounce.get(&session_id).copied().unwrap_or_default());
        set_timeout(
            move || {
                let current = self
                    .cost_debounce
                    .with_value(|debounce| debounce.get(&session_id) == Some(&generation));
                let Some(client) = self.client().filter(|_| current) else {
                    return;
                };
                let read = self.begin_read(|reads| reads.costs.entry(session_id).or_default());
                spawn_local(async move {
                    if let Ok(result) = client
                        .session_usage(SessionUsageParams {
                            session: session_id,
                            tree: false,
                        })
                        .await
                        && let Some(cost) = result.usage.estimated_cost_usd
                        && self.read_is_current(
                            |reads| reads.costs.entry(session_id).or_default(),
                            read,
                        )
                    {
                        self.costs.update(|costs| {
                            costs.insert(session_id, cost);
                        });
                    }
                });
            },
            COST_DEBOUNCE,
        );
    }

    /// Reads the `/usage` panel's figures for the viewed session.
    pub fn load_usage(self) {
        // A load for the session viewed before, landing later, is dropped.
        let read = self.begin_read(|reads| &mut reads.usage);
        let (Some(client), Some(session_id)) = (self.client(), self.selected.get_untracked())
        else {
            self.usage.set(None);
            return;
        };
        spawn_local(async move {
            let session = client
                .session_usage(SessionUsageParams {
                    session: session_id,
                    tree: false,
                })
                .await
                .map(|result| result.usage)
                .map_err(|error| crate::errors::describe_full(&error));
            let tree = client
                .session_usage(SessionUsageParams {
                    session: session_id,
                    tree: true,
                })
                .await
                .map(|result| {
                    (
                        result.usage,
                        result.session_count.unwrap_or(1),
                        result.storage_bytes,
                    )
                })
                .map_err(|error| crate::errors::describe_full(&error));
            if self.read_is_current(|reads| &mut reads.usage, read) {
                self.usage.set(Some(UsageView { session, tree }));
            }
        });
    }

    /// Reads the history the viewed session's row of history not loaded
    /// stands for (`event.page`), unless a page is being read. While the
    /// page reconnects nothing is read: a row marked loading then would wait
    /// for an answer nothing asked for, and refuse every later read.
    pub fn load_history(self, before: u64) {
        let (Some(session_id), Some(client)) = (self.selected.get_untracked(), self.client())
        else {
            return;
        };
        let mode = self.transcript.get_untracked();
        let Some(read) = self.update_store(|store| store.request_history(session_id, before, mode))
        else {
            return;
        };
        self.read_history_page(session_id, client, read);
    }

    /// Reads on the page of history the viewed session's reduced
    /// transcript is reading, when it shows fewer rows than a page does
    /// in the full mode: after a newest-first window opened it.
    pub fn continue_history(self) {
        let (Some(session_id), Some(client)) = (self.selected.get_untracked(), self.client())
        else {
            return;
        };
        let mode = self.transcript.get_untracked();
        if let Some(read) = self.update_store(|store| store.continue_history(session_id, mode)) {
            self.read_history_page(session_id, client, read);
        }
    }

    /// Reads the page `params` asks for, and the reads after it that the
    /// same page of the reduced transcript takes.
    fn read_history_page(
        self,
        session_id: SessionId,
        client: Client,
        mut read: (
            cookie_agent_protocol::EventsPageParams,
            cookie_agent_client_state::history::HistoryPageRead,
        ),
    ) {
        spawn_local(async move {
            loop {
                let (params, request) = read;
                let before = params.before;
                let page = client
                    .events_page(params)
                    .await
                    .map_err(|error| crate::errors::describe_full(&error));
                let arrived = self.update_store(|store| store.apply_history_page(request, page));
                // Its rows draw in the next frames. A page that did not go
                // in, or is for a session no longer shown, draws nothing,
                // and the transcript shown keeps its anchoring.
                if arrived && self.selected.get_untracked() == Some(session_id) {
                    crate::browser::page_arriving(before);
                }
                if !arrived {
                    break;
                }
                let mode = self.transcript.get_untracked();
                match self.update_store(|store| store.continue_history(session_id, mode)) {
                    Some(next) => read = next,
                    None => break,
                }
            }
        });
    }

    /// Reads a call's result the display view cut, whole (`event.read`),
    /// unless the page reconnects ([`Self::load_history`]).
    pub fn load_cut_result(self, call_id: ToolCallId) {
        let (Some(session_id), Some(client)) = (self.selected.get_untracked(), self.client())
        else {
            return;
        };
        let Some((params, request)) =
            self.update_store(|store| store.request_cut_result(session_id, call_id))
        else {
            return;
        };
        spawn_local(async move {
            let read = client
                .read_event(params)
                .await
                .map_err(|error| crate::errors::describe_full(&error));
            self.update_store(|store| store.apply_cut_result(request, read));
        });
    }

    /// Opens or puts away the complete content of a cut display block. While
    /// the page reconnects, loaded content still goes away, but nothing
    /// starts a read ([`Self::load_history`]).
    pub fn toggle_full_content(self, call_id: ToolCallId, block: usize) {
        let Some(session_id) = self.selected.get_untracked() else {
            return;
        };
        let client = self.client();
        let read = self.update_store(|store| {
            let state = store.sessions.get_mut(&session_id)?;
            let loaded = state.tools.get(&call_id).is_some_and(|tool| {
                matches!(
                    tool.full_content(block),
                    Some(FullContentState::Loaded { .. })
                )
            });
            if client.is_none() && !loaded {
                return None;
            }
            state.toggle_full_content(call_id, block)
        });
        let (Some(read), Some(client)) = (read, client) else {
            return;
        };
        spawn_local(async move {
            let state = FullContentState::of_read(
                client
                    .read_artifact(ArtifactReadParams {
                        session: session_id,
                        sha256: read.artifact.sha256.clone(),
                        offset: 0,
                        length: read.length,
                        path: None,
                    })
                    .await
                    .map_err(|error| crate::errors::describe_full(&error)),
            );
            self.update_store(|store| {
                if let Some(session) = store.sessions.get_mut(&session_id) {
                    session.finish_full_content(call_id, block, state);
                }
            });
        });
    }

    /// Sets the lowest diagnostic level the transcript shows, kept in the
    /// browser.
    pub fn set_level(self, level: EventLevel) {
        browser::store(EVENT_LEVEL_KEY, level.name());
        self.level.set(level);
    }

    /// Shows agent work as `mode` in the transcript, kept in the browser.
    pub fn set_transcript(self, mode: cookie_agent_client_state::transcript_mode::TranscriptMode) {
        browser::store(crate::connect::TRANSCRIPT_KEY, mode.name());
        self.show_transcript(mode);
    }

    /// Shows agent work as `mode`, as this tab or another set it. A switch
    /// to the reduced mode folds every work row again.
    pub fn show_transcript(self, mode: cookie_agent_client_state::transcript_mode::TranscriptMode) {
        if mode == cookie_agent_client_state::transcript_mode::TranscriptMode::Reduced {
            self.expanded.update(|expanded| {
                for blocks in expanded.values_mut() {
                    blocks.fold_work();
                }
            });
        }
        self.transcript.set(mode);
    }

    /// Copies session `session`'s ID, saying so in the status line.
    pub fn copy_session_id(self, session: SessionId) {
        leptos::task::spawn_local(async move {
            let done = crate::browser::copy_text(&session.to_string()).await;
            self.status.set(if done {
                "Session ID copied.".to_owned()
            } else {
                format!("This browser does not let the page copy; the session ID is {session}")
            });
        });
    }

    /// Opens the sheet of a ⋮ menu entry.
    pub fn run_command(self, command: crate::commands::Command) {
        use crate::commands::Command;
        match command {
            Command::Rename => self.begin_title_edit(),
            Command::Share => self.open_session_share_dialog(),
            Command::CopyId => match self.selected.get_untracked() {
                Some(session) if !self.new_session.get_untracked() => self.copy_session_id(session),
                _ => self.status.set("open a session to copy its ID".into()),
            },
            Command::Compact => {
                if self.selected.get_untracked().is_none() || self.new_session.get_untracked() {
                    self.status
                        .set("select a session before compacting context".into());
                    return;
                }
                self.panel.set(Some(Panel::Compact));
            }
            Command::Goal => self.goal_command(crate::goal::GoalCommand::Show),
            Command::Schedule => self.schedule_prompt(),
            Command::Webhook => self.add_webhook(),
            Command::Skills => self.open_skills(String::new()),
            Command::Background => self.open_background(),
            Command::Schedules => {
                self.poll_crons();
                self.panel.set(Some(Panel::Schedules));
            }
            Command::Webhooks => {
                self.poll_webhooks();
                self.panel.set(Some(Panel::Webhooks));
            }
            Command::Forwards => {
                self.poll_forwards();
                self.panel.set(Some(Panel::Forwards));
            }
            Command::Files => self.open_session_files_tab(),
            Command::Runtime => self.open_runtimes(),
            Command::Permissions => self.open_permissions(),
            Command::Usage => {
                self.load_usage();
                self.panel.set(Some(Panel::Usage));
            }
            Command::Events => self.panel.set(Some(Panel::Events)),
            Command::Preset => self.panel.set(Some(Panel::Presets)),
        }
    }

    /// A media block's bytes, read in chunks, with its media type.
    /// The asset `asset` of `store` as it is now; `None` once it is gone.
    pub async fn get_asset(
        self,
        store: cookie_agent_protocol::AssetStore,
        asset: cookie_agent_protocol::AssetId,
    ) -> Result<Option<cookie_agent_protocol::Asset>, String> {
        let Some(client) = self.client() else {
            return Err("not connected".into());
        };
        match client.get_asset(store, asset).await {
            Ok(result) => Ok(Some(result.asset)),
            Err(error) if error.is(&cookie_agent_protocol::errors::ASSET_NOT_FOUND) => Ok(None),
            Err(error) => Err(crate::errors::describe_full(&error)),
        }
    }

    /// The thumbnail the daemon makes of an asset's current content
    /// (`asset.thumbnail`); `None` when the asset is gone.
    pub async fn asset_thumbnail(
        self,
        store: cookie_agent_protocol::AssetStore,
        asset: cookie_agent_protocol::AssetId,
    ) -> Result<Option<cookie_agent_protocol::AssetThumbnailResult>, String> {
        let Some(client) = self.client() else {
            return Err("not connected".into());
        };
        match client
            .asset_thumbnail(cookie_agent_protocol::AssetThumbnailParams { store, asset })
            .await
        {
            Ok(result) => Ok(Some(result)),
            Err(error) if error.is(&cookie_agent_protocol::errors::ASSET_NOT_FOUND) => Ok(None),
            Err(error) => Err(crate::errors::describe_full(&error)),
        }
    }

    /// The first `length` bytes of an asset's current content, at most one
    /// chunk; `None` when the asset is gone.
    pub async fn read_asset_start(
        self,
        store: cookie_agent_protocol::AssetStore,
        asset: cookie_agent_protocol::AssetId,
        length: u64,
    ) -> Result<Option<Vec<u8>>, String> {
        use base64::Engine as _;
        let Some(client) = self.client() else {
            return Err("not connected".into());
        };
        match client
            .read_asset(cookie_agent_protocol::AssetReadParams {
                store,
                asset,
                offset: 0,
                length: length.min(cookie_agent_protocol::ASSET_CHUNK_BYTES),
                path: None,
            })
            .await
        {
            Ok(read) => base64::engine::general_purpose::STANDARD
                .decode(read.data)
                .map(Some)
                .map_err(|error| error.to_string()),
            Err(error) if error.is(&cookie_agent_protocol::errors::ASSET_NOT_FOUND) => Ok(None),
            Err(error) => Err(crate::errors::describe_full(&error)),
        }
    }

    /// An asset's whole content, its digest, and its media type, read one
    /// content: a chunk of content written in between starts the read over.
    pub async fn read_asset_bytes(
        self,
        store: cookie_agent_protocol::AssetStore,
        asset: cookie_agent_protocol::AssetId,
    ) -> Result<(Vec<u8>, String, String), String> {
        use base64::Engine as _;
        let Some(client) = self.client() else {
            return Err("not connected".into());
        };
        let mut bytes = Vec::new();
        let mut digest: Option<String> = None;
        loop {
            let read = client
                .read_asset(cookie_agent_protocol::AssetReadParams {
                    store: store.clone(),
                    asset,
                    offset: bytes.len() as u64,
                    length: cookie_agent_protocol::ASSET_CHUNK_BYTES,
                    path: None,
                })
                .await
                .map_err(|error| crate::errors::describe_full(&error))?;
            if digest.as_ref().is_some_and(|digest| *digest != read.sha256) {
                bytes.clear();
                digest = None;
                continue;
            }
            digest = Some(read.sha256.clone());
            let chunk = base64::engine::general_purpose::STANDARD
                .decode(read.data)
                .map_err(|error| error.to_string())?;
            let done = chunk.is_empty() || bytes.len() + chunk.len() >= read.total_bytes as usize;
            bytes.extend(chunk);
            if done {
                return Ok((bytes, read.sha256, read.media_type));
            }
        }
    }

    /// The thumbnail the daemon makes of the viewed session's artifact
    /// `sha256` (`artifact.thumbnail`); `None` for an artifact the tree no
    /// longer has.
    pub async fn artifact_thumbnail(
        self,
        sha256: String,
    ) -> Result<Option<cookie_agent_protocol::AssetThumbnailResult>, String> {
        let (Some(client), Some(session_id)) = (self.client(), self.selected.get_untracked())
        else {
            return Err("not connected".into());
        };
        match client
            .artifact_thumbnail(cookie_agent_protocol::ArtifactThumbnailParams {
                session: session_id,
                sha256,
            })
            .await
        {
            Ok(result) => Ok(Some(result)),
            Err(error) if error.is(&cookie_agent_protocol::errors::ARTIFACT_NOT_FOUND) => Ok(None),
            Err(error) => Err(crate::errors::describe_full(&error)),
        }
    }

    /// Where `targets` are served over HTTP (`content.urls`); a guest's page
    /// reads over its connection instead.
    pub async fn content_urls(
        self,
        targets: Vec<cookie_agent_protocol::ContentTarget>,
    ) -> Result<Vec<Option<cookie_agent_protocol::ContentUrl>>, String> {
        if self.guest.get_untracked().is_some() {
            return Ok(vec![None; targets.len()]);
        }
        let Some(client) = self.client() else {
            return Err("not connected".into());
        };
        client
            .content_urls(cookie_agent_protocol::ContentUrlsParams { targets })
            .await
            .map(|result| result.urls)
            .map_err(|error| crate::errors::describe_full(&error))
    }

    /// The files of folder asset `asset` (`asset.manifest`).
    pub async fn asset_manifest(
        self,
        store: cookie_agent_protocol::AssetStore,
        asset: cookie_agent_protocol::AssetId,
    ) -> Result<cookie_agent_protocol::FolderManifestResult, String> {
        let Some(client) = self.client() else {
            return Err("not connected".into());
        };
        client
            .asset_manifest(cookie_agent_protocol::AssetManifestParams { store, asset })
            .await
            .map_err(|error| crate::errors::describe_full(&error))
    }

    /// The files of folder artifact `sha256` of the open session's tree
    /// (`artifact.manifest`).
    pub async fn artifact_manifest(
        self,
        sha256: String,
    ) -> Result<cookie_agent_protocol::FolderManifestResult, String> {
        let (Some(client), Some(session_id)) = (self.client(), self.selected.get_untracked())
        else {
            return Err("not connected".into());
        };
        client
            .artifact_manifest(cookie_agent_protocol::ArtifactManifestParams {
                session: session_id,
                sha256,
            })
            .await
            .map_err(|error| crate::errors::describe_full(&error))
    }

    pub async fn read_media(self, sha256: String) -> Result<(Vec<u8>, String), String> {
        let (Some(client), Some(session_id)) = (self.client(), self.selected.get_untracked())
        else {
            return Err("not connected".into());
        };
        let mut bytes = Vec::new();
        loop {
            let read = client
                .read_artifact(ArtifactReadParams {
                    session: session_id,
                    sha256: sha256.clone(),
                    offset: bytes.len() as u64,
                    length: cookie_agent_protocol::ARTIFACT_CHUNK_BYTES,
                    path: None,
                })
                .await
                .map_err(|error| crate::errors::describe_full(&error))?;
            use base64::Engine as _;
            let chunk = base64::engine::general_purpose::STANDARD
                .decode(read.data)
                .map_err(|error| error.to_string())?;
            let done = chunk.is_empty() || bytes.len() + chunk.len() >= read.total_bytes as usize;
            bytes.extend(chunk);
            if done {
                return Ok((bytes, read.media_type));
            }
        }
    }
}

/// The level a stored `/events` choice names; the TUI's default without
/// one.
pub fn level_from_storage(stored: Option<&str>) -> EventLevel {
    match stored {
        Some("debug") => EventLevel::Debug,
        Some("info") => EventLevel::Info,
        Some("warning") => EventLevel::Warning,
        Some("error") => EventLevel::Error,
        _ => EventLevel::DEFAULT_MINIMUM,
    }
}

fn client_run_id() -> ClientRunId {
    ClientRunId::new(format!("web-{}", uuid::Uuid::now_v7())).expect("a bounded client run id")
}

/// The last activity of the newest session older than `older` that counts
/// by its activity, a month of sessions at a time; `None` when there is
/// none, or a page fails.
async fn newest_older(
    client: &Client,
    mut older: Option<jiff::Timestamp>,
) -> Option<jiff::Timestamp> {
    // A month a page: a few years at most.
    for _ in 0..36 {
        let page = client
            .list_sessions(SessionListParams {
                before: Some(older?),
                ..SessionListParams::default()
            })
            .await
            .ok()?;
        if let Some(newest) =
            cookie_agent_client_state::session_window::newest_activity(&page.sessions)
        {
            return Some(newest);
        }
        older = page.older;
    }
    None
}

/// The newest of `rows` this client sent that it can take back: what the
/// composer's recall key takes.
pub fn newest_own_take_back(rows: &[QueueRow]) -> Option<u64> {
    rows.iter()
        .filter(|row| row.own)
        .filter_map(|row| match row.action {
            QueueRowAction::TakeBack(seq) => Some(seq),
            _ => None,
        })
        .max()
}

#[cfg(test)]
mod tests {
    use cookie_agent_client_state::EventLevel;

    use super::level_from_storage;

    #[test]
    fn a_stored_level_wins_over_the_shared_default() {
        assert_eq!(level_from_storage(Some("info")), EventLevel::Info);
        assert_eq!(level_from_storage(Some("debug")), EventLevel::Debug);
        assert_eq!(level_from_storage(None), EventLevel::DEFAULT_MINIMUM);
        assert_eq!(
            level_from_storage(Some("loud")),
            EventLevel::DEFAULT_MINIMUM
        );
    }
}

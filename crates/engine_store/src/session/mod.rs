//! Session directories, projections, and rebuildable metadata caches.

mod activity;
mod archive;
pub(crate) mod artifact_cleanup;
mod cache;
mod child_recovery;
mod child_recovery_lifecycle;
mod convert;
mod delete;
mod dirs;
mod fold;
mod in_flight;
mod layout;
mod marks;
mod needs_you;
mod publication;
pub mod queue;
mod restart_wait;
mod reviewer;
mod settings_file;
mod tree_browse;
mod tree_load;
mod view;

pub use crate::events::state_file::STATE_FILE;
pub use activity::{ListWindow, RootList};
pub use archive::{
    ARCHIVE_INDEX_SUFFIX, ARCHIVE_SUFFIX, ArchiveIndex, ArchivedAt, ArchivedMember, TreeActivity,
};
pub use cache::meta_path;
#[cfg(windows)]
pub use cache::replace_windows_path_with_retry;
use cache::*;
pub use convert::{TreeConversion, TreeUpgrade, upgrade_sessions};
#[cfg(any(test, feature = "test-support"))]
pub use convert::{seal_artifact_ownership_for_test, strip_artifact_ownership_for_test};
#[cfg(unix)]
pub use dirs::create_unix_session_directory_all;
#[cfg(windows)]
pub use dirs::create_windows_session_directory;
use dirs::*;
pub use fold::RunOutcome;
#[cfg(any(test, feature = "test-support"))]
pub(crate) use fold::assert_opened_folds_as_parsed;
pub use fold::projection;
use fold::refold;
pub use fold::restart_stable_grant;
pub use fold::same_place;
use fold::*;
#[cfg(any(test, feature = "test-support"))]
pub use fold::{reference_fold_skipped, skip_reference_fold};
pub use layout::{
    ACTIVITY_DIR, LAYOUT_VERSION, Month, PendingTree, RUNTIME_REVISIONS_FILE, StoreLayout,
    read_layout, root_dir_in,
};
pub use reviewer::REVIEWER_DIR;
pub use settings_file::SETTINGS_FILE;
pub use tree_load::TreeLoadProducts;
pub use tree_load::TreeState;
use tree_load::*;
pub use tree_load::{TreeLoadObserver, TreeLoadRejection};
pub use view::VIEW_FILE;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    fs,
    hash::Hash,
    io::Write,
    num::NonZeroU32,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

#[cfg(unix)]
use std::{
    fs::OpenOptions,
    os::unix::{
        ffi::OsStrExt,
        fs::{OpenOptionsExt, PermissionsExt},
    },
};

use cookie_agent_protocol::{
    AgentSnapshot, ChildSummary, ClientRenameId, ClientRunId, EventPayload,
    EventSubscriptionMessage, EventsSubscribeResult, ProjectId, RunId, RunSelection, SessionId,
    SessionMeta, SessionOrigin, SessionPermissionOverlay, SessionRenameRecord, SessionStatus,
    SessionTitle, SessionTitleChange, SessionTree, StoredEvent, ToolCallId, TransientEvent, Usage,
    UsageRollup, WaitingOn,
};
use thiserror::Error;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::events::blobs::BLOBS_DIR;
use crate::events::{EventLog, EventLogError, fsync_directory};
use crate::file_stamp::FileStamp;
use crate::ownership::{
    HeldLock, OWNER_LOCK_FILE, OWNER_LOCK_SUFFIX, SessionOwnership, WriteAuthority,
    WriteCapability, owner_lock_path, try_acquire,
};

/// The session store under the data root (`~/.cookie-agent/sessions`).
pub const SESSIONS_ROOT_DIR: &str = "sessions";
/// The origin of what a session records while it is quiet
/// ([`SessionStore::set_quiet`]): a compaction before its prompt cache
/// expires (`docs/site/specs/cache-aware-idle.md` section 10). It is not
/// activity.
pub const QUIET_ORIGIN: &str = "engine:cache-expiry";
/// The store's layout and history format, in [`SESSIONS_ROOT_DIR`].
pub const LAYOUT_MARKER_FILE: &str = "layout.json";
/// Session metadata cache file name.
pub const SESSION_META_FILE: &str = "metadata";
/// Per-root directory holding delegated child sessions.
pub const SUBAGENTS_DIR: &str = "subagents";
/// Persisted child-summary cache inside [`SUBAGENTS_DIR`].
pub const SUBAGENT_INDEX_FILE: &str = "index.json";
/// Current `subagents/index.json` schema version.
const SUBAGENT_INDEX_VERSION: u32 = 1;
const PERSISTED_SUBSCRIBER_QUEUE_CAPACITY: usize = 256;

/// Who holds a live event tail, such as one protocol connection
/// (`cookie_agent_protocol_transport::ServerContext::connection_id`). A
/// session keeps at most one tail per owner: registering another replaces the
/// first in the same step, so no message reaches both.
///
/// Durable events carry a sequence that lets a reader drop a copy, but
/// live-only output does not, so two tails feeding one reader would show
/// every delta twice.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct TailOwner(pub u64);

/// The live tails of one session.
#[derive(Debug, Default)]
struct SessionSubscribers {
    /// The last durable sequence published to these tails, which is the one
    /// live-only output follows. Updated under the session's slot by every durable
    /// publication and every tail registration.
    last_seq: u64,
    senders: Vec<Tail>,
    /// Live-only output not yet superseded, replayed to a tail that
    /// registers mid-stream.
    in_flight: in_flight::InFlightOutput,
}

#[derive(Debug)]
struct Tail {
    /// `None` for a tail nothing else replaces.
    owner: Option<TailOwner>,
    sender: mpsc::Sender<EventSubscriptionMessage>,
    /// The last sequence the page that registered the tail held. A record
    /// is in memory before it is published, so a commit point still
    /// syncing can be in that page; its publication then skips this tail.
    after: u64,
}
/// Event log file name.
pub const EVENTS_FILE: &str = "events.jsonl";

/// Where a session lives in the store.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionLocation {
    /// `sessions/<yyyy-mm>/<id>/`, the month of the id's timestamp.
    Root,
    /// `sessions/<yyyy-mm>/<root>/subagents/<id>/`, under its root whatever
    /// its own month.
    Child { root: SessionId },
}

impl SessionLocation {
    fn root_of(self) -> Option<SessionId> {
        match self {
            Self::Root => None,
            Self::Child { root } => Some(root),
        }
    }
}

#[derive(Debug, Error)]
pub enum SessionError {
    #[error(transparent)]
    Event(#[from] EventLogError),
    #[error("session IO failure at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid session metadata at {path}: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("session {0} not found")]
    Missing(SessionId),
    /// The session is archived (`docs/site/specs/large-sessions.md` section
    /// 3): its events cannot be read or written until it is unarchived.
    #[error("session {0} is archived; unarchive it first")]
    Archived(SessionId),
    #[error("session {0} is owned by another cookie process")]
    SessionLocked(SessionId),
    #[error("session {session_id} changed since it was shown (now at seq {current_last_seq})")]
    StaleDelete {
        session_id: SessionId,
        current_last_seq: u64,
    },
    #[error("session store is closed")]
    StoreClosed,
    #[error("sequence {through_seq} is not a valid event in session {session_id}")]
    InvalidSequence {
        session_id: SessionId,
        through_seq: u64,
    },
    #[error("invalid fork title: {0}")]
    InvalidForkTitle(String),
    /// A lazy tree load completed but the engine rejected its products (a child
    /// log referencing a manifest this runtime cannot serve, for example).
    /// The engine's `impl From<SessionError> for EngineError` unwraps it back
    /// to its type.
    #[error("tree load rejected: {0}")]
    TreeRejected(TreeLoadRejection),
    /// The tree of a root kept losing its read/install window to concurrent
    /// writers, or the load was retaken more times than the driver budget allows.
    #[error("tree load for session {0} keeps racing concurrent writers")]
    TreeContended(SessionId),
    /// The tree rooted at this session is being adopted right now.
    #[error("session tree {0} is being opened")]
    TreeBusy(SessionId),
    /// A newer build laid the store out (`layout.json`).
    #[error(
        "the session store at {path} has layout version {version} and history format \
         {history_format}, newer than this build knows (layout {LAYOUT_VERSION}, history format \
         {}); it needs {needed}",
        cookie_agent_protocol::HISTORY_FORMAT
    )]
    NewerStore {
        path: PathBuf,
        version: u32,
        history_format: u32,
        needed: String,
    },
    /// The disk cannot hold the logs a migration would convert.
    #[error(
        "moving the session store at {path} to layout {LAYOUT_VERSION} needs {needed} bytes free \
         for converted logs, but {available} are; free some space and start again"
    )]
    StoreSpace {
        path: PathBuf,
        needed: u64,
        available: u64,
    },
}

#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct RunProjection {
    pub id: RunId,
    pub client_run_id: ClientRunId,
    /// The run's submitted input; `None` until it is recorded, and for a
    /// run a producer's message started.
    pub input: Option<cookie_agent_protocol::UserContent>,
    pub selection: RunSelection,
    /// The agent a run of history format 8 and older froze; `None` for a
    /// run of format 9, whose setup is its selection resolved now
    /// (`docs/site/specs/session-setup.md` section 5.1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<Arc<AgentSnapshot>>,
    pub status: SessionStatus,
    pub final_text: Option<String>,
    #[serde(with = "crate::events::sorted::map")]
    pub pending_calls: HashMap<ToolCallId, String>,
    /// The record that ended it, when one did.
    pub ended_seq: Option<u64>,
    /// Its `run_started`.
    pub started_seq: u64,
    /// The model of its last attempt, when it made one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_attempt: Option<cookie_agent_protocol::ModelSelection>,
    /// The fallback it is on: its latest attempt's, or a later
    /// `model_fallback`'s.
    #[serde(default)]
    pub fallback_index: u32,
    /// The record of the system prompt its requests carry: its latest
    /// `system_prompt_composed`, else the prompt in force when it started
    /// (`docs/site/specs/session-setup.md` section 5.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_seq: Option<u64>,
}

/// What a log's records fold to for a session: a [`SessionProjection`] without
/// its log, as a log that opened from its `state.json` holds it until asked.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub struct ProjectionFolds {
    pub meta: SessionMeta,
    /// The agent `session_created` froze, written by history format 8 and
    /// older; a session of format 9 resolves its agent from its selection
    /// (`docs/site/specs/session-setup.md` section 5.3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creation_agent: Option<Arc<AgentSnapshot>>,
    pub status: SessionStatus,
    pub usage: Option<Usage>,
    #[serde(with = "fold::rollup_whole")]
    pub usage_rollup: UsageRollup,
    #[serde(with = "crate::events::sorted::map")]
    pub runs: HashMap<RunId, RunProjection>,
    #[serde(with = "crate::events::sorted::map")]
    pub rename_records: HashMap<cookie_agent_protocol::ClientRenameId, SessionRenameRecord>,
    pub permission_overlay: SessionPermissionOverlay,
    /// The session's tool exposure choices: the newest
    /// `session_tool_exposure_set`'s, empty without one.
    pub tool_exposure: cookie_agent_protocol::ToolExposure,
    /// The tree's permission mode the newest `permission_mode_set` recorded;
    /// only a root records one.
    pub permission_mode: Option<cookie_agent_protocol::PermissionMode>,
    /// The fold of the session's runtime attach and detach events.
    pub runtime_attachments: cookie_agent_protocol::RuntimeAttachmentFold,
    /// Whether the visible title history still admits an automatic title.
    pub automatic_title_eligible: bool,
    /// What an appended event needs to be folded in place.
    pub fold: ProjectionFoldState,
}

/// A session as its log folds, with that log and its settings.
#[derive(Clone, Debug)]
pub struct SessionProjection {
    folds: ProjectionFolds,
    pub log: Arc<EventLog>,
    /// Its `settings.json`; for a log of format 8 or older not raised yet,
    /// what its folds derive (`docs/site/specs/session-setup.md` section
    /// 4.6). The folds' overlay, tool exposure, and permission mode are set
    /// from it.
    settings: Arc<cookie_agent_protocol::SessionSettings>,
}

impl std::ops::Deref for SessionProjection {
    type Target = ProjectionFolds;

    fn deref(&self) -> &ProjectionFolds {
        &self.folds
    }
}

impl std::ops::DerefMut for SessionProjection {
    fn deref_mut(&mut self) -> &mut ProjectionFolds {
        &mut self.folds
    }
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub struct SessionSummary {
    pub meta: SessionMeta,
    pub usage: Option<Usage>,
    pub usage_rollup: UsageRollup,
}

/// One entry of a root's `subagents/index.json` child-summary cache (§3.4).
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
struct IndexedChild {
    summary: SessionSummary,
    /// Run ids that reached a terminal status, for the delegation registry.
    terminal_runs: BTreeMap<String, SessionStatus>,
}

/// A root's subagent counts as clients see them
/// (`SessionMeta::subagents`, `SessionMeta::running_subagents`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SubagentCounts {
    total: u32,
    running: u32,
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn entry_digest(entry: &[u8]) -> u64 {
    use std::hash::{DefaultHasher, Hasher as _};
    let mut hasher = DefaultHasher::new();
    hasher.write(entry);
    hasher.finish()
}

/// Persisted child-summary cache (`subagents/index.json`, §3.4). A missing or
/// corrupt file only means "children unknown until tree load".
#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
struct SubagentIndex {
    version: u32,
    children: Vec<IndexedChild>,
}

impl SessionProjection {
    /// The projection of `log` with `folds`, and its settings.
    pub(crate) fn new(folds: ProjectionFolds, log: Arc<EventLog>) -> Result<Self, SessionError> {
        let settings = Arc::new(load_settings(&folds, &log)?);
        let mut projection = Self {
            folds,
            log,
            settings,
        };
        projection.apply_settings();
        Ok(projection)
    }

    #[must_use]
    pub fn metadata(&self) -> SessionMeta {
        self.meta.clone()
    }

    /// The depth ceiling a delegated session was created under: its
    /// `session_created.delegation_ceiling`, or in a log of format 8 and
    /// older its creation agent's. `None` for a root, and for a child whose
    /// agent delegates to none.
    #[must_use]
    pub fn delegation_ceiling(&self) -> Option<u32> {
        match self
            .log
            .creation()
            .as_deref()
            .map(|creation| &creation.payload)
        {
            Some(EventPayload::SessionCreated {
                creation_agent: Some(agent),
                ..
            }) => agent
                .delegation
                .as_ref()
                .map(|delegation| delegation.effective_depth_ceiling),
            Some(EventPayload::SessionCreated {
                delegation_ceiling, ..
            }) => *delegation_ceiling,
            _ => None,
        }
    }

    /// The parent's models a delegated session inherited at its creation, in
    /// order: its `session_created.inherited_models`, or in a log of format 8
    /// and older its creation agent's models.
    #[must_use]
    pub fn inherited_models(&self) -> Vec<cookie_agent_protocol::ModelSelection> {
        match self
            .log
            .creation()
            .as_deref()
            .map(|creation| &creation.payload)
        {
            Some(EventPayload::SessionCreated {
                creation_agent: Some(agent),
                ..
            }) => agent
                .fallback_chain
                .iter()
                .map(|binding| binding.selection.clone())
                .collect(),
            Some(EventPayload::SessionCreated {
                inherited_models, ..
            }) => inherited_models.clone(),
            _ => Vec::new(),
        }
    }

    /// The session's settings.
    #[must_use]
    pub fn settings(&self) -> &cookie_agent_protocol::SessionSettings {
        &self.settings
    }

    /// Replaces the session's settings. Returns whether what
    /// `SessionMeta.settings` reports changed.
    pub(crate) fn set_settings(
        &mut self,
        settings: cookie_agent_protocol::SessionSettings,
    ) -> bool {
        self.settings = Arc::new(settings);
        self.apply_settings()
    }

    /// Sets the folds' overlay, tool exposure, and permission mode, and
    /// `meta.settings` (client protocol 6.0.0), from the session's settings.
    /// Returns whether `meta.settings` changed.
    pub(crate) fn apply_settings(&mut self) -> bool {
        let settings = Arc::clone(&self.settings);
        let root = matches!(self.meta.origin, SessionOrigin::Root);
        self.folds.permission_overlay = settings.permission_overlay.clone();
        self.folds.tool_exposure = settings.tool_exposure.clone();
        self.folds.permission_mode = settings.permission_mode.filter(|_| root);
        let reported = cookie_agent_protocol::SessionMetaSettings {
            model: settings.model.clone(),
            tool_exposure: settings.tool_exposure.clone(),
            // A tree with no recorded mode has always meant the default.
            permission_mode: root.then(|| settings.permission_mode.unwrap_or_default()),
        };
        let changed = *self.meta.settings != reported;
        *self.folds.meta.settings = reported;
        changed
    }
}

/// The settings a session with `folds` and `log` has: its `settings.json`
/// once its log is of format 9 (an empty one when it has none), else what
/// its folds derive.
fn load_settings(
    folds: &ProjectionFolds,
    log: &EventLog,
) -> Result<cookie_agent_protocol::SessionSettings, SessionError> {
    if log.history_format() < Some(cookie_agent_protocol::HISTORY_FORMAT) {
        return Ok(derived_settings(folds, log));
    }
    let read = match log.path().parent() {
        Some(directory) => settings_file::read(directory)?,
        None => None,
    };
    Ok(read.unwrap_or_else(empty_settings))
}

/// Settings with nothing set.
fn empty_settings() -> cookie_agent_protocol::SessionSettings {
    cookie_agent_protocol::SessionSettings {
        version: cookie_agent_protocol::SessionSettings::VERSION,
        ..Default::default()
    }
}

/// The settings a log of format 8 or older records in its setting events, as
/// its folds hold them. A root with no recorded mode reads as the default
/// one, as it always has. A root's grants are the tree's, which only the
/// tree's load holds; they are added when the file is written.
fn derived_settings(
    folds: &ProjectionFolds,
    log: &EventLog,
) -> cookie_agent_protocol::SessionSettings {
    let state = log.state();
    let model = state.model().selection.clone().map(|selection| {
        cookie_agent_protocol::SessionModelSettings {
            selection,
            choice: None,
            settled_fallback: state.model().successful_fallback,
        }
    });
    // The log's overlay epoch, which approvals pending since before the
    // raise recorded, stays the epoch.
    let epoch = state.permission_overlay_epoch();
    cookie_agent_protocol::SessionSettings {
        revision: epoch,
        overlay_revision: epoch,
        model,
        permission_overlay: folds.permission_overlay.clone(),
        tool_exposure: folds.tool_exposure.clone(),
        permission_mode: matches!(folds.meta.origin, SessionOrigin::Root)
            .then(|| folds.permission_mode.unwrap_or_default()),
        ..empty_settings()
    }
}

#[derive(Debug, Default)]
struct SessionResidency {
    resident: HashMap<SessionId, Arc<SessionProjection>>,
    evicted: HashMap<SessionId, SessionSummary>,
    /// Persisted residents whose on-disk `metadata` cache trails the resident
    /// meta: only the tip (`last_event_seq`, `last_activity`,
    /// `last_agent_activity`) differs, because an append inside a running run
    /// that changes neither title nor status does not rewrite the cache. The
    /// run's terminal event changes the status and rewrites it; eviction and
    /// store release flush whatever is still pending here.
    stale_meta_caches: HashSet<SessionId>,
    /// Persisted residents with events since their last activity journal
    /// entry, journaled when they leave memory (see
    /// [`SessionStore::journal_if_behind`]).
    unjournaled: HashSet<SessionId>,
}

/// Ownership of one root session tree. Exactly one lock and one
/// [`WriteAuthority`] exist per tree; every log in the tree writes under that
/// authority, so dropping the tree's entry invalidates all of them at once.
#[derive(Debug)]
enum TreeOwnership {
    /// The root was created in this process and has not been published yet, so
    /// there is no directory to lock. Children may already be writing.
    PendingPublish { authority: WriteAuthority },
    /// The tree lock is held for an adoption that has not been committed yet.
    Adopting {
        _lock: HeldLock,
        authority: WriteAuthority,
    },
    Owned {
        _lock: HeldLock,
        authority: WriteAuthority,
    },
    /// Another process holds this tree's lock (or it could not be classified).
    Foreign,
}

impl TreeOwnership {
    /// The authority every log in the tree writes under, when this process
    /// holds the tree at all.
    fn authority(&self) -> Option<&WriteAuthority> {
        match self {
            Self::PendingPublish { authority }
            | Self::Adopting { authority, .. }
            | Self::Owned { authority, .. } => Some(authority),
            Self::Foreign => None,
        }
    }

    /// Whether the tree is held *and settled*: an uncommitted adoption is not
    /// yet a writable tree.
    fn is_settled(&self) -> bool {
        matches!(self, Self::PendingPublish { .. } | Self::Owned { .. })
    }
}

/// The store's ownership bookkeeping: one entry per root tree, plus the
/// per-session record of which sessions this process may write. A session is
/// writable only when its tree is held here *and* the session was created in
/// this process or adopted (reconciled and committed) in it.
#[derive(Debug, Default)]
struct OwnershipState {
    /// root session id -> the tree's ownership state.
    trees: HashMap<SessionId, TreeOwnership>,
    /// session id -> its root, for sessions created or adopted in this process.
    writable: HashMap<SessionId, SessionId>,
    /// session id -> its root, for adoptions that have not been committed.
    adopting: HashMap<SessionId, SessionId>,
}

impl OwnershipState {
    /// Capability for a write to `id`. `allow_adopting` admits a session whose
    /// adoption is still in flight — the reconciliation window, which is the
    /// only time an uncommitted session may append.
    fn capability(
        &self,
        id: SessionId,
        allow_adopting: bool,
    ) -> Result<WriteCapability, SessionError> {
        let root = match self.writable.get(&id) {
            Some(root) => *root,
            None if allow_adopting => *self
                .adopting
                .get(&id)
                .ok_or(SessionError::SessionLocked(id))?,
            None => return Err(SessionError::SessionLocked(id)),
        };
        let tree = self
            .trees
            .get(&root)
            .ok_or(SessionError::SessionLocked(id))?;
        if !allow_adopting && !tree.is_settled() {
            return Err(SessionError::SessionLocked(id));
        }
        tree.authority()
            .map(WriteAuthority::capability)
            .ok_or(SessionError::SessionLocked(id))
    }

    /// Whether any session still depends on the tree's lock. Used to decide
    /// whether a rolled-back adoption releases it.
    fn tree_is_referenced(&self, root: SessionId) -> bool {
        self.writable.values().any(|owner| *owner == root)
            || self.adopting.values().any(|owner| *owner == root)
    }
}

/// How a fork relates to the tree it publishes into.
#[derive(Debug)]
enum ForkTree {
    /// A forked root opens a tree of its own, locked at publication.
    NewRoot(WriteAuthority),
    /// A forked child joins its root's tree, carrying the lock when this fork
    /// is what took it.
    Joined(Option<(HeldLock, WriteAuthority)>),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WriteOpen {
    AlreadyOwned,
    Adopting,
}

#[derive(Debug)]
pub struct SessionStore {
    data_root: PathBuf,
    /// The store, `<data_root>/sessions/`: `layout.json`, the activity
    /// journals, the runtime revision index, and a folder of roots per month.
    sessions_dir: PathBuf,
    /// The layout as this process opened it, with the trees left pending.
    layout: StoreLayout,
    /// Where roots whose ids are not UUIDv7 were found or created.
    root_months: Mutex<HashMap<SessionId, Month>>,
    activity: activity::ActivityJournals,
    artifact_cleanup: Mutex<artifact_cleanup::ArtifactCleanup>,
    cwd: PathBuf,
    /// id -> where it lives on disk. Roots are inserted at discovery; children
    /// lazily (tree load, index cache, or direct-address locate).
    locations: Mutex<HashMap<SessionId, SessionLocation>>,
    /// root id -> state of the lazy tree load.
    trees: Mutex<HashMap<SessionId, TreeState>>,
    /// Per-root load gates: who is driving the pass, and what waiters block on.
    tree_locks: Mutex<HashMap<SessionId, Arc<TreeGate>>>,
    /// Completed tree loads waiting for the engine hook that consumes them (D5).
    pending_loads: Mutex<PendingLoads>,
    residency: Mutex<SessionResidency>,
    /// Tree-scoped ownership: one lock per root, plus per-session writability.
    ownership: Mutex<OwnershipState>,
    /// Per-*tree* adoption gates, keyed by root: adopting two sessions of one
    /// tree concurrently would race on the single tree lock.
    adoption_locks: Mutex<HashMap<SessionId, Arc<Mutex<()>>>>,
    /// Serializes publication of one session directory, so the scaffold check in
    /// [`Self::publish_prepared_dir`] stays true until its entries have moved.
    publish_locks: Mutex<HashMap<SessionId, Arc<Mutex<()>>>>,
    /// Serializes the cold reopens of one session, which parse its log
    /// without any store lock (see [`Self::reopen_owned`]).
    reopen_gates: Mutex<HashMap<SessionId, Arc<Mutex<()>>>>,
    /// Per-root gates serializing a tree's background history conversion
    /// with this process taking the tree's lock ([`Self::hold_tree`]), which
    /// converts it too: the conversion holds the tree lock while it runs.
    conversion_gates: Mutex<HashMap<SessionId, Arc<Mutex<()>>>>,
    /// The trees the start left in an older history format; see
    /// [`Self::start_deferred_conversion`].
    deferred_conversions: Mutex<Vec<PendingTree>>,
    /// Exclusive for structural changes, shared for the writes of one
    /// session; see [`Self::lock_mutation`] and [`Self::lock_session`].
    mutation: RwLock<()>,
    /// Sessions whose writes are in flight under the shared lock.
    busy_sessions: Mutex<HashSet<SessionId>>,
    session_released: Condvar,
    /// Per-root gates serializing the publication of a tree's sessions, so a
    /// child publishing into a root's directory cannot race the root's own
    /// publication.
    tree_publish_locks: Mutex<HashMap<SessionId, Arc<Mutex<()>>>>,
    /// Per-root gates serializing rebuilds of `subagents/index.json`, so an
    /// older rebuild never replaces a newer one.
    index_locks: Mutex<HashMap<SessionId, Arc<Mutex<()>>>>,
    subscribers: Mutex<HashMap<SessionId, SessionSubscribers>>,
    /// Publications waiting for an earlier commit point's sync.
    publications: publication::Publications,
    /// Daemon-wide session index changes, see [`Self::subscribe_index_changes`].
    index_changes:
        tokio::sync::broadcast::Sender<cookie_agent_protocol::SessionsChangedNotification>,
    /// What the engine's live producers make each session wait on, see
    /// [`Self::record_live_waiting`]. Never persisted: a daemon restart ends
    /// every one of them.
    live_waiting: Mutex<HashMap<SessionId, Vec<WaitingOn>>>,
    /// The agent of each session that no longer exists for it, see
    /// [`Self::record_agent_missing`]. Never persisted: the engine derives it
    /// on load and on registry changes (`docs/site/specs/session-setup.md`
    /// section 7).
    agent_missing: Mutex<HashMap<SessionId, cookie_agent_protocol::AgentId>>,
    /// The approvals and questions waiting for the user in each session,
    /// folded from the records as they are appended. Never persisted.
    needs_you: needs_you::NeedsYouSessions,
    /// The compaction the engine plans before each session's prompt cache
    /// expires, see [`Self::record_cache_compaction`]. Never persisted.
    cache_compactions: Mutex<HashMap<SessionId, cookie_agent_protocol::PlannedCacheCompaction>>,
    /// The subagent counts last reported for each root, see
    /// [`Self::announce_subagent_counts`]. Never persisted.
    reported_subagents: Mutex<HashMap<SessionId, SubagentCounts>>,
    /// When the engine's wake of each session starts, while a retry's
    /// backoff delays it, see [`Self::record_wake_delay`]. Never persisted.
    wake_delays: Mutex<HashMap<SessionId, jiff::Timestamp>>,
    /// The queue last reported for each loaded session, so an append that
    /// changes it announces the session. Never persisted.
    reported_queues: Mutex<HashMap<SessionId, Vec<cookie_agent_protocol::QueueItem>>>,
    /// Sessions whose appends are not activity: a compaction before the
    /// prompt cache expires (`docs/site/specs/cache-aware-idle.md` section
    /// 10), see [`Self::set_quiet`].
    quiet: Mutex<HashSet<SessionId>>,
    /// The unread root sessions (`<data_root>/unread.json`).
    unread: marks::MarkedSessions,
    /// The pinned root sessions (`<data_root>/pinned.json`).
    pinned: marks::MarkedSessions,
    /// Logs parsed for readers that do not own them, see [`Self::snapshot_events`].
    read_only_logs: Mutex<ReadOnlyLogs>,
    /// Held while a log is parsed into [`Self::read_only_logs`], so readers that
    /// find it unparsed wait for that parse instead of each doing it.
    read_only_parses: Mutex<HashMap<SessionId, Arc<Mutex<()>>>>,
    /// What [`Self::is_acp_subagent`] found of sessions out of memory.
    acp_subagents: Mutex<HashMap<SessionId, bool>>,
    /// Small seek indexes from recent cold tails, never used for adoption.
    page_indexes: Mutex<VecDeque<Arc<view::TailIndex>>>,
    /// The archives of each root's subagents this store has read
    /// (`archive.rs`), by root.
    archives: Mutex<HashMap<SessionId, Arc<archive::ChildArchives>>>,
    /// Held while a root's archives are read into [`Self::archives`], so
    /// readers that find none wait for that read instead of each doing it.
    archive_reads: Mutex<HashMap<SessionId, Arc<Mutex<()>>>>,
    /// Every archived root's sessions, by the root, read when a lookup
    /// first needs it.
    root_archive_members: Mutex<Option<HashMap<SessionId, SessionId>>>,
    /// Where the view cache this process last wrote for each session starts
    /// (`view.json`).
    views: Mutex<HashMap<SessionId, view::ViewStart>>,
    /// The approval reviewers' own logs this store opened, by the session
    /// each reviews (`reviewer.rs`).
    reviewers: reviewer::ReviewerLogs,
    closed: AtomicBool,
    #[cfg(any(test, feature = "test-support"))]
    eviction_transition_hook: Mutex<Option<EvictionTransitionHook>>,
    #[cfg(any(test, feature = "test-support"))]
    publish_hook: Mutex<Option<PublishHook>>,
    /// Test-only: how many times each session's `events.jsonl` was opened and
    /// folded by this store (§8.2 #5). Counts log opens, not load attempts.
    #[cfg(any(test, feature = "test-support"))]
    log_opens: Mutex<HashMap<SessionId, usize>>,
    /// Test-only: how many times a tree's `subagents/index.json` was written.
    #[cfg(any(test, feature = "test-support"))]
    index_writes: std::sync::atomic::AtomicUsize,
    /// Test-only: how many times a root's archive indexes were read.
    #[cfg(any(test, feature = "test-support"))]
    archive_index_reads: std::sync::atomic::AtomicUsize,
    /// Test-only: fires once at the end of a load read phase, before the fold is
    /// verified and installed, so a test can race a write into that window (L1).
    #[cfg(any(test, feature = "test-support"))]
    tree_load_read_hook: TreeLoadReadHook,
    /// Test-only: fires when a cold reopen parsed and folded a log, before
    /// it takes any store lock to install it.
    #[cfg(any(test, feature = "test-support"))]
    reopen_parsed_hook: TreeLoadReadHook,
    /// Test-only: fires once a session's `state.json` was taken from its log,
    /// before it is written, with no lock held.
    #[cfg(any(test, feature = "test-support"))]
    state_write_hook: TreeLoadReadHook,
}

/// How many parsed read-only logs [`SessionStore::snapshot_events`] keeps.
/// A replay pages through one log at a time, so a few cover a client that
/// replays several sessions at once.
const READ_ONLY_LOG_CACHE_ENTRIES: usize = 4;

/// How many bytes of `events.jsonl` the kept logs may come from, beyond the
/// one in use. A parsed log takes about three times its file in memory.
const READ_ONLY_LOG_CACHE_BYTES: u64 = 16 * 1024 * 1024;

/// How long a kept log nothing has read stays, for a client paging through
/// it, before the janitor drops it.
const READ_ONLY_LOG_IDLE: Duration = Duration::from_secs(5 * 60);

/// The length and modification time persisted with browse metadata.
#[derive(Clone, Copy, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
struct ReadOnlyLogFingerprint {
    len: u64,
    modified: Option<SystemTime>,
}

impl ReadOnlyLogFingerprint {
    fn of(path: &Path) -> Result<Self, SessionError> {
        let metadata = fs::metadata(path).map_err(|source| SessionError::Io {
            path: path.to_owned(),
            source,
        })?;
        Ok(Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
        })
    }
}

/// Use the same generation check for a tail seek and the parsed fallback.
/// A replacement can preserve both the length and the modification time.
fn log_stamp(path: &Path) -> Result<Option<FileStamp>, SessionError> {
    let metadata = fs::symlink_metadata(path).map_err(|source| SessionError::Io {
        path: path.to_owned(),
        source,
    })?;
    Ok(if metadata.is_file() {
        crate::file_stamp::attributes(path, &metadata)
    } else {
        None
    })
}

/// One kept parse.
struct ReadOnlyLog {
    id: SessionId,
    fingerprint: FileStamp,
    /// A child parse can supply an owned recovery summary only if its file
    /// identity and change times were stable across the parse and handoff.
    child_stamp: Option<child_recovery::Stamp>,
    log: Arc<EventLog>,
    used: Instant,
}

/// Most recently used first.
#[derive(Default)]
struct ReadOnlyLogs(VecDeque<ReadOnlyLog>);

impl std::fmt::Debug for ReadOnlyLogs {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_list()
            .entries(self.0.iter().map(|entry| entry.id))
            .finish()
    }
}

impl ReadOnlyLogs {
    fn get(
        &mut self,
        id: SessionId,
        fingerprint: &FileStamp,
        now: Instant,
    ) -> Option<Arc<EventLog>> {
        let index = self.0.iter().position(|entry| entry.id == id)?;
        let mut entry = self.0.remove(index)?;
        if &entry.fingerprint != fingerprint {
            return None;
        }
        entry.used = now;
        let log = entry.log.clone();
        self.0.push_front(entry);
        Some(log)
    }

    /// Removes `id`'s parsed log, returning it when the file still matches.
    fn take(&mut self, id: SessionId, fingerprint: &FileStamp) -> Option<ReadOnlyLog> {
        let index = self.0.iter().position(|entry| entry.id == id)?;
        let entry = self.0.remove(index)?;
        (&entry.fingerprint == fingerprint).then_some(entry)
    }

    fn insert(&mut self, parsed: ReadOnlyLog) {
        self.0.retain(|entry| entry.id != parsed.id);
        self.0.push_front(parsed);
        self.0.truncate(READ_ONLY_LOG_CACHE_ENTRIES);
        self.fit(READ_ONLY_LOG_CACHE_BYTES);
    }

    /// Drops the least recently used logs until those left come from at most
    /// `budget` bytes of file. The newest stays whatever its size: a client
    /// is paging through it.
    fn fit(&mut self, budget: u64) {
        let mut bytes = self.0.front().map_or(0, |entry| entry.fingerprint.length);
        let mut kept = self.0.len().min(1);
        for entry in self.0.iter().skip(1) {
            bytes += entry.fingerprint.length;
            if bytes > budget {
                break;
            }
            kept += 1;
        }
        self.0.truncate(kept);
    }

    /// Drops the logs nothing has read for `idle`.
    fn prune(&mut self, now: Instant, idle: Duration) {
        self.0
            .retain(|entry| now.saturating_duration_since(entry.used) < idle);
    }
}

/// Index changes a connection may fall behind by before it is told to resync.
const INDEX_CHANGE_CAPACITY: usize = 256;

/// What a fork needs from the engine.
#[derive(Clone, Copy)]
pub struct ForkHooks<'a> {
    /// Called with the unpublished tree directory of a fork that opens a
    /// tree of its own, and the digests in its staged owner records, so the
    /// artifacts publish with the fork or not at all.
    pub prepare_tree: &'a PrepareForkTree<'a>,

    /// The ACP sessions a fork through the given sequence of the source's log
    /// leaves behind, which the fork records as detached.
    pub acp_detached: &'a AcpDetachedOnFork,
}

/// See [`ForkHooks::prepare_tree`].
pub type PrepareForkTree<'a> = dyn Fn(&Path, &BTreeSet<String>) -> std::io::Result<()> + 'a;

/// See [`ForkHooks::acp_detached`].
pub type AcpDetachedOnFork =
    dyn Fn(&EventLog, u64) -> Result<Vec<cookie_agent_protocol::AcpDetached>, EventLogError>;

impl SessionStore {
    /// Every session's index changes as they happen: creation, status and
    /// title changes, reverts, deletions, and approval changes. A receiver
    /// that lags misses changes and must refetch.
    pub fn subscribe_index_changes(
        &self,
    ) -> tokio::sync::broadcast::Receiver<cookie_agent_protocol::SessionsChangedNotification> {
        self.index_changes.subscribe()
    }

    pub fn notify_index_change(&self, change: cookie_agent_protocol::SessionsChangedNotification) {
        // No receiver just means no connection is listening.
        let _ = self.index_changes.send(change);
    }

    fn notify_upserted(&self, meta: &SessionMeta) {
        let session = self.for_clients(meta.clone());
        let root = matches!(session.origin, SessionOrigin::Root);
        if root {
            // Only a broadcast reaches every sidebar. A concurrent list or tree
            // read by a single client must not mark these counts as announced.
            self.reported_subagents
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(
                    session.session_id,
                    SubagentCounts {
                        total: session.subagents,
                        running: session.running_subagents,
                    },
                );
        }
        self.notify_index_change(
            cookie_agent_protocol::SessionsChangedNotification::Upserted {
                session: Box::new(session),
            },
        );
        if let SessionOrigin::Delegated {
            root_session_id, ..
        } = meta.origin
        {
            self.announce_subagent_counts(root_session_id);
        }
    }

    /// How many subagents `root`'s tree holds and how many of them run,
    /// from what the store keeps of the tree (a running subagent is always
    /// in memory) and, while the tree is not loaded, from the directory its
    /// subagents are filed in. Never opens a log.
    fn subagent_counts(&self, root: SessionId) -> SubagentCounts {
        let members = self.tree_members(root);
        // Asked on every change in the tree: the statuses alone, under one
        // lock, rather than a copy of every member's summary.
        let running = {
            let residency = self
                .residency
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            members
                .iter()
                .filter(|id| {
                    residency.resident.get(id).map_or_else(
                        || residency.evicted.get(id).map(|summary| summary.meta.status),
                        |session| Some(session.meta.status),
                    ) == Some(SessionStatus::Running)
                })
                .count()
        };
        let total = if self.tree_is_loaded(root) {
            members.len()
        } else {
            members.len().max(self.child_dir_ids(root).len())
        };
        SubagentCounts {
            total: count(total),
            running: count(running),
        }
    }

    /// Announces `root` when a change in its tree moved its subagent counts
    /// from those last reported. Announced from memory, never reloaded for
    /// it.
    fn announce_subagent_counts(&self, root: SessionId) {
        let counts = self.subagent_counts(root);
        let reported = self
            .reported_subagents
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&root)
            .copied();
        if reported == Some(counts) {
            return;
        }
        if let Some(summary) = self.cached_summary(root) {
            self.notify_upserted(&summary.meta);
        }
    }

    /// `meta` as clients see it: its `waiting_on`, the fold's active goal,
    /// with what the engine's live producers make the session wait on, in
    /// `WaitingOn` order; what waits for the user's answer in it or below
    /// it; and for a root, whether it is unread, whether it is pinned, and
    /// its subagent counts.
    #[must_use]
    pub fn for_clients(&self, mut meta: SessionMeta) -> SessionMeta {
        let root = matches!(meta.origin, SessionOrigin::Root);
        // A root that says it is running while no process here owns it was
        // cut off by a daemon restart, which its adoption will record
        // (`docs/site/specs/restart-recovery.md` section 6).
        if root && meta.status == SessionStatus::Running && !self.is_owned(meta.session_id) {
            meta.status = SessionStatus::Interrupted;
            meta.held = Some(cookie_agent_protocol::Open::Known(
                cookie_agent_protocol::HeldReason::Restarted {
                    how: cookie_agent_protocol::RestartHow::Unknown,
                    background_calls: 0,
                    subagents: 0,
                },
            ));
        }
        // A missing agent shows over a recorded hold, which shows again once
        // it clears.
        if let Some(agent) = self.agent_missing(meta.session_id) {
            meta.held = Some(cookie_agent_protocol::Open::Known(
                cookie_agent_protocol::HeldReason::AgentMissing { agent },
            ));
        }
        meta.unread = root && self.unread.contains(meta.session_id);
        meta.pinned = root && self.pinned.contains(meta.session_id);
        let live = self
            .live_waiting
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&meta.session_id)
            .cloned();
        if let Some(live) = live {
            meta.waiting_on.extend(live);
            meta.waiting_on.sort();
            meta.waiting_on.dedup();
        }
        meta.needs_you = self.needs_you_below(meta.session_id);
        if root {
            let counts = self.subagent_counts(meta.session_id);
            meta.subagents = counts.total;
            meta.running_subagents = counts.running;
        }
        meta.cache_compaction = self
            .cache_compactions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&meta.session_id)
            .cloned();
        meta.queue = self.queue_now(meta.session_id).unwrap_or_default();
        meta
    }

    /// `id`'s queue now, from its loaded log, which it also records as
    /// reported; `None` when its log is not loaded.
    fn queue_now(&self, id: SessionId) -> Option<Vec<cookie_agent_protocol::QueueItem>> {
        let resident = self.get_resident(id)?;
        let delayed_until = self
            .wake_delays
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&id)
            .copied();
        let queue = queue::queue_items(&resident, delayed_until);
        self.reported_queues
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(id, queue.clone());
        Some(queue)
    }

    /// Whether `id`'s queue differs from the one last reported.
    fn queue_changed(&self, id: SessionId) -> bool {
        let Some(resident) = self.get_resident(id) else {
            return false;
        };
        let delayed_until = self
            .wake_delays
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&id)
            .copied();
        let queue = queue::queue_items(&resident, delayed_until);
        self.reported_queues
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&id)
            .map_or(!queue.is_empty(), |reported| *reported != queue)
    }

    /// Records when the engine's delayed wake of `id` starts, or that none
    /// is delayed, and returns whether that changed;
    /// [`Self::announce_live_waiting`] then tells clients.
    pub fn record_wake_delay(&self, id: SessionId, until: Option<jiff::Timestamp>) -> bool {
        let mut delays = self
            .wake_delays
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous = match until {
            Some(until) => delays.insert(id, until),
            None => delays.remove(&id),
        };
        previous != until
    }

    /// What waits for the user's answer in `id` or in any session below
    /// it, in `NeedsYou` order.
    fn needs_you_below(&self, id: SessionId) -> Vec<cookie_agent_protocol::NeedsYou> {
        let mut kinds = std::collections::BTreeSet::new();
        for (waiting, waiting_kinds) in self.needs_you.waiting() {
            if waiting_kinds.is_subset(&kinds) {
                continue;
            }
            let mut session = Some(waiting);
            while let Some(current) = session {
                if current == id {
                    kinds.extend(waiting_kinds);
                    break;
                }
                session = self.cached_parent(current);
            }
        }
        kinds.into_iter().collect()
    }

    /// The direct parent of a delegated `id` this process has seen
    /// (resident or evicted), never read from disk.
    fn cached_parent(&self, id: SessionId) -> Option<SessionId> {
        match self.cached_origin(id)? {
            SessionOrigin::Delegated {
                parent_session_id, ..
            } => Some(parent_session_id),
            _ => None,
        }
    }

    /// Announces `id` and every session above it that this process has
    /// seen: what waits for the user in `id` changed, which each of them
    /// reports. Announced from memory, never reloaded for it.
    fn announce_needs_you(&self, id: SessionId) {
        let mut session = Some(id);
        while let Some(current) = session {
            if let Some(summary) = self.cached_summary(current) {
                self.notify_upserted(&summary.meta);
            }
            session = self.cached_parent(current);
        }
    }

    /// Records the compaction the engine plans before `id`'s prompt cache
    /// expires, or that none is planned, and returns whether that changed;
    /// [`Self::announce_live_waiting`] then tells clients.
    pub fn record_cache_compaction(
        &self,
        id: SessionId,
        planned: Option<cookie_agent_protocol::PlannedCacheCompaction>,
    ) -> bool {
        let mut plans = self
            .cache_compactions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous = match planned.clone() {
            Some(planned) => plans.insert(id, planned),
            None => plans.remove(&id),
        };
        previous != planned
    }

    /// Makes `id`'s appends count, or not, as activity: while quiet they
    /// carry [`QUIET_ORIGIN`] and move neither `last_activity` nor the idle
    /// clock that pages the session out.
    pub fn set_quiet(&self, id: SessionId, quiet: bool) {
        let mut sessions = self
            .quiet
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if quiet {
            sessions.insert(id);
        } else {
            sessions.remove(&id);
        }
    }

    /// Whether `id`'s appends are not activity now ([`Self::set_quiet`]).
    #[must_use]
    pub fn is_quiet(&self, id: SessionId) -> bool {
        self.quiet
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(&id)
    }

    /// Records `kinds`, what the engine's live producers make `id` wait on,
    /// and returns whether that changed; [`Self::announce_live_waiting`]
    /// then tells clients. The metadata cache never holds them, so a
    /// restart, which ends them all, leaves none behind.
    pub fn record_live_waiting(&self, id: SessionId, kinds: Vec<WaitingOn>) -> bool {
        let mut live = self
            .live_waiting
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous = if kinds.is_empty() {
            live.remove(&id)
        } else {
            live.insert(id, kinds.clone())
        };
        previous.unwrap_or_default() != kinds
    }

    /// Records whether `id`'s agent no longer exists for it, and returns
    /// whether that changed; [`Self::announce_live_waiting`] then tells
    /// clients.
    pub fn record_agent_missing(
        &self,
        id: SessionId,
        agent: Option<cookie_agent_protocol::AgentId>,
    ) -> bool {
        let mut missing = self
            .agent_missing
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous = match agent.clone() {
            Some(agent) => missing.insert(id, agent),
            None => missing.remove(&id),
        };
        previous != agent
    }

    /// The agent `id` names that no longer exists for it, while it does not.
    #[must_use]
    pub fn agent_missing(&self, id: SessionId) -> Option<cookie_agent_protocol::AgentId> {
        self.agent_missing
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&id)
            .cloned()
    }

    /// Announces `id` with what it waits on now. An evicted session is
    /// announced from its in-memory summary, never reloaded for it.
    pub fn announce_live_waiting(&self, id: SessionId) {
        let meta = self
            .cached_summary(id)
            .map(|summary| summary.meta)
            .or_else(|| self.get(id).ok().map(|projection| projection.meta.clone()));
        if let Some(meta) = meta {
            self.notify_upserted(&meta);
        }
    }

    /// The direct parent of a delegated `id`, from memory when this process
    /// has seen the session (resident or evicted), else from its tree.
    pub fn parent_of(&self, id: SessionId) -> Option<SessionId> {
        let origin = self
            .cached_origin(id)
            .or_else(|| self.summary(id).ok().map(|summary| summary.meta.origin))?;
        match origin {
            SessionOrigin::Delegated {
                parent_session_id, ..
            } => Some(parent_session_id),
            _ => None,
        }
    }

    /// Marks the root sessions `ids` unread or read, returning those whose
    /// state changed; the caller announces them
    /// ([`Self::announce_live_waiting`]).
    pub fn set_unread(&self, ids: &[SessionId], unread: bool) -> Vec<SessionId> {
        self.unread.set(ids, unread, jiff::Timestamp::now())
    }

    /// Pins or unpins the root sessions `ids`, returning those whose state
    /// changed; the caller announces them ([`Self::announce_live_waiting`]).
    /// The pinned root sessions.
    #[must_use]
    pub fn pinned_ids(&self) -> HashSet<SessionId> {
        self.pinned.ids().into_iter().collect()
    }

    pub fn set_pinned(&self, ids: &[SessionId], pinned: bool) -> Vec<SessionId> {
        self.pinned.set(ids, pinned, jiff::Timestamp::now())
    }

    /// Forgets whether deleted sessions were unread or pinned, announcing
    /// nothing.
    pub fn forget_marks(&self, deleted: &HashSet<SessionId>) {
        self.unread.forget(deleted.iter().copied());
        self.pinned.forget(deleted.iter().copied());
    }

    /// Drops what deleted sessions waited on, announcing nothing.
    pub fn forget_live_waiting(&self, deleted: &HashSet<SessionId>) {
        self.needs_you.forget(deleted);
        self.live_waiting
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|id, _| !deleted.contains(id));
        self.agent_missing
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|id, _| !deleted.contains(id));
        self.cache_compactions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|id, _| !deleted.contains(id));
        self.reported_subagents
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|id, _| !deleted.contains(id));
        self.wake_delays
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|id, _| !deleted.contains(id));
        self.reported_queues
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|id, _| !deleted.contains(id));
    }

    /// Opens the store under `data_root`, first bringing it to this build's
    /// layout ([`StoreLayout`]): a store a newer build laid out is refused, and
    /// an older one migrated, before anything reads a session. `cwd` is
    /// where new sessions start when their creator names no directory.
    pub fn open(data_root: &Path, cwd: &Path) -> Result<Arc<Self>, SessionError> {
        Self::open_reporting(data_root, cwd, &crate::status::StatusBoard::default())
    }

    /// [`Self::open`], reporting a migration's progress on `board`.
    pub fn open_reporting(
        data_root: &Path,
        cwd: &Path,
        board: &crate::status::StatusBoard,
    ) -> Result<Arc<Self>, SessionError> {
        let sessions_dir = data_root.join(SESSIONS_ROOT_DIR);
        #[cfg(unix)]
        create_unix_session_directory_all(&sessions_dir)?;
        #[cfg(windows)]
        create_windows_session_directory(&sessions_dir)?;
        let prepared = layout::prepare(&sessions_dir, board)?;
        let store = Arc::new(Self {
            data_root: data_root.to_owned(),
            activity: activity::ActivityJournals::open(&sessions_dir),
            artifact_cleanup: Mutex::default(),
            sessions_dir,
            deferred_conversions: Mutex::new(prepared.layout.deferred.clone()),
            layout: prepared.layout,
            root_months: Mutex::new(HashMap::new()),
            cwd: cwd.canonicalize().unwrap_or_else(|_| cwd.to_owned()),
            locations: Mutex::new(HashMap::new()),
            trees: Mutex::new(HashMap::new()),
            tree_locks: Mutex::new(HashMap::new()),
            pending_loads: Mutex::new(PendingLoads::default()),
            residency: Mutex::new(SessionResidency::default()),
            ownership: Mutex::new(OwnershipState::default()),
            adoption_locks: Mutex::new(HashMap::new()),
            publish_locks: Mutex::new(HashMap::new()),
            reopen_gates: Mutex::new(HashMap::new()),
            conversion_gates: Mutex::new(HashMap::new()),
            mutation: RwLock::new(()),
            busy_sessions: Mutex::new(HashSet::new()),
            session_released: Condvar::new(),
            tree_publish_locks: Mutex::new(HashMap::new()),
            index_locks: Mutex::new(HashMap::new()),
            subscribers: Mutex::new(HashMap::new()),
            publications: publication::Publications::default(),
            index_changes: tokio::sync::broadcast::channel(INDEX_CHANGE_CAPACITY).0,
            live_waiting: Mutex::default(),
            agent_missing: Mutex::default(),
            needs_you: needs_you::NeedsYouSessions::default(),
            cache_compactions: Mutex::default(),
            wake_delays: Mutex::default(),
            reported_queues: Mutex::default(),
            reported_subagents: Mutex::default(),
            quiet: Mutex::default(),
            unread: marks::MarkedSessions::open(data_root, marks::UNREAD_FILE, "unread sessions"),
            pinned: marks::MarkedSessions::open(data_root, marks::PINNED_FILE, "pinned sessions"),
            read_only_logs: Mutex::new(ReadOnlyLogs::default()),
            read_only_parses: Mutex::new(HashMap::new()),
            acp_subagents: Mutex::new(HashMap::new()),
            page_indexes: Mutex::default(),
            archives: Mutex::new(HashMap::new()),
            archive_reads: Mutex::new(HashMap::new()),
            root_archive_members: Mutex::new(None),
            views: Mutex::new(HashMap::new()),
            reviewers: reviewer::ReviewerLogs::default(),
            closed: AtomicBool::new(false),
            #[cfg(any(test, feature = "test-support"))]
            eviction_transition_hook: Mutex::new(None),
            #[cfg(any(test, feature = "test-support"))]
            publish_hook: Mutex::new(None),
            #[cfg(any(test, feature = "test-support"))]
            log_opens: Mutex::new(HashMap::new()),
            #[cfg(any(test, feature = "test-support"))]
            index_writes: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(any(test, feature = "test-support"))]
            archive_index_reads: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(any(test, feature = "test-support"))]
            tree_load_read_hook: TreeLoadReadHook::default(),
            #[cfg(any(test, feature = "test-support"))]
            reopen_parsed_hook: TreeLoadReadHook::default(),
            #[cfg(any(test, feature = "test-support"))]
            state_write_hook: TreeLoadReadHook::default(),
        });
        // A deletion that stopped after moving its tree aside may not have
        // journaled itself.
        for root in prepared.deleted {
            store.journal_deleted(root);
        }
        // Opening reads no session: roots are listed from the activity
        // journals and every tree loads on first use (tree-local sessions,
        // B1).
        Ok(store)
    }

    /// The data root this store was opened against.
    #[must_use]
    pub fn data_root(&self) -> &Path {
        &self.data_root
    }

    /// The trees the start left in an older history format for the
    /// background to convert, and not converted yet.
    #[must_use]
    pub fn deferred_conversions(&self) -> Vec<PendingTree> {
        self.deferred_conversions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Converts the trees the start left in an older history format
    /// ([`StoreLayout::deferred`]), newest first, a few at a time on threads
    /// of its own, showing its progress on `board` without holding the
    /// daemon's readiness. A tree this process took meanwhile was converted
    /// as it was taken and is skipped. `layout.json` follows as trees
    /// finish, so a restart picks up where this stopped. Returns at once;
    /// the threads stop when the store closes.
    pub fn start_deferred_conversion(self: &Arc<Self>, board: &crate::status::StatusBoard) {
        let mut trees = self.deferred_conversions();
        if trees.is_empty() {
            return;
        }
        // Newest first: session ids are time-ordered.
        trees.sort_by_key(|tree| std::cmp::Reverse(tree.root_session_id));
        let store = Arc::downgrade(self);
        let board = board.clone();
        let spawned = std::thread::Builder::new()
            .name("cookie-history-conversion".into())
            .spawn(move || {
                let task = board.start(
                    format!(
                        "Converting older sessions to history format {}",
                        cookie_agent_protocol::CONVERTED_HISTORY_FORMAT
                    ),
                    false,
                );
                task.set_total(trees.len() as u64, "trees");
                let started = Instant::now();
                let next = std::sync::atomic::AtomicUsize::new(0);
                let converted = std::sync::atomic::AtomicUsize::new(0);
                std::thread::scope(|scope| {
                    for _ in 0..BACKGROUND_CONVERSION_THREADS.min(trees.len()) {
                        scope.spawn(|| {
                            loop {
                                let index = next.fetch_add(1, Ordering::Relaxed);
                                let Some(tree) = trees.get(index) else {
                                    break;
                                };
                                let Some(store) = store.upgrade() else {
                                    break;
                                };
                                if store.ensure_open().is_err() {
                                    break;
                                }
                                task.set_detail(Some(tree.path.clone()));
                                match store.convert_deferred_tree(tree) {
                                    Ok(true) => {
                                        converted.fetch_add(1, Ordering::Relaxed);
                                    }
                                    Ok(false) => {}
                                    Err(error) => eprintln!(
                                        "cookie-agent: session tree {} is left for the next \
                                         start to convert: {error}",
                                        tree.root_session_id
                                    ),
                                }
                                task.advance(1);
                            }
                        });
                    }
                });
                eprintln!(
                    "cookie-agent: converted {} older session tree(s) in the background in {:.1?}",
                    converted.load(Ordering::Relaxed),
                    started.elapsed()
                );
            });
        if let Err(error) = spawned {
            eprintln!("cookie-agent: background history conversion did not start: {error}");
        }
    }

    /// Converts one deferred tree unless this process holds it already, then
    /// drops it from the deferred list and `layout.json`. Returns whether a
    /// log changed; an error keeps it listed for the next start.
    fn convert_deferred_tree(&self, tree: &PendingTree) -> Result<bool, String> {
        let root = tree.root_session_id;
        let converted = {
            let gate = keyed_gate(&self.conversion_gates, root);
            let _converting = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let held = matches!(
                self.ownership
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .trees
                    .get(&root),
                Some(held) if !matches!(held, TreeOwnership::Foreign)
            );
            let dir = self.sessions_dir.join(&tree.path);
            if held || !dir.is_dir() {
                false
            } else {
                layout::convert_in_place(&self.sessions_dir, &layout::OldTree { root, dir })?
            }
        };
        self.forget_deferred_conversion(root);
        Ok(converted)
    }

    /// Drops `root` from the deferred conversions and rewrites
    /// `layout.json` without it.
    fn forget_deferred_conversion(&self, root: SessionId) {
        let mut deferred = self
            .deferred_conversions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        deferred.retain(|tree| tree.root_session_id != root);
        // Every few trees and at the end: the next start converts what a
        // stale list still names again, finding it current.
        if !deferred.len().is_multiple_of(16) {
            return;
        }
        let layout = StoreLayout::current(self.layout.pending.clone(), deferred.clone());
        // Written under the list's lock, so the file never goes back to an
        // older list. A failed write only converts the tree's logs again,
        // finding them current, at the next start.
        if let Err(error) = layout::write_layout(&self.sessions_dir, &layout) {
            eprintln!("cookie-agent: layout.json was not updated after a conversion: {error}");
        }
    }

    /// The trees a migration left in their old folders, with why.
    #[must_use]
    pub fn pending_trees(&self) -> &[PendingTree] {
        &self.layout.pending
    }

    /// Path of `id`'s session directory for a known placement.
    /// Test-only: where a root session of this store keeps its files.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn root_dir_for_test(&self, id: SessionId) -> PathBuf {
        self.path_for(SessionLocation::Root, id)
    }

    fn path_for(&self, location: SessionLocation, id: SessionId) -> PathBuf {
        match location {
            SessionLocation::Root => self.root_path(id),
            SessionLocation::Child { root } => self
                .root_path(root)
                .join(SUBAGENTS_DIR)
                .join(id.to_string()),
        }
    }

    /// The folder of the root `id`: `<yyyy-mm>/<id>` for the month of a
    /// UUIDv7 id. Any other id's month is the folder found holding it, or
    /// this month for one created now, and is remembered.
    fn root_path(&self, id: SessionId) -> PathBuf {
        let month = Month::of_id(id).unwrap_or_else(|| {
            let mut months = self
                .root_months
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(month) = months.get(&id) {
                return *month;
            }
            match layout::find_root_month(&self.sessions_dir, id) {
                Some(month) => {
                    months.insert(id, month);
                    month
                }
                None => Month::of(jiff::Timestamp::now()),
            }
        });
        self.sessions_dir
            .join(month.to_string())
            .join(id.to_string())
    }

    /// Fixes the month of a new root whose id is not a UUIDv7, so its folder
    /// stays where it was created.
    fn place_new_root(&self, id: SessionId) {
        if Month::of_id(id).is_none() {
            self.root_months
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .entry(id)
                .or_insert_with(|| Month::of(jiff::Timestamp::now()));
        }
    }

    #[must_use]
    fn cached_location(&self, id: SessionId) -> Option<SessionLocation> {
        self.locations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&id)
            .copied()
    }

    fn record_location(&self, id: SessionId, location: SessionLocation) {
        self.locations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(id, location);
    }

    /// Root of the tree `id` belongs to (`id` itself for a root session).
    /// Unknown children are located on disk first, so the answer is
    /// disk-accurate — it decides which `owner.lock` guards the session.
    pub fn root_of(&self, id: SessionId) -> Result<SessionId, SessionError> {
        match self.resolve_dir(id) {
            Ok(_) => {}
            Err(SessionError::Archived(_)) => {
                return self
                    .archived_location(id)
                    .map(|at| at.root)
                    .ok_or(SessionError::Missing(id));
            }
            Err(error) => return Err(error),
        }
        Ok(self
            .cached_location(id)
            .and_then(SessionLocation::root_of)
            .unwrap_or(id))
    }

    /// The root of `id`'s tree: from the caches when they know it, which
    /// they do for every session resident or prepared for writing, and
    /// otherwise by locating it on disk. A session nobody can locate is its
    /// own root.
    pub fn tree_root(&self, id: SessionId) -> SessionId {
        if let Some(root) = self.parent_root_of(id) {
            return root;
        }
        if let Some(SessionLocation::Root) = self.cached_location(id) {
            return id;
        }
        self.root_of(id).unwrap_or(id)
    }

    /// Directory whose `owner.lock` guards the tree rooted at `root`.
    fn tree_root_dir(&self, root: SessionId) -> PathBuf {
        self.path_for(SessionLocation::Root, root)
    }

    /// Resolves the on-disk directory of `id` by placement (§2.2).
    pub fn resolve_dir(&self, id: SessionId) -> Result<PathBuf, SessionError> {
        if let Some(location) = self.cached_location(id) {
            return Ok(self.path_for(location, id));
        }
        let root_dir = self.root_path(id);
        // The archive has been renamed but the unpacked root may not yet
        // have reached its final name. Neither normal lookup finds it.
        if !root_dir.is_dir() && !self.is_archived_root(id) {
            self.recover_root_restore(id, &root_dir)?;
        }
        if root_dir.is_dir() {
            // An archive that committed while its folder stayed (a crash, or
            // a folder in use) is archived: the folder goes now.
            if self.is_archived_root(id)
                && let Some(month_dir) = root_dir.parent()
            {
                archive::recover_dir(month_dir);
                return Err(SessionError::Archived(id));
            }
            self.record_location(id, SessionLocation::Root);
            return Ok(root_dir);
        }
        if let Some(root) = self.locate_child(id) {
            // A folder an archive committed for is gone once the tree's
            // archives are looked at.
            if self.archived_in(root, id).is_some() {
                return Err(SessionError::Archived(id));
            }
            self.record_location(id, SessionLocation::Child { root });
            return Ok(self.path_for(SessionLocation::Child { root }, id));
        }
        if self.archived_location(id).is_some() {
            return Err(SessionError::Archived(id));
        }
        Err(SessionError::Missing(id))
    }

    /// Direct-address locate for an unknown child: stat each root's
    /// `subagents/<id>/metadata`, month by month from the child's own month
    /// backwards, since a child is created after its root; the later months
    /// only then. Paid once per unknown child before `locations` caches the
    /// answer.
    fn locate_child(&self, id: SessionId) -> Option<SessionId> {
        let months = layout::month_dirs(&self.sessions_dir);
        let own = Month::of_id(id);
        let (earlier, later): (Vec<Month>, Vec<Month>) = months
            .into_iter()
            .partition(|month| own.is_none_or(|own| *month <= own));
        earlier.into_iter().rev().chain(later).find_map(|month| {
            let month_dir = self.sessions_dir.join(month.to_string());
            layout::month_root_ids(&self.sessions_dir, month)
                .into_iter()
                .find(|root| {
                    month_dir
                        .join(root.to_string())
                        .join(SUBAGENTS_DIR)
                        .join(id.to_string())
                        .join(SESSION_META_FILE)
                        .exists()
                })
        })
    }

    /// Single source of truth for where a *new* session is created (§2.2).
    fn placement_for(&self, origin: &SessionOrigin) -> SessionLocation {
        match origin {
            SessionOrigin::Root => SessionLocation::Root,
            SessionOrigin::Delegated {
                root_session_id, ..
            } => SessionLocation::Child {
                root: *root_session_id,
            },
        }
    }

    /// Origin carried by a creation payload, which decides placement.
    fn creation_origin(creation: &EventPayload) -> Option<SessionOrigin> {
        match creation {
            EventPayload::SessionCreated { origin, .. } => Some(origin.clone()),
            _ => None,
        }
    }

    /// Directory a session's metadata cache lives in, plus its placement.
    fn dir_for_placement(&self, location: SessionLocation, id: SessionId) -> PathBuf {
        self.path_for(location, id)
    }

    /// Moves a fully prepared session directory into its published location.
    ///
    /// A root's directory can already exist as a placement scaffold: a child
    /// created while the root was still buffered is filed under `<root>/subagents/`
    /// which brings `<root>` into being before the root itself publishes. The
    /// scaffold can hold the shared blob directory and artifact candidate queue
    /// too; the prepared files are merged into those. Anything else present —
    /// another file, a foreign directory,
    /// or an empty directory that is not a scaffold at all — means the location is
    /// genuinely taken and the publish fails closed instead of replacing bytes
    /// another writer owns (D6, review L11).
    ///
    /// The whole decision runs under this session's publish gate and is
    /// revalidated there, so a second publisher of the same id cannot interleave
    /// between the check and the moves; a name that appeared in the destination in
    /// between is rejected rather than renamed over.
    fn publish_prepared_dir(
        &self,
        temporary: &Path,
        final_dir: &Path,
        session_id: SessionId,
    ) -> Result<(), SessionError> {
        let gate = self.publish_gate(session_id);
        let _publishing = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if !final_dir.exists() {
            return fs::rename(temporary, final_dir).map_err(|source| SessionError::Io {
                path: final_dir.to_owned(),
                source,
            });
        }
        let existing = scaffold_listing(final_dir)?.unwrap_or_default();
        let merged_scaffold = !existing.is_empty()
            && existing.iter().all(|entry| {
                let name = entry.file_name();
                entry.file_type().is_ok_and(|kind| {
                    (name == SUBAGENTS_DIR
                        || name == BLOBS_DIR
                        || name == artifact_cleanup::CANDIDATES_DIR)
                        && kind.is_dir()
                        || crate::events::artifact_refs::is_unresolved_scaffold_entry(
                            &name,
                            kind.is_file(),
                        )
                })
            });
        if !final_dir.is_dir() || !merged_scaffold {
            return Err(SessionError::SessionLocked(session_id));
        }
        crate::events::artifact_refs::merge_staged_unresolved(temporary, final_dir).map_err(
            |source| SessionError::Io {
                path: final_dir.to_owned(),
                source,
            },
        )?;
        let mut prepared = scaffold_listing(temporary)?.ok_or(SessionError::Io {
            path: temporary.to_owned(),
            source: std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "prepared session directory vanished",
            ),
        })?;
        // A merged scaffold cannot be replaced as a directory. Durably move
        // the ownership sidecars and blobs before exposing the event file.
        prepared.sort_by_key(|entry| entry.file_name() == EVENTS_FILE);
        for entry in &prepared {
            if entry.file_name() == EVENTS_FILE {
                fsync_directory(final_dir)?;
            }
            let destination = final_dir.join(entry.file_name());
            // Blobs and candidate marks share the tree's folders. Both use
            // the content address, so an entry already there is it.
            if (entry.file_name() == BLOBS_DIR
                || entry.file_name() == artifact_cleanup::CANDIDATES_DIR)
                && destination.is_dir()
            {
                merge_blobs(&entry.path(), &destination)?;
                continue;
            }
            // Never rename over a name another writer created in the meantime.
            if destination.symlink_metadata().is_ok() {
                return Err(SessionError::SessionLocked(session_id));
            }
            fs::rename(entry.path(), &destination).map_err(|source| SessionError::Io {
                path: destination,
                source,
            })?;
        }
        fs::remove_dir(temporary).map_err(|source| SessionError::Io {
            path: temporary.to_owned(),
            source,
        })?;
        // The entries that changed live in `final_dir` itself, so that is the
        // directory to sync before the session becomes visible: syncing the
        // parent again would prove nothing about the merged files.
        fsync_directory(final_dir)?;
        Ok(())
    }

    /// Process-serial gate for one session's publication.
    fn publish_gate(&self, session_id: SessionId) -> Arc<Mutex<()>> {
        keyed_gate(&self.publish_locks, session_id)
    }

    /// Directory a new session directory is renamed into (must share the
    /// filesystem with its temporary sibling): a root's month folder, made
    /// durable when this is its first root, or the root's `subagents/`.
    fn publish_parent_for(
        &self,
        location: SessionLocation,
        id: SessionId,
    ) -> Result<PathBuf, SessionError> {
        match location {
            SessionLocation::Root => {
                let root_dir = self.root_path(id);
                let month_dir = root_dir.parent().unwrap_or(&self.sessions_dir).to_owned();
                if !month_dir.is_dir() {
                    #[cfg(unix)]
                    create_unix_session_directory_all(&month_dir)?;
                    #[cfg(windows)]
                    create_windows_session_directory(&month_dir)?;
                    fsync_directory(&self.sessions_dir)?;
                }
                Ok(month_dir)
            }
            SessionLocation::Child { root } => self.ensure_subagents_dir(root),
        }
    }

    /// Ensure a root's `subagents/` directory exists, returning it.
    fn ensure_subagents_dir(&self, root: SessionId) -> Result<PathBuf, SessionError> {
        let dir = self.root_path(root).join(SUBAGENTS_DIR);
        if !dir.exists() {
            #[cfg(unix)]
            create_unix_session_directory_all(&dir)?;
            #[cfg(windows)]
            create_windows_session_directory(&dir)?;
        }
        Ok(dir)
    }

    pub fn create(
        &self,
        session_id: SessionId,
        origin: cookie_agent_protocol::EventOrigin,
        creation: EventPayload,
    ) -> Result<Arc<EventLog>, SessionError> {
        self.create_with_status(session_id, origin, creation)
            .map(|(log, _)| log)
    }

    /// Creates a session atomically and reports whether this caller won creation.
    pub fn create_with_status(
        &self,
        session_id: SessionId,
        origin: cookie_agent_protocol::EventOrigin,
        creation: EventPayload,
    ) -> Result<(Arc<EventLog>, bool), SessionError> {
        self.create_with_initial(session_id, origin, creation, Vec::new())
    }

    /// [`Self::create_with_status`] that writes `initial` (the session's
    /// runtime attachments) in the same append as `creation`.
    pub fn create_with_initial(
        &self,
        session_id: SessionId,
        origin: cookie_agent_protocol::EventOrigin,
        creation: EventPayload,
        initial: Vec<EventPayload>,
    ) -> Result<(Arc<EventLog>, bool), SessionError> {
        let _mutation = self.lock_mutation();
        self.ensure_open()?;
        if let Some(existing) = self
            .residency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .resident
            .get(&session_id)
            .cloned()
        {
            return Ok((existing.log.clone(), false));
        }
        let creation_origin = Self::creation_origin(&creation).unwrap_or(SessionOrigin::Root);
        let location = self.placement_for(&creation_origin);
        if location == SessionLocation::Root {
            self.place_new_root(session_id);
        }
        self.record_location(session_id, location);
        let final_dir = self.dir_for_placement(location, session_id);
        if final_dir.exists() {
            return Err(SessionError::SessionLocked(session_id));
        }
        // A new root opens its own tree, unlocked until it publishes. A child
        // joins its root's tree and writes under that tree's authority, so the
        // tree has to be held here before the child's log exists at all.
        let root = location.root_of().unwrap_or(session_id);
        let (capability, opened_tree) = match location {
            SessionLocation::Root => {
                let authority = WriteAuthority::new();
                (authority.capability(), Some(authority))
            }
            SessionLocation::Child { .. } => (self.tree_capability(root, session_id)?, None),
        };
        let log = EventLog::create_buffered_owned(
            final_dir.join(EVENTS_FILE),
            session_id,
            origin,
            creation,
            initial,
            capability,
        )?;
        let result = Arc::new(projection(log.clone())?);
        let created_meta = result.meta.clone();
        {
            let mut ownership = self
                .ownership
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(authority) = opened_tree {
                ownership
                    .trees
                    .insert(root, TreeOwnership::PendingPublish { authority });
            }
            ownership.writable.insert(session_id, root);
        }
        {
            let mut residency = self
                .residency
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            residency.resident.insert(session_id, result);
            residency.evicted.remove(&session_id);
        }
        self.note_placed_child(&location, &creation_origin, session_id);
        self.notify_upserted(&created_meta);
        Ok((log, true))
    }

    pub fn get(&self, id: SessionId) -> Result<Arc<SessionProjection>, SessionError> {
        // Completing the tree comes first, *before* the resident fast path: a
        // session created or adopted in this process is resident from a moment
        // when its root's products did not exist yet, and serving it from the
        // cache would hide the load that has to run (review L5).
        self.ensure_tree_for(id)?;
        if let Some(session) = self.get_resident(id) {
            return Ok(session);
        }
        if self.is_owned(id) {
            return self.reopen_owned(id);
        }
        self.open_snapshot(id, true)
    }

    /// `id`'s metadata, read without its log when that can be told apart from
    /// what the log would say: a session in memory, or the `metadata` file of
    /// one nobody has written since. Anything else takes [`Self::get`]'s full
    /// load, and so does a file from before metadata listed `attachments`,
    /// when the session's are only in its log.
    pub fn meta(&self, id: SessionId) -> Result<SessionMeta, SessionError> {
        if let Some(session) = self.get_resident(id) {
            return Ok(session.meta.clone());
        }
        if self.summary_cache_is_current(id)
            && let Some(summary) = self.cached_summary(id)
            && !summary.meta.attachments.is_empty()
        {
            return Ok(summary.meta);
        }
        if let Some(meta) = self
            .resolve_dir(id)
            .ok()
            .and_then(|directory| settled_meta(&directory))
        {
            return Ok(meta);
        }
        self.get(id).map(|session| session.metadata())
    }

    /// Read a session without completing its tree first.
    ///
    /// Startup passes need a session's own log for bookkeeping; going through
    /// [`Self::get`] would put child reads back on the startup path (§4.1.1).
    pub fn get_log_only(&self, id: SessionId) -> Result<Arc<SessionProjection>, SessionError> {
        if let Some(session) = self.get_resident(id) {
            return Ok(session);
        }
        if self.is_owned(id) {
            return self.reopen_owned(id);
        }
        self.open_snapshot(id, true)
    }

    /// The event log of `id`, with the same tree and residency semantics as
    /// [`Self::get`] but without touching the projection.
    pub fn log(&self, id: SessionId) -> Result<Arc<EventLog>, SessionError> {
        self.ensure_tree_for(id)?;
        let resident = self
            .residency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .resident
            .get(&id)
            .map(|session| session.log.clone());
        match resident {
            Some(log) => Ok(log),
            None => Ok(self.get(id)?.log.clone()),
        }
    }

    /// Where `id` sits in its tree.
    pub fn origin(&self, id: SessionId) -> Result<SessionOrigin, SessionError> {
        Ok(self.get(id)?.meta.origin.clone())
    }

    #[must_use]
    pub fn get_resident(&self, id: SessionId) -> Option<Arc<SessionProjection>> {
        self.residency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .resident
            .get(&id)
            .cloned()
    }

    /// `id`'s log to read, without paging an owned dormant session back in: the
    /// resident one, or a parsed read-only copy.
    pub fn readable_log(&self, id: SessionId) -> Result<Arc<EventLog>, SessionError> {
        if let Some(session) = self.get_resident(id) {
            return Ok(session.log.clone());
        }
        let path = self.resolve_dir(id)?.join(EVENTS_FILE);
        self.read_only_log(id, path)
    }

    /// Whether `id` is an ACP agent's own subagent. Its first records say so
    /// for good, so its `metadata` answers however far its log has moved on;
    /// only one that says nothing of it has its log read, once.
    pub fn is_acp_subagent(&self, id: SessionId) -> bool {
        if let Some(session) = self.get_resident(id) {
            return session.log.is_acp_subagent();
        }
        let known = self
            .acp_subagents
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&id)
            .copied();
        if let Some(acp) = known {
            return acp;
        }
        let Some(acp) = self
            .resolve_dir(id)
            .ok()
            .and_then(|directory| cache::saved_acp_subagent(&directory))
            .or_else(|| self.readable_log(id).ok().map(|log| log.is_acp_subagent()))
        else {
            return false;
        };
        self.acp_subagents
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(id, acp);
        acp
    }

    /// A parsed read-only copy of `id`'s log at `path`, kept while the file
    /// is unchanged so repeated reads of a session this process does not own
    /// parse it once.
    fn read_only_log(&self, id: SessionId, path: PathBuf) -> Result<Arc<EventLog>, SessionError> {
        self.read_only_log_noted(id, path, true)
    }

    /// [`Self::read_only_log`]; `noted` false leaves a parse out of the
    /// test-only open count, for one that stands in for the owned open an
    /// adoption would otherwise do.
    fn read_only_log_noted(
        &self,
        id: SessionId,
        path: PathBuf,
        noted: bool,
    ) -> Result<Arc<EventLog>, SessionError> {
        // One parse per log: a tree load's, a subscriber's, and an adoption's
        // head start reading the same cold log at once would each take seconds.
        let gate = keyed_gate(&self.read_only_parses, id);
        let log = {
            let _parsing = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            self.parse_read_only_log(id, path, noted)
        };
        drop(gate);
        release_gate(&self.read_only_parses, id);
        log
    }

    /// [`Self::read_only_log_noted`] under its parse gate: the cached parse
    /// when the file has not changed since, else a new one.
    fn parse_read_only_log(
        &self,
        id: SessionId,
        path: PathBuf,
        noted: bool,
    ) -> Result<Arc<EventLog>, SessionError> {
        let fingerprint = log_stamp(&path)?;
        if let Some(stamp) = &fingerprint
            && let Some(log) = self
                .read_only_logs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(id, stamp, Instant::now())
        {
            return Ok(log);
        }
        // Parse outside the cache lock: a large log takes seconds.
        if noted {
            self.note_log_open(id);
        }
        let child_stamp = if self.is_filed_child(id) {
            child_recovery::stamp(&path)
        } else {
            None
        };
        let log = EventLog::open_read_only(path, id)?;
        let child_stamp =
            child_stamp.filter(|stamp| child_recovery::stamp(log.path()).as_ref() == Some(stamp));
        if let Some(fingerprint) = fingerprint
            && log_stamp(log.path()).ok().flatten().as_ref() == Some(&fingerprint)
        {
            self.save_read_only_state(id, &log);
            self.read_only_logs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(ReadOnlyLog {
                    id,
                    fingerprint,
                    child_stamp,
                    log: log.clone(),
                    used: Instant::now(),
                });
        }
        Ok(log)
    }

    /// Drops the parsed read-only logs nothing has read for a while.
    pub fn prune_read_only_logs(&self) {
        self.page_indexes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|index| index.created.elapsed() < READ_ONLY_LOG_IDLE);
        self.read_only_logs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .prune(Instant::now(), READ_ONLY_LOG_IDLE);
    }

    /// Opens `id`'s log at `path` for writing. A read-only parse of the same
    /// file — a resume reads the root during its tree load first — is taken
    /// over instead of parsing the file again when the file has not changed
    /// since. The caller holds the tree's lock, so nothing else writes it.
    fn open_owned_log(
        &self,
        id: SessionId,
        path: PathBuf,
        capability: WriteCapability,
    ) -> Result<Arc<EventLog>, EventLogError> {
        {
            // Reopening an evicted session parses outside mutation, but an
            // ownership redo changes the log and must exclude the janitor.
            let _mutation = self.lock_session(id);
            crate::events::artifact_owners::recover_if_pending(&path)?;
        }
        let parsed = log_stamp(&path).ok().flatten().and_then(|fingerprint| {
            self.read_only_logs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take(id, &fingerprint)
        });
        let parsed = parsed.and_then(|entry| {
            if let Some(before) = entry.child_stamp
                && let Some(after) = child_recovery::stamp(&path)
                && before != after
            {
                return None;
            }
            entry.log.owned_from_read_only(capability.clone())
        });
        let log = match parsed {
            Some(owned) => owned,
            None => EventLog::open_owned(path, id, capability)?,
        };
        // What a crash left of writing the session's caches.
        if let Some(directory) = log.path().parent() {
            sweep_cache_temporaries(
                directory,
                &[
                    STATE_FILE,
                    view::VIEW_FILE,
                    SESSION_META_FILE,
                    SETTINGS_FILE,
                    child_recovery::FILE,
                    "artifact-owners",
                ],
            );
        }
        Ok(log)
    }

    /// Arc clone of the resident log plus its persistence flag, without
    /// cloning the whole projection. Used by the append hot path, which only
    /// needs the log and the `first_user_message` gate.
    fn resident_log(&self, id: SessionId) -> Result<(Arc<EventLog>, bool), SessionError> {
        let log = self
            .residency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .resident
            .get(&id)
            .map(|session| session.log.clone());
        match log {
            Some(log) => {
                let persisted = log.is_persisted();
                Ok((log, persisted))
            }
            None => {
                let session = self.get(id)?;
                let persisted = session.log.is_persisted();
                Ok((session.log.clone(), persisted))
            }
        }
    }

    /// Makes the evicted session `id`, which this process owns, resident
    /// again. The log is parsed and folded without any store lock, so a
    /// large log holds up no other session's writes; the session's slot is
    /// taken only to install the result, unless another reopen installed one
    /// meanwhile (store locks and durability, section 4.4). Cold reopens of
    /// one session take turns, so nothing writes the file while it is
    /// parsed: only a resident session is appended to.
    fn reopen_owned(&self, id: SessionId) -> Result<Arc<SessionProjection>, SessionError> {
        let gate = keyed_gate(&self.reopen_gates, id);
        let _reopening = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(session) = self.get_resident(id) {
            return Ok(session);
        }
        let session_dir = self.resolve_dir(id)?;
        if !session_dir.is_dir() {
            return Err(SessionError::Missing(id));
        }
        let capability = self.write_capability(id, false)?;
        // A subscriber's read-only parse in flight is taken over, not repeated.
        // Outside every store lock, unlike an adoption's open.
        drop(
            keyed_gate(&self.read_only_parses, id)
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        release_gate(&self.read_only_parses, id);
        self.note_log_open(id);
        let path = session_dir.join(EVENTS_FILE);
        let child_stamp = if self.is_filed_child(id) {
            child_recovery::stamp(&path)
        } else {
            None
        };
        let log = self.open_owned_log(id, path, capability)?;
        let mut reopened = projection(log)?;
        #[cfg(any(test, feature = "test-support"))]
        {
            let hook = self
                .reopen_parsed_hook
                .0
                .lock()
                .expect("hook lock poisoned")
                .clone();
            if let Some(hook) = hook {
                hook(id);
            }
        }
        let _mutation = self.lock_session(id);
        // Deleted, or released with the store, while it was parsed.
        self.ensure_open()?;
        let capability = self.write_capability(id, false)?;
        if !session_dir.is_dir() {
            return Err(SessionError::Missing(id));
        }
        if let Some(session) = self.get_resident(id) {
            return Ok(session);
        }
        let raised = self.raise_history_format(id, &mut reopened, &capability)?;
        self.publish_raised(id, raised, &reopened.meta);
        let reopened = Arc::new(reopened);
        let child_stamp = child_stamp
            .filter(|stamp| child_recovery::stamp(reopened.log.path()).as_ref() == Some(stamp));
        let mut residency = self
            .residency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(session) = residency.resident.get(&id) {
            return Ok(Arc::clone(session));
        }
        residency.resident.insert(id, reopened.clone());
        residency.evicted.remove(&id);
        drop(residency);
        if let Some(expected) = child_stamp {
            self.refresh_reopened_child_recovery(&reopened, expected);
        }
        Ok(reopened)
    }

    /// Whether [`Self::prepare_write`] has nothing to do: the session is in
    /// memory and its tree loaded, the case of nearly every command. It takes
    /// no IO, so a caller can leave the async worker only when it is false.
    pub fn write_is_prepared(&self, id: SessionId) -> bool {
        !self.tree_load_pending_for(id) && self.get_resident(id).is_some()
    }

    /// The heavy part of opening `id` for writing, done before any store
    /// lock: completing its tree, reopening it when this process owns it but
    /// evicted it, and otherwise parsing its log read-only, which the
    /// adoption under the lock takes over while the file is unchanged. That
    /// parse is only a head start: its failure is left to the adoption.
    pub fn prepare_write(&self, id: SessionId) -> Result<(), SessionError> {
        if self.write_is_prepared(id) {
            return Ok(());
        }
        self.ensure_tree_for(id)?;
        if self.get_resident(id).is_some() {
            return Ok(());
        }
        if self.is_owned(id) {
            return self.reopen_owned(id).map(drop);
        }
        if let Ok(session_dir) = self.resolve_dir(id)
            && session_dir.is_dir()
        {
            // In place of the adoption's own parse, so not counted as
            // another open.
            let _ = self.read_only_log_noted(id, session_dir.join(EVENTS_FILE), false);
        }
        Ok(())
    }

    /// Test-only seam: fires when a cold reopen parsed and folded a log,
    /// before it takes any store lock.
    #[cfg(any(test, feature = "test-support"))]
    pub fn install_reopen_parsed_hook_for_test(
        &self,
        hook: impl Fn(SessionId) + Send + Sync + 'static,
    ) {
        *self
            .reopen_parsed_hook
            .0
            .lock()
            .expect("hook lock poisoned") = Some(Arc::new(hook));
    }

    /// Test-only seam: fires once, the next time a session's `state.json` was
    /// taken from its log and is about to be written, with no lock held.
    #[cfg(any(test, feature = "test-support"))]
    pub fn install_state_write_hook_for_test(
        &self,
        hook: impl Fn(SessionId) + Send + Sync + 'static,
    ) {
        *self.state_write_hook.0.lock().expect("hook lock poisoned") = Some(Arc::new(hook));
    }

    /// Test-only: runs `hold` with the store's mutation lock held
    /// exclusively, as a structural change does.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_mutation_held_for_test<R>(&self, hold: impl FnOnce() -> R) -> R {
        let _mutation = self.lock_mutation();
        hold()
    }

    /// Test-only: whether nobody holds the store's mutation lock in either
    /// mode.
    #[cfg(any(test, feature = "test-support"))]
    pub fn mutation_lock_is_free_for_test(&self) -> bool {
        self.mutation.try_write().is_ok()
    }

    /// Reads and folds one session log without making it resident.
    ///
    /// `direct` marks a read the caller asked for by session id (a `get` or a
    /// direct-address child access). Child logs are otherwise only legal inside
    /// [`Self::load_tree`], and a debug build asserts that invariant so hidden
    /// child loads show up in CI instead of in startup profiles (§3.2.3, §3.3).
    fn open_snapshot(
        &self,
        id: SessionId,
        direct: bool,
    ) -> Result<Arc<SessionProjection>, SessionError> {
        debug_assert!(
            direct || TreeLoadReads::active() || !self.is_filed_child(id),
            "child log {id} opened outside a tree load"
        );
        let session_dir = self.resolve_dir(id)?;
        if !session_dir.is_dir() {
            return Err(SessionError::Missing(id));
        }
        let path = session_dir.join(EVENTS_FILE);
        // A direct read may repeat for as long as another process owns the
        // session; tree loads read each member once and bypass the cache.
        let log = if direct {
            self.read_only_log(id, path)?
        } else {
            self.note_log_open(id);
            let log = EventLog::open_read_only(path, id)?;
            self.save_read_only_state(id, &log);
            log
        };
        let snapshot = projection(log)?;
        self.residency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .evicted
            .insert(id, summary_from_projection(&snapshot));
        Ok(Arc::new(snapshot))
    }

    /// Takes the store's mutation lock exclusively, noting the holder on this
    /// thread. Structural changes take it this way: creating, forking,
    /// adopting, evicting, deleting and publishing sessions, installing a tree
    /// load, and releasing ownership. It waits for every session-scoped write
    /// in flight and keeps new ones out.
    ///
    /// Paths that already hold the lock in either mode must not start a lazy
    /// tree load: the load's install phase needs it exclusively, and waiting
    /// for another thread's tree load while holding it inverts the two
    /// (append, create, fork and `begin_write_locked` all reach `get` from
    /// inside a mutation).
    #[track_caller]
    fn lock_mutation(&self) -> MutationGuard<'_> {
        let store = self.store_key();
        let held = MUTATION_DEPTH.with(|depths| {
            depths
                .borrow()
                .get(&store)
                .map(|held| matches!(held, HeldMutation::Exclusive))
        });
        match held {
            Some(true) => return self.noop_guard(),
            Some(false) => panic!(
                "exclusive session-store mutation requested under a session-scoped one; \
                 the shared lock cannot be upgraded"
            ),
            None => {}
        }
        let guard = crate::timing::time(
            crate::timing::Meter::MutationExclusiveWait,
            || "a structural change of the session store".into(),
            || {
                self.mutation
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
            },
        );
        self.register_exclusive(guard)
    }

    #[track_caller]
    fn register_exclusive<'a>(
        &'a self,
        guard: std::sync::RwLockWriteGuard<'a, ()>,
    ) -> MutationGuard<'a> {
        let location = std::panic::Location::caller();
        let store = self.store_key();
        MUTATION_DEPTH.with(|depths| depths.borrow_mut().insert(store, HeldMutation::Exclusive));
        MutationGuard {
            store: self,
            exclusive: Some(guard),
            shared: None,
            session: None,
            registered: true,
            acquired: Some((std::time::Instant::now(), location)),
        }
    }

    /// Takes the store's mutation lock shared, plus `id`'s session slot. The
    /// writes of one session (appends, truncation, reopening it, registering a
    /// live tail) take it this way, so they stay ordered against each other
    /// and against structural changes while different sessions — a parent and
    /// its subagents — append and sync concurrently.
    #[track_caller]
    fn lock_session(&self, id: SessionId) -> MutationGuard<'_> {
        let location = std::panic::Location::caller();
        let store = self.store_key();
        // `None`: nothing held; `Some(true)`: already covered.
        let covered = MUTATION_DEPTH.with(|depths| match depths.borrow().get(&store) {
            None => None,
            Some(HeldMutation::Exclusive) => Some(true),
            Some(HeldMutation::Shared(sessions)) => Some(sessions.contains(&id)),
        });
        let shared = match covered {
            Some(true) => return self.noop_guard(),
            Some(false) => None,
            None => {
                let shared = crate::timing::time(
                    crate::timing::Meter::MutationSharedWait,
                    || format!("a write of session {id}"),
                    || {
                        self.mutation
                            .read()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                    },
                );
                MUTATION_DEPTH.with(|depths| {
                    depths
                        .borrow_mut()
                        .insert(store, HeldMutation::Shared(Vec::new()))
                });
                Some(shared)
            }
        };
        let registered = shared.is_some();
        crate::timing::time(
            crate::timing::Meter::SessionSlotWait,
            || format!("a write of session {id}"),
            || self.acquire_session_slot(id),
        );
        MUTATION_DEPTH.with(|depths| {
            if let Some(HeldMutation::Shared(sessions)) = depths.borrow_mut().get_mut(&store) {
                sessions.push(id);
            }
        });
        MutationGuard {
            store: self,
            exclusive: None,
            shared,
            session: Some(id),
            registered,
            acquired: Some((std::time::Instant::now(), location)),
        }
    }

    fn noop_guard(&self) -> MutationGuard<'_> {
        MutationGuard {
            store: self,
            exclusive: None,
            shared: None,
            session: None,
            registered: false,
            acquired: None,
        }
    }

    fn acquire_session_slot(&self, id: SessionId) {
        let mut busy = self
            .busy_sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while busy.contains(&id) {
            busy = self
                .session_released
                .wait(busy)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        busy.insert(id);
    }

    pub(super) fn release_session_slot(&self, id: SessionId) {
        self.busy_sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&id);
        self.session_released.notify_all();
    }

    /// Identity of this store for the per-store reentrancy counter. Unique while
    /// the store is alive, which is exactly the window any of its guards span.
    #[must_use]
    pub(super) fn store_key(&self) -> usize {
        std::ptr::from_ref(self).cast::<()>() as usize
    }

    #[must_use]
    fn mutation_held(&self) -> bool {
        let store = self.store_key();
        MUTATION_DEPTH.with(|depths| depths.borrow().contains_key(&store))
    }

    pub fn begin_write(&self, id: SessionId) -> Result<WriteOpen, SessionError> {
        // Fast path (store locks and durability, section 4.4): a session this
        // process owns, resident with its tree loaded, needs nothing from the
        // exclusive lock. Taking it anyway made every command wait for every
        // write in flight in every session, and, while it waited, every new
        // write wait behind it: one slow sync stalled the whole daemon.
        if self.write_is_prepared(id)
            && self.is_owned(id)
            && !self.child_recovery_backfill_pending(self.parent_root_of(id).unwrap_or(id))
        {
            self.ensure_open()?;
            return Ok(WriteOpen::AlreadyOwned);
        }
        loop {
            // The tree has to be complete before a session in it starts
            // writing, and the load cannot run under `mutation` (it installs
            // its own). A session this process owns is reopened, and one it
            // does not is parsed, before the lock too.
            self.prepare_write(id)?;
            let _mutation = self.lock_mutation();
            self.ensure_open()?;
            if self.is_owned(id) && self.get_resident(id).is_none() {
                // Evicted again since it was reopened: reopen it again
                // outside the lock rather than parse it under the lock.
                continue;
            }
            return self.begin_write_locked(id);
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn open_for_write(&self, id: SessionId) -> Result<Arc<SessionProjection>, SessionError> {
        let adoption_lock = self.adoption_lock(id);
        let _adoption = adoption_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.begin_write(id)? == WriteOpen::Adopting {
            self.commit_adoption(id)?;
        }
        self.get(id)
    }

    /// Capability of a tree this process already holds and has settled, for a
    /// session that is about to write inside it. This is how a child joins its
    /// root's authority instead of minting one of its own.
    fn tree_capability(
        &self,
        root: SessionId,
        id: SessionId,
    ) -> Result<WriteCapability, SessionError> {
        let ownership = self
            .ownership
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match ownership.trees.get(&root) {
            Some(tree) if tree.is_settled() => Ok(tree
                .authority()
                .expect("a settled tree has an authority")
                .capability()),
            _ => Err(SessionError::SessionLocked(id)),
        }
    }

    /// Makes sure this process holds the tree rooted at `root`, taking its lock
    /// when nobody holds it yet.
    ///
    /// Returns the capability every log in the tree writes under, plus the
    /// freshly taken lock when this call is the one that took it. The caller
    /// installs that lock only once the write it was taken for has actually
    /// succeeded, so a failure drops it and leaves the tree free.
    ///
    /// A cached `Foreign` classification is re-checked rather than believed: the
    /// owner may have exited since, exactly as the per-session classification
    /// was retried before.
    #[allow(clippy::type_complexity)]
    fn hold_tree(
        &self,
        root: SessionId,
        id: SessionId,
    ) -> Result<(WriteCapability, Option<(HeldLock, WriteAuthority)>), SessionError> {
        // A background conversion of this tree holds its lock while it runs:
        // wait for it rather than take the lock for another process's.
        let gate = keyed_gate(&self.conversion_gates, root);
        let _converting = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        {
            let ownership = self
                .ownership
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match ownership.trees.get(&root) {
                Some(TreeOwnership::Foreign) | None => {}
                Some(tree) => {
                    return Ok((
                        tree.authority()
                            .expect("a held tree has an authority")
                            .capability(),
                        None,
                    ));
                }
            }
        }
        let root_dir = self.tree_root_dir(root);
        let lock = match try_acquire(&root_dir) {
            Ok(SessionOwnership::Owned(lock)) => lock,
            Ok(SessionOwnership::Foreign) => {
                self.mark_tree_foreign(root);
                return Err(SessionError::SessionLocked(id));
            }
            // The lock could not be read or taken: that says nothing about
            // another process, so the caller gets the error itself, and the
            // next attempt tries the lock again.
            Err(source) => {
                return Err(SessionError::Io {
                    path: crate::ownership::owner_lock_path(&root_dir),
                    source,
                });
            }
        };
        // The tree is this process's now: a log an older build wrote is
        // converted before anything opens it for writing. A failure leaves
        // the tree as it was, and unlocked.
        let conversion = convert::convert_tree(root, &root_dir)?;
        if !conversion.converted.is_empty() {
            eprintln!(
                "session tree {root}: converted {} log(s) to history format {}",
                conversion.converted.len(),
                cookie_agent_protocol::CONVERTED_HISTORY_FORMAT
            );
        }
        let authority = WriteAuthority::new();
        Ok((authority.capability(), Some((lock, authority))))
    }

    /// Records that another process owns this tree. The record is per root, so
    /// it answers for every session in the tree at once: none of them is
    /// writable, and each reports [`SessionError::SessionLocked`]. A later
    /// acquisition still restats the lock, because the owner may have exited.
    fn mark_tree_foreign(&self, root: SessionId) {
        self.ownership
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .trees
            .insert(root, TreeOwnership::Foreign);
    }

    /// Under the exclusive lock, after [`Self::begin_write`] made an owned
    /// session resident.
    fn begin_write_locked(&self, id: SessionId) -> Result<WriteOpen, SessionError> {
        if self.is_owned(id) {
            self.backfill_child_recovery(self.parent_root_of(id).unwrap_or(id));
            return Ok(WriteOpen::AlreadyOwned);
        }
        let session_dir = self.resolve_dir(id)?;
        if !session_dir.is_dir() {
            return Err(SessionError::Missing(id));
        }
        // Ownership is the tree's, so the lock that has to be free is the
        // root's — including when the session being adopted is a child. The
        // root itself is *not* reconciled here; it reconciles when it is first
        // written, through its own adoption.
        let root = self.root_of(id)?;
        let (capability, acquired) = self.hold_tree(root, id)?;
        let opened = self.open_owned_log(id, session_dir.join(EVENTS_FILE), capability.clone());
        let projection = match opened
            .map_err(SessionError::from)
            .and_then(projection)
            .and_then(|mut projection| {
                let raised = self.raise_history_format(id, &mut projection, &capability)?;
                self.publish_raised(id, raised, &projection.meta);
                Ok(projection)
            }) {
            Ok(projection) => projection,
            Err(error) => {
                // `acquired` drops here: a tree this call locked is released
                // again, so the failed adoption leaves nothing behind.
                eprintln!("session {id} adoption failed closed: {error}");
                return Err(SessionError::SessionLocked(id));
            }
        };
        {
            let mut ownership = self
                .ownership
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some((lock, authority)) = acquired {
                ownership.trees.insert(
                    root,
                    TreeOwnership::Adopting {
                        _lock: lock,
                        authority,
                    },
                );
            }
            ownership.adopting.insert(id, root);
        }
        let mut residency = self
            .residency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        residency.resident.insert(id, Arc::new(projection));
        residency.evicted.remove(&id);
        Ok(WriteOpen::Adopting)
    }

    pub fn commit_adoption(&self, id: SessionId) -> Result<(), SessionError> {
        let _mutation = self.lock_mutation();
        self.ensure_open()?;
        let mut ownership = self
            .ownership
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let root = *ownership
            .adopting
            .get(&id)
            .ok_or(SessionError::SessionLocked(id))?;
        let tree = ownership
            .trees
            .remove(&root)
            .ok_or(SessionError::SessionLocked(id))?;
        match tree {
            // The first committed adoption settles the tree; later ones join a
            // tree that is already owned or still pending its root's publish.
            TreeOwnership::Adopting { _lock, authority } => {
                ownership
                    .trees
                    .insert(root, TreeOwnership::Owned { _lock, authority });
            }
            TreeOwnership::Foreign => {
                ownership.trees.insert(root, TreeOwnership::Foreign);
                return Err(SessionError::SessionLocked(id));
            }
            settled => {
                ownership.trees.insert(root, settled);
            }
        }
        ownership.adopting.remove(&id);
        ownership.writable.insert(id, root);
        drop(ownership);
        self.backfill_child_recovery(root);
        if root != id
            && let Some(projection) = self.get_resident(id)
        {
            self.refresh_child_recovery(&projection);
        }
        Ok(())
    }

    pub fn rollback_adoption(&self, id: SessionId) {
        {
            let _mutation = self.lock_mutation();
            // Best effort: whatever recovery appended is in the log, and a stale
            // `metadata` tip is repaired by the next owner's first write.
            let _ = self.flush_stale_meta_cache(id);
        }
        let projection = self
            .residency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .resident
            .remove(&id);
        if let Some(projection) = projection {
            projection.log.suspend_writer();
            self.residency
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .evicted
                .insert(id, summary_from_projection(&projection));
        }
        let mut ownership = self
            .ownership
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let removed = ownership.adopting.remove(&id);
        // A tree locked *for* this adoption and never committed by anything
        // else goes back to unowned, so another process can adopt it.
        if let Some(root) = removed
            && matches!(
                ownership.trees.get(&root),
                Some(TreeOwnership::Adopting { .. })
            )
            && !ownership.tree_is_referenced(root)
        {
            ownership.trees.remove(&root);
        }
        debug_assert!(removed.is_some() || self.closed.load(Ordering::Acquire));
    }

    /// Adoption gate for `id`'s *tree*. One tree lock means one adoption at a
    /// time in a tree; an id that cannot be located keeps a gate of its own,
    /// because its `begin_write` fails before it reaches any lock.
    pub fn adoption_lock(&self, id: SessionId) -> Arc<Mutex<()>> {
        let root = self.root_of(id).unwrap_or(id);
        self.adoption_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(root)
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    fn write_capability(
        &self,
        id: SessionId,
        allow_adopting: bool,
    ) -> Result<WriteCapability, SessionError> {
        self.ownership
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .capability(id, allow_adopting)
    }

    /// Whether this process may write `id`: its tree is held and settled here,
    /// and `id` itself was created or adopted in this process. A foreign root
    /// therefore answers `false` for every session in its tree.
    #[must_use]
    pub fn is_owned(&self, id: SessionId) -> bool {
        let ownership = self
            .ownership
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        ownership.writable.get(&id).is_some_and(|root| {
            ownership
                .trees
                .get(root)
                .is_some_and(TreeOwnership::is_settled)
        })
    }

    pub fn evict(&self, id: SessionId) -> Result<bool, SessionError> {
        // The next open is a cold one: it reads the view cache and the state
        // files, the reviewer log's too, brought up to the log before any lock.
        self.write_reviewer_state(id);
        self.refresh_resident_view(id);
        self.refresh_state(id, |log| {
            log.state_behind().is_some_and(|behind| behind > 0)
        });
        let parent_root = self.parent_root_of(id);
        let removed = {
            let _mutation = self.lock_mutation();
            // The evicted summary is served from memory, but other processes and
            // the next tree load read `metadata`: bring a deferred tip up to date,
            // and the listing's entry with it.
            self.flush_stale_meta_cache(id)?;
            self.journal_if_behind(id);
            // Catch trailing records after settlement without writing the recovery
            // cache on each of those appends.
            if parent_root.is_some()
                && let Some(projection) = self.get_resident(id)
            {
                self.refresh_child_recovery(&projection);
            }
            // The session's reviewer log leaves memory with it, and only then.
            self.evict_locked(id)?
                .map(|projection| (projection, self.release_reviewer(id)))
        };
        // What syncs happens after the exclusive lock, which every other
        // session's writes wait behind (section 4.4 of the store locks spec):
        // closing the log syncs what no commit point covered.
        let Some((projection, reviewer)) = removed else {
            return Ok(false);
        };
        drop(projection);
        drop(reviewer);
        // What the store kept for the session while it was in memory goes
        // with it, or every subagent ever run would leave some behind.
        release_gate(&self.publish_locks, id);
        release_gate(&self.reopen_gates, id);
        self.reported_queues
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&id);
        if let Some(root) = parent_root {
            let gate = keyed_gate(&self.index_locks, root);
            let _rebuilding = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            // What it left memory as is nearly always what its run's end wrote.
            if !self.subagent_index_holds(root, id)? {
                self.persist_subagent_index_locked(root)?;
            }
        }
        Ok(true)
    }

    /// The root a session is filed under, from the location cache only (never
    /// resolves paths, so it is safe to call while store locks are held).
    fn parent_root_of(&self, id: SessionId) -> Option<SessionId> {
        match self.cached_location(id) {
            Some(SessionLocation::Child { root }) => Some(root),
            Some(SessionLocation::Root) | None => match self.cached_origin(id) {
                Some(SessionOrigin::Delegated {
                    root_session_id, ..
                }) => Some(root_session_id),
                _ => None,
            },
        }
    }

    /// Takes `id` out of memory, returning its projection for the caller to
    /// drop once it holds no lock (dropping the last handle closes the log,
    /// which syncs); `None` when it was not resident or never persisted.
    fn evict_locked(&self, id: SessionId) -> Result<Option<Arc<SessionProjection>>, SessionError> {
        let mut residency = self
            .residency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(session) = residency.resident.get(&id) else {
            return Ok(None);
        };
        if !session.log.is_persisted() {
            return Ok(None);
        }
        let summary = SessionSummary {
            meta: session.meta.clone(),
            usage: session.usage.clone(),
            usage_rollup: session.usage_rollup.clone(),
        };
        residency.evicted.insert(id, summary);
        #[cfg(any(test, feature = "test-support"))]
        if let Some(hook) = self
            .eviction_transition_hook
            .lock()
            .expect("eviction transition hook lock poisoned")
            .take()
        {
            if let Some(reached) = hook
                .reached
                .lock()
                .expect("eviction transition reached lock poisoned")
                .take()
            {
                let _ = reached.send(id);
            }
            let _ = hook
                .release
                .lock()
                .expect("eviction transition release lock poisoned")
                .recv();
        }
        let removed = residency.resident.remove(&id);
        residency.stale_meta_caches.remove(&id);
        Ok(removed)
    }

    /// Rewrites `id`'s `metadata` cache from `meta` (atomic rename, no fsync:
    /// the file is a rebuildable cache of the log) and clears any deferred tip.
    /// The caller holds the session's slot or the exclusive lock, so no append
    /// can interleave.
    fn refresh_meta_cache(
        &self,
        id: SessionId,
        meta: &SessionMeta,
        log: &EventLog,
    ) -> Result<(), SessionError> {
        write_projection_cache(&self.meta_cache_path(id)?, meta, log, CacheSync::Atomic)?;
        self.residency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .stale_meta_caches
            .remove(&id);
        Ok(())
    }

    /// Writes the resident meta of `id` if an in-run append deferred its cache
    /// tip. The caller holds the session's slot or the exclusive lock.
    fn flush_stale_meta_cache(&self, id: SessionId) -> Result<(), SessionError> {
        let session = {
            let mut residency = self
                .residency
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !residency.stale_meta_caches.contains(&id) {
                return Ok(());
            }
            match residency.resident.get(&id) {
                Some(session) if session.log.is_persisted() => Arc::clone(session),
                _ => {
                    residency.stale_meta_caches.remove(&id);
                    return Ok(());
                }
            }
        };
        self.refresh_meta_cache(id, &session.meta, &session.log)
    }

    /// Test-only: whether an in-run append left `id`'s `metadata` tip pending.
    #[cfg(any(test, feature = "test-support"))]
    pub fn meta_cache_is_deferred(&self, id: SessionId) -> bool {
        self.residency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .stale_meta_caches
            .contains(&id)
    }

    pub fn append(
        &self,
        id: SessionId,
        run: Option<RunId>,
        origin: cookie_agent_protocol::EventOrigin,
        event: EventPayload,
    ) -> Result<Arc<StoredEvent>, SessionError> {
        self.append_with_mode(id, run, origin, event, false, false)
    }

    pub fn append_recovery(
        &self,
        id: SessionId,
        run: Option<RunId>,
        origin: cookie_agent_protocol::EventOrigin,
        event: EventPayload,
    ) -> Result<Arc<StoredEvent>, SessionError> {
        self.append_with_mode(id, run, origin, event, true, false)
    }

    /// Appends a record without waiting for its sync: it is in the file and
    /// in memory, but a commit point publishes only once a sync covers it.
    /// The caller runs [`Self::sync_appended`] before acting on it, so that
    /// several commit points written together (a turn's tool call starts)
    /// share one sync.
    pub fn append_deferring_sync(
        &self,
        id: SessionId,
        run: Option<RunId>,
        origin: cookie_agent_protocol::EventOrigin,
        event: EventPayload,
    ) -> Result<Arc<StoredEvent>, SessionError> {
        Ok(self.write_event(id, run, origin, event, false, false)?.0)
    }

    /// Appends the user's own input (a message sent, steered, queued or
    /// recalled, an approval answered, the run a send starts) and returns
    /// once it is written: it publishes at once, and its sync runs in the
    /// background. A record in the file survives the daemon's crash or
    /// restart from the page cache; only a power loss or kernel crash
    /// before the sync could lose it, and the log stays a prefix either
    /// way (`docs/site/specs/store-locks-and-durability.md`, decision 10).
    pub fn append_acknowledged(
        &self,
        id: SessionId,
        run: Option<RunId>,
        origin: cookie_agent_protocol::EventOrigin,
        event: EventPayload,
    ) -> Result<Arc<StoredEvent>, SessionError> {
        self.append_with_mode(id, run, origin, event, false, true)
    }

    /// Syncs everything written to `id`'s log so far and publishes the
    /// records that waited for it.
    pub fn sync_appended(&self, id: SessionId) -> Result<(), SessionError> {
        let log = self
            .get_resident(id)
            .map(|session| Arc::clone(&session.log));
        let synced = log.map_or(Ok(()), |log| log.sync_through(log.latest_commit()));
        self.publish_settled(id);
        Ok(synced?)
    }

    /// Appends a record. A commit point is synced after the session's slot
    /// and the store's lock are released, and the append returns, and the
    /// record publishes, only after that sync; with `acknowledged`, it
    /// publishes and returns at once, and syncs in the background.
    fn append_with_mode(
        &self,
        id: SessionId,
        run: Option<RunId>,
        origin: cookie_agent_protocol::EventOrigin,
        event: EventPayload,
        recovery: bool,
        acknowledged: bool,
    ) -> Result<Arc<StoredEvent>, SessionError> {
        let (envelope, commit) =
            self.write_event(id, run, origin, event, recovery, acknowledged)?;
        if acknowledged {
            if let Some((log, commit)) = commit {
                crate::events::sync_in_background(&log, commit);
            }
        } else if let Some((log, commit)) = commit {
            let synced = log.sync_through(commit);
            // Published whether or not the sync succeeded, so a failure does
            // not hold back the session's later records; the caller gets
            // the error.
            self.publish_settled(id);
            synced?;
        }
        // A run's end moves the newest-first view; the cache follows it,
        // outside every lock.
        if matches!(envelope.payload, EventPayload::RunFinished { .. }) {
            self.refresh_resident_view(id);
        }
        // A committed turn is where the state file may be due, and a checkpoint,
        // which moves a native model's window, is where it is
        // (`docs/site/specs/forever-sessions.md` section 5.6).
        match envelope.payload {
            EventPayload::ModelTurnCommitted { .. } => {
                self.refresh_state(id, EventLog::state_due_after_turn);
            }
            EventPayload::ContextCheckpointCommitted { .. } => {
                self.refresh_state(id, |log| {
                    log.state_behind().is_some_and(|behind| behind > 0)
                });
            }
            _ => {}
        }
        Ok(envelope)
    }

    /// Writes a record under the session's slot and queues its publication,
    /// returning the sync a commit point waits for. `publish_at_once`
    /// queues a commit point's publication as a record that rides along
    /// does, for an append that does not wait for its sync.
    #[allow(clippy::type_complexity)]
    fn write_event(
        &self,
        id: SessionId,
        run: Option<RunId>,
        origin: cookie_agent_protocol::EventOrigin,
        event: EventPayload,
        recovery: bool,
        publish_at_once: bool,
    ) -> Result<
        (
            Arc<StoredEvent>,
            Option<(Arc<EventLog>, crate::events::Commit)>,
        ),
        SessionError,
    > {
        // §3.2: the tree must be complete before a session writes into it, and
        // the load cannot run under `mutation` (it installs its own), so it runs
        // here instead. Cheap once the tree is Loaded.
        self.ensure_tree_for(id)?;
        let _mutation = self.lock_session(id);
        self.ensure_open()?;
        let capability = self.write_capability(id, recovery)?;
        let (log, was_persisted) = self.resident_log(id)?;
        let first_persistence = !was_persisted
            && matches!(
                event,
                EventPayload::UserInputAdmitted { .. }
                    | EventPayload::GoalActivated { .. }
                    | EventPayload::ProducerMessageAccepted { .. }
                    | EventPayload::UserInputSubmitted { .. }
                    | EventPayload::DelegatedContextSeeded { .. }
                    | EventPayload::SessionPermissionOverlaySet { .. }
                    | EventPayload::SessionPermissionSuggestionsSet { .. }
                    | EventPayload::SessionToolExposureSet { .. }
                    | EventPayload::SkillLoaded { .. }
                    | EventPayload::AgentMdLoaded { .. }
            );
        // What a quiet session records carries the quiet origin, so a fold
        // of its log leaves it out of `last_activity` too.
        let quiet = self.is_quiet(id);
        let origin = if quiet {
            cookie_agent_protocol::EventOrigin::new(QUIET_ORIGIN)
                .expect("static event origin is valid")
        } else {
            origin
        };
        let (envelope, commit) = log.write_owned(&capability, run, origin, event)?;
        let first_persistence = first_persistence || log.has_buffered_artifact_owners();
        // The event is folded into the resident projection in place; only a
        // usage record that cannot be taken back exactly refolds the whole
        // log. The resident is updated before the
        // cache write — on a cache write failure the resident stays
        // consistent with the log while the on-disk discovery cache lags.
        //
        // Inside a running run an append that changes only the metadata tip
        // (every stream, tool and usage record) does not rewrite the
        // `metadata` cache: the run's terminal event changes the status and
        // rewrites it, and eviction and store release flush a tip that is
        // still pending. A title or status change, and anything outside a run
        // (where nothing is guaranteed to follow), is written through.
        // Whether the session's listed metadata (status, title, attachments,
        // or its first persistence) changed; a refold is assumed to have
        // changed it.
        let mut index_changed = true;
        let applied = {
            let mut residency = self
                .residency
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let residency = &mut *residency;
            match residency.resident.get_mut(&id) {
                Some(resident) if Arc::ptr_eq(&resident.log, &log) => {
                    // Copies the projection only while a reader still holds
                    // it; its agent snapshots are shared either way.
                    let resident = Arc::make_mut(resident);
                    match resident.observe(&envelope, FoldStep::Append) {
                        Observed::Applied { durable_meta } => {
                            let durable_meta = resident.apply_settings() || durable_meta;
                            resident.meta.last_event_seq = envelope.seq;
                            if !quiet {
                                resident.meta.last_activity = envelope.timestamp;
                            }
                            let root = matches!(resident.meta.origin, SessionOrigin::Root);
                            residency.evicted.remove(&id);
                            index_changed = durable_meta || first_persistence;
                            if !index_changed && root && log.is_persisted() {
                                residency.unjournaled.insert(id);
                            }
                            Some(if first_persistence || !log.is_persisted() {
                                None
                            } else if !durable_meta
                                && resident.meta.status == SessionStatus::Running
                            {
                                residency.stale_meta_caches.insert(id);
                                None
                            } else {
                                Some(resident.meta.clone())
                            })
                        }
                        Observed::NeedsRefold => None,
                    }
                }
                _ => None,
            }
        };
        // A publication names a child in its tree's index with the resident
        // projection; a refold's is installed only after it publishes.
        let mut published_before_install = false;
        if let Some(refresh) = applied {
            if first_persistence {
                let projection = self.get(id)?;
                self.persist_buffered(id, &projection)?;
            } else if let Some(meta) = refresh {
                self.refresh_meta_cache(id, &meta, &log)?;
            }
        } else {
            let previous = self.get_resident(id);
            let mut rebuilt = refold(log.clone(), previous.as_deref())?;
            if quiet && let Some(previous) = &previous {
                rebuilt.meta.last_activity = previous.meta.last_activity;
            }
            let rebuilt = Arc::new(rebuilt);
            drop(previous);
            if first_persistence {
                self.persist_buffered(id, &rebuilt)?;
                published_before_install = true;
            } else if log.is_persisted() {
                self.refresh_meta_cache(id, &rebuilt.meta, &log)?;
            }
            let mut residency = self
                .residency
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            residency.resident.insert(id, rebuilt);
            residency.evicted.remove(&id);
        }
        if published_before_install && let Some(root) = self.parent_root_of(id) {
            self.persist_subagent_index(root)?;
        }
        // Run-terminal events are rare and are the only thing the delegation
        // registry needs from a child log, so cache them per tree (§4.1.3).
        if let Some(terminal) = terminal_run_of(run, &envelope.payload) {
            self.record_terminal_run(id, terminal.0, terminal.1)?;
        }
        // The record is in the file and the resident fold includes it while
        // we still hold the slot. A later delegated terminal record also
        // settles the child, even if a run already ended. Ordinary appends
        // do not write this cache.
        if matches!(
            envelope.payload,
            EventPayload::RunFinished { .. } | EventPayload::DelegateChildTerminated { .. }
        ) && self.is_filed_child(id)
            && let Some(projection) = self.get_resident(id)
        {
            self.refresh_child_recovery(&projection);
        }
        if matches!(
            envelope.payload,
            EventPayload::RunStarted { .. } | EventPayload::ModelTurnCommitted { .. }
        ) && self.follow_run_model(id, &envelope.payload)?
        {
            index_changed = true;
        }
        #[cfg(any(test, feature = "test-support"))]
        if !reference_fold_skipped() {
            let mut reference = projection_fold(log.clone()).expect("reference fold");
            let resident = self.get_resident(id).expect("resident after append");
            // Settings are the store's, not the log's (a session not in a
            // file yet keeps them in memory): the fold takes the resident's.
            reference.set_settings(resident.settings().clone());
            assert_projection_equivalent(&resident, &reference);
            let (events, state) = log.snapshot_and_state();
            crate::events::state::reference::assert_matches_scans(&state, &events);
            // A window that moved answers as a reopening of the file does.
            if matches!(
                envelope.payload,
                EventPayload::ModelTurnCommitted { .. }
                    | EventPayload::ContextCheckpointCommitted { .. }
            ) {
                log.assert_window_reads_as_reopened();
                let reopened = EventLog::parsed_read_only(log.path().to_owned(), id)
                    .map(|reopened| projection_fold(reopened).expect("reference fold"));
                if log.window_for_test().is_some() {
                    assert_projection_equivalent(
                        &resident,
                        &reopened.expect("a windowed log reopens"),
                    );
                    // And a state file of this moment opens as the file parses:
                    // every committed turn of every test goes through it.
                    if let Some(state) = log.state_file(&resident) {
                        view::write_state(&log, &state).expect("state.json is written");
                        let opened = EventLog::open_read_only(log.path().to_owned(), id)
                            .expect("a log opens from its state file");
                        assert!(
                            opened.opened_from_state_for_test(),
                            "a state file this log just wrote matches its log"
                        );
                        let _ = fs::remove_file(log.path().with_file_name(STATE_FILE));
                    }
                }
            }
        }
        let upserted = if index_changed && let Some(resident) = self.get_resident(id) {
            if resident.log.is_persisted() {
                self.journal_root(&resident.meta);
            }
            Some(resident.meta.clone())
        } else if self.queue_changed(id)
            && let Some(resident) = self.get_resident(id)
        {
            // What waits for the model changed (`SessionMeta::queue`).
            Some(resident.meta.clone())
        } else {
            None
        };
        let approvals_changed = matches!(
            envelope.payload,
            EventPayload::ApprovalRequested { .. }
                | EventPayload::ApprovalStep {
                    step: cookie_agent_protocol::Open::Known(
                        cookie_agent_protocol::ApprovalStep::Escalated { .. }
                    ),
                    ..
                }
                | EventPayload::ApprovalFinalized { .. }
                | EventPayload::TreeApprovalGrantCommitted { .. }
        );
        let needs_you_changed = self.needs_you.observe(id, &envelope.payload);
        let commit = commit.map(|commit| (Arc::clone(&log), commit));
        self.queue_publication(
            id,
            publication::Pending::Event {
                event: Arc::clone(&envelope),
                commit: commit.clone().filter(|_| !publish_at_once),
                upserted,
                approvals_of: approvals_changed.then(|| self.parent_root_of(id).unwrap_or(id)),
                needs_you_changed,
            },
        );
        Ok((envelope, commit))
    }

    /// Removes `id`'s events after `through_seq` (a revert) and refolds it.
    /// Live tails are told with [`EventSubscriptionMessage::Rewound`].
    pub fn truncate(&self, id: SessionId, through_seq: u64) -> Result<(), SessionError> {
        self.ensure_tree_for(id)?;
        let _mutation = self.lock_session(id);
        self.ensure_open()?;
        let capability = self.write_capability(id, false)?;
        let (log, _) = self.resident_log(id)?;
        let settings = self
            .get_resident(id)
            .map(|session| session.settings().clone());
        log.truncate_after(&capability, through_seq)?;
        // The reviewer's conversation keeps the turns whose verdicts stay.
        self.revert_reviewer(id, through_seq);
        let mut rebuilt = refold(log.clone(), None)?;
        // The settings stay, but for the model, which is the last kept
        // run's (`docs/site/specs/session-setup.md` section 4.4). A cut
        // before the log was raised raises it again.
        if let Some(settings) = settings {
            rebuilt.set_settings(settings);
        }
        let raised = self.raise_history_format(id, &mut rebuilt, &capability)?;
        let mut settings = rebuilt.settings().clone();
        settings.model = settings_file::reverted_model(&rebuilt);
        settings_file::write_settings(&mut rebuilt, settings)?;
        let rebuilt = Arc::new(rebuilt);
        if log.is_persisted() {
            self.refresh_meta_cache(id, &rebuilt.meta, &log)?;
        }
        let reverted_meta = rebuilt.meta.clone();
        let runs = rebuilt
            .runs
            .keys()
            .map(ToString::to_string)
            .collect::<HashSet<_>>();
        {
            let mut residency = self
                .residency
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            residency.resident.insert(id, rebuilt);
            residency.evicted.remove(&id);
            residency.stale_meta_caches.remove(&id);
        }
        // A reverted child forgets the terminal runs the cut removed.
        if let Some(root) = self.parent_root_of(id) {
            if let Some(state) = self
                .trees
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get_mut(&root)
                && let Some(terminal) = state.terminal_runs.get_mut(&id)
            {
                terminal.retain(|run, _| runs.contains(run));
            }
            self.persist_subagent_index(root)?;
        }
        if log.is_persisted() {
            self.journal_root(&reverted_meta);
        }
        // A revert closes the approvals and questions it cut along with
        // their runs, and refuses while a run goes, so none still waits.
        let needs_you_changed = self.needs_you.clear(id);
        self.queue_publication(
            id,
            publication::Pending::Rewound {
                through_seq,
                meta: reverted_meta.clone(),
            },
        );
        self.publish_raised(id, raised, &reverted_meta);
        if needs_you_changed {
            self.announce_needs_you(id);
        }
        Ok(())
    }

    /// Deletes delegated sessions — directories and every cached trace — for a
    /// revert that removed the delegations creating them. `ids` must already
    /// include their descendants; roots are never deleted here.
    pub fn delete_children(&self, ids: &[SessionId]) -> Result<(), SessionError> {
        let _mutation = self.lock_mutation();
        let mut roots = HashSet::new();
        for &id in ids {
            let Ok(dir) = self.resolve_dir(id) else {
                continue;
            };
            let Some(SessionLocation::Child { root }) = self.cached_location(id) else {
                continue;
            };
            {
                let mut residency = self
                    .residency
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                residency.resident.remove(&id);
                residency.evicted.remove(&id);
                residency.stale_meta_caches.remove(&id);
            }
            if let Some(state) = self
                .trees
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get_mut(&root)
            {
                state.children.remove(&id);
                for children in state.children.values_mut() {
                    children.retain(|child| *child != id);
                }
                state.terminal_runs.remove(&id);
                state.producer_sessions.retain(|child| *child != id);
            }
            {
                let mut ownership = self
                    .ownership
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                ownership.writable.remove(&id);
                ownership.adopting.remove(&id);
            }
            self.subscribers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&id);
            self.read_only_logs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0
                .retain(|entry| entry.id != id);
            // Its reviewer log is in its folder.
            self.forget_reviewers(&HashSet::from([id]));
            self.locations
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&id);
            retire_member_dir(&dir)?;
            self.notify_index_change(
                cookie_agent_protocol::SessionsChangedNotification::Removed { session_id: id },
            );
            roots.insert(root);
        }
        for root in roots {
            self.persist_subagent_index(root)?;
            self.announce_subagent_counts(root);
        }
        Ok(())
    }

    /// One page of `session`'s events after `cursor`. The final page (no
    /// `has_more`) also registers a live tail, which is the only case that
    /// returns a receiver. The tail replaces `owner`'s earlier one for the
    /// session, whose receiver then ends after the messages it already holds.
    pub fn subscribe_events(
        &self,
        session: SessionId,
        cursor: Option<u64>,
        cursor_timestamp: Option<jiff::Timestamp>,
        limit: Option<NonZeroU32>,
        owner: Option<TailOwner>,
    ) -> Result<
        (
            EventsSubscribeResult,
            Option<mpsc::Receiver<EventSubscriptionMessage>>,
        ),
        SessionError,
    > {
        self.ensure_tree_for(session)?;
        // A page is cut without any store lock: only the final one registers
        // a tail, and that is where the handoff has to be exact.
        let log = self.get(session)?.log.clone();
        let tip = log.last_event();
        if cursor_is_stale(&log, cursor, cursor_timestamp) {
            return Ok((EventsSubscribeResult::stale(), None));
        }
        let result = log.events_after(cursor, limit)?;
        if result.has_more {
            return Ok((result, None));
        }
        // The final page and the registration hold the session's slot, which
        // its appends take too, closing the snapshot-to-live handoff gap. A
        // log that moved since the page was cut is paged again under it.
        let _mutation = self.lock_session(session);
        let current = self.get(session)?.log.clone();
        let current_tip = current.last_event();
        let unchanged = Arc::ptr_eq(&current, &log)
            && match (&tip, &current_tip) {
                (Some(tip), Some(current_tip)) => Arc::ptr_eq(tip, current_tip),
                (None, None) => true,
                _ => false,
            };
        let result = if unchanged {
            result
        } else {
            if cursor_is_stale(&current, cursor, cursor_timestamp) {
                return Ok((EventsSubscribeResult::stale(), None));
            }
            let result = current.events_after(cursor, limit)?;
            if result.has_more {
                return Ok((result, None));
            }
            result
        };
        let receiver = self.register_tail(
            session,
            current_tip.map_or(0, |event| event.seq),
            owner,
            cursor.is_none_or(|cursor| cursor == 0),
        );
        Ok((result, Some(receiver)))
    }

    /// Registers `owner`'s live tail on `session`, whose reader holds its
    /// events through `tip`, replacing the one `owner` held. The caller holds
    /// the session's slot and checked that `tip` is the log's tip. A reader
    /// that read `from_start` gets the output streaming now; one resuming
    /// from a cursor its ACP agent's live state only.
    fn register_tail(
        &self,
        session: SessionId,
        tip: u64,
        owner: Option<TailOwner>,
        from_start: bool,
    ) -> mpsc::Receiver<EventSubscriptionMessage> {
        let (sender, receiver) = mpsc::channel(PERSISTED_SUBSCRIBER_QUEUE_CAPACITY);
        let mut subscribers = self.subscribers.lock().unwrap_or_else(|p| p.into_inner());
        let tails = subscribers.entry(session).or_default();
        tails.last_seq = tip;
        if owner.is_some() {
            tails.senders.retain(|tail| tail.owner != owner);
        }
        // A reader that replayed from the start of the log first gets the
        // output streaming now, coalesced, positioned after the durable tip.
        // A reader resuming from a cursor may already hold part of it, and
        // a second copy would append to the first; an ACP agent's live
        // state is whole values, which it gets either way.
        let in_flight = if from_start {
            tails.in_flight.replay()
        } else {
            tails.in_flight.acp_live_state()
        };
        for (run_id, payload) in in_flight {
            if sender.capacity() <= 1 {
                break;
            }
            let _ = sender.try_send(EventSubscriptionMessage::Transient {
                event: Arc::new(TransientEvent {
                    session_id: session,
                    run_id,
                    after_seq: tails.last_seq,
                    timestamp: jiff::Timestamp::now(),
                    payload,
                }),
            });
        }
        tails.senders.push(Tail {
            owner,
            sender,
            after: tails.last_seq,
        });
        receiver
    }

    /// One page of `session`'s history cut from its own log alone: no tree
    /// load, no opening for writing. `None` when the page would be the
    /// final one, which registers the live tail and so goes through
    /// [`Self::subscribe_events`] or [`Self::snapshot_events`].
    ///
    /// A resident session is paged from memory; any other from the parsed
    /// read-only log, which a later open for writing takes over while the
    /// file is unchanged.
    pub fn history_page(
        &self,
        session: SessionId,
        cursor: Option<u64>,
        cursor_timestamp: Option<jiff::Timestamp>,
        limit: Option<NonZeroU32>,
    ) -> Result<Option<EventsSubscribeResult>, SessionError> {
        // An unlimited request is its own final page.
        if limit.is_none() {
            return Ok(None);
        }
        let log = if let Some(resident) = self.get_resident(session) {
            resident.log.clone()
        } else {
            let session_dir = self.resolve_dir(session)?;
            if !session_dir.is_dir() {
                return Err(SessionError::Missing(session));
            }
            self.read_only_log(session, session_dir.join(EVENTS_FILE))?
        };
        if cursor_is_stale(&log, cursor, cursor_timestamp) {
            return Ok(Some(EventsSubscribeResult::stale()));
        }
        let page = log.events_after(cursor, limit)?;
        Ok(page.has_more.then_some(page))
    }

    /// Whether `session`'s events after `cursor` fit in `budget` bytes of
    /// `view` (the first half of `event.subscribe`'s resume or tail), read
    /// from its own log alone like [`Self::history_page`]: no tree load, no
    /// tail. A cursor that no longer matches `cursor_timestamp` is
    /// [`ResumeFit::Stale`].
    pub fn resume_fit(
        &self,
        session: SessionId,
        cursor: Option<u64>,
        cursor_timestamp: Option<jiff::Timestamp>,
        view: cookie_agent_protocol::EventsView,
        budget: usize,
    ) -> Result<ResumeFit, SessionError> {
        let log = if let Some(resident) = self.get_resident(session) {
            resident.log.clone()
        } else {
            let session_dir = self.resolve_dir(session)?;
            if !session_dir.is_dir() {
                return Err(SessionError::Missing(session));
            }
            self.read_only_log(session, session_dir.join(EVENTS_FILE))?
        };
        if cursor_is_stale(&log, cursor, cursor_timestamp) {
            return Ok(ResumeFit::Stale);
        }
        Ok(if log.after_fits(cursor, view, budget)? {
            ResumeFit::Fits
        } else {
            ResumeFit::TooLarge
        })
    }

    /// One page of a session's events for a reader that does not own it.
    ///
    /// A resident session is paged from memory. Otherwise the log is parsed
    /// from disk without folding a projection, and the parsed log is kept
    /// while the file is unchanged, so paging through a large log reads it
    /// once rather than once per page.
    pub fn snapshot_events(
        &self,
        session: SessionId,
        cursor: Option<u64>,
        cursor_timestamp: Option<jiff::Timestamp>,
        limit: Option<NonZeroU32>,
    ) -> Result<EventsSubscribeResult, SessionError> {
        self.ensure_tree_for(session)?;
        let log = if let Some(resident) = self.get_resident(session) {
            resident.log.clone()
        } else {
            let session_dir = self.resolve_dir(session)?;
            if !session_dir.is_dir() {
                return Err(SessionError::Missing(session));
            }
            self.read_only_log(session, session_dir.join(EVENTS_FILE))?
        };
        if cursor_is_stale(&log, cursor, cursor_timestamp) {
            return Ok(EventsSubscribeResult::stale());
        }
        Ok(log.events_after(cursor, limit)?)
    }

    fn publish_stored_event(&self, envelope: &Arc<StoredEvent>) {
        // Called in the session's publication order (`publication`), which
        // is its append order.
        let mut subscribers = self.subscribers.lock().unwrap_or_else(|p| p.into_inner());
        let tails = subscribers.entry(envelope.session_id).or_default();
        tails.last_seq = envelope.seq;
        tails.in_flight.settle(envelope.run_id, &envelope.payload);
        tails.senders.retain(|Tail { sender, after, .. }| {
            if envelope.seq <= *after {
                // The page that registered the tail held this record.
                return true;
            }
            // Reserve the final slot for a gap so a slow reader can replay.
            let is_gap = sender.capacity() <= 1;
            let message = if is_gap {
                EventSubscriptionMessage::Gap {
                    session_id: envelope.session_id,
                    last_delivered_seq: envelope.seq.saturating_sub(1),
                }
            } else {
                EventSubscriptionMessage::Event {
                    event: Arc::clone(envelope),
                }
            };
            sender.try_send(message).is_ok() && !is_gap
        });
    }

    fn publish_rewound(&self, session_id: SessionId, through_seq: u64) {
        let mut subscribers = self.subscribers.lock().unwrap_or_else(|p| p.into_inner());
        let Some(tails) = subscribers.get_mut(&session_id) else {
            return;
        };
        tails.last_seq = through_seq;
        tails.in_flight.clear();
        tails.senders.retain_mut(|Tail { sender, after, .. }| {
            *after = (*after).min(through_seq);
            // The final slot reserved for a gap fits the rewind as well: it
            // makes the reader replay in full, so a tail that needed that
            // slot is dropped like one that got a gap.
            let room = sender.capacity() > 1;
            sender
                .try_send(EventSubscriptionMessage::Rewound {
                    session_id,
                    through_seq,
                })
                .is_ok()
                && room
        });
    }

    /// Sends live-only stream output to `session_id`'s tails, positioned after
    /// the last durable event they were sent. Nothing is stored. `None` when
    /// this store has published nothing for the session yet, so there is no
    /// durable event for the output to follow.
    pub fn publish_transient(
        &self,
        session_id: SessionId,
        run_id: Option<RunId>,
        payload: EventPayload,
    ) -> Option<Arc<TransientEvent>> {
        debug_assert!(payload.is_transient());
        let mut subscribers = self.subscribers.lock().unwrap_or_else(|p| p.into_inner());
        let tails = subscribers.entry(session_id).or_default();
        // Kept even with no tail yet, for the first reader to join.
        tails.in_flight.record(run_id, &payload);
        if tails.last_seq == 0 && tails.senders.is_empty() {
            return None;
        }
        let event = Arc::new(TransientEvent {
            session_id,
            run_id,
            after_seq: tails.last_seq,
            timestamp: jiff::Timestamp::now(),
            payload,
        });
        tails.senders.retain(|Tail { sender, .. }| {
            // The final slot stays reserved for a durable gap. Output that
            // does not fit is dropped: a replay could not recover it anyway,
            // and the committed turn or tool result supersedes it.
            if sender.capacity() > 1 {
                let _ = sender.try_send(EventSubscriptionMessage::Transient {
                    event: Arc::clone(&event),
                });
            }
            !sender.is_closed()
        });
        Some(event)
    }

    /// Drops `owner`'s live tail on `session_id`, closing its receiver. Returns
    /// whether it had one. With no tail left the session can be evicted.
    pub fn unsubscribe_events(&self, session_id: SessionId, owner: TailOwner) -> bool {
        let mut subscribers = self.subscribers.lock().unwrap_or_else(|p| p.into_inner());
        let Some(tails) = subscribers.get_mut(&session_id) else {
            return false;
        };
        let before = tails.senders.len();
        tails.senders.retain(|tail| tail.owner != Some(owner));
        tails.senders.len() != before
    }

    /// Whether a reader still holds a live tail on `session_id`.
    pub fn has_live_tail(&self, session_id: SessionId) -> bool {
        self.subscribers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&session_id)
            .is_some_and(|tails| tails.senders.iter().any(|tail| !tail.sender.is_closed()))
    }

    pub fn notify_evicted_subscribers(&self, session_id: SessionId, last_event_seq: u64) {
        let subscribers = self
            .subscribers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&session_id)
            .unwrap_or_default();
        for Tail { sender, .. } in subscribers.senders {
            // publish_stored_event always leaves a slot for this final gap.
            let _ = sender.try_send(EventSubscriptionMessage::Gap {
                session_id,
                last_delivered_seq: last_event_seq,
            });
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn fork(
        &self,
        source_id: SessionId,
        through_seq: u64,
        origin: cookie_agent_protocol::EventOrigin,
    ) -> Result<SessionId, SessionError> {
        self.fork_with(
            source_id,
            through_seq,
            origin,
            ForkHooks {
                prepare_tree: &|_, _| Ok(()),
                acp_detached: &|_, _| Ok(Vec::new()),
            },
        )
    }

    /// Forks `source_id` through `through_seq`, with the engine's `hooks`.
    pub fn fork_with(
        &self,
        source_id: SessionId,
        through_seq: u64,
        origin: cookie_agent_protocol::EventOrigin,
        hooks: ForkHooks<'_>,
    ) -> Result<SessionId, SessionError> {
        let ForkHooks {
            prepare_tree,
            acp_detached,
        } = hooks;
        // A fork reads its source's tree and files the new session into it, so
        // the tree has to be complete *before* `mutation` is taken: a load
        // installs under that lock and must never start while it is held.
        // Forking a cold child otherwise files it into an unflattened tree.
        if self.tree_load_pending_for(source_id) {
            self.ensure_tree_for(source_id)?;
        }
        self.ensure_open()?;
        let session_id = SessionId::new_v7();
        // What a fork copies of its source, which may mean reading the source's
        // file, is read before `mutation`, which every session's write waits on.
        // A source that cannot be forked is refused under the lock.
        let read_ahead = {
            let source = self.get(source_id)?;
            if source.log.is_persisted()
                && through_seq != 0
                && through_seq <= source.log.physical_tip_seq()
            {
                let cuts = source.log.cut_count();
                let read = source
                    .log
                    .read_fork_prefix(session_id, through_seq)
                    .and_then(|prefix| Ok((prefix, acp_detached(&source.log, through_seq)?)));
                match read {
                    Ok((prefix, detached)) => {
                        Some((Arc::clone(&source.log), cuts, prefix, detached))
                    }
                    // A revert won that race: read it again under the lock.
                    Err(EventLogError::HistoryCut { .. }) => None,
                    Err(error) => return Err(error.into()),
                }
            } else {
                None
            }
        };
        // A root forks into a private new tree. Its slot protects the
        // source log and reviewer, and the shared lock excludes structural
        // changes. A child fork still changes an existing tree's index.
        let (_mutation, source) = loop {
            let slot = self.lock_session(source_id);
            self.ensure_open()?;
            if let Some(source) = self.get_resident(source_id)
                && matches!(source.meta.origin, SessionOrigin::Root)
            {
                break (slot, source);
            }
            drop(slot);
            let mutation = self.lock_mutation();
            self.ensure_open()?;
            if self.is_owned(source_id) && self.get_resident(source_id).is_none() {
                // Evicted since the read ahead. Reopen outside the lock.
                drop(mutation);
                self.get(source_id)?;
                continue;
            }
            break (mutation, self.get(source_id)?);
        };
        // The fresh id cannot already be held by a competing fork.
        let _destination = self.lock_session(session_id);
        if !source.log.is_persisted() {
            return Err(SessionError::InvalidSequence {
                session_id: source_id,
                through_seq,
            });
        }
        source.log.suspend_writer();
        // The tip counts the lines the log read but left out, which a fork
        // copies as they were written.
        if through_seq == 0 || through_seq > source.log.physical_tip_seq() {
            return Err(SessionError::InvalidSequence {
                session_id: source_id,
                through_seq,
            });
        }

        // A revert since it was read, or a log opened anew, is read again here,
        // where nothing can move.
        let (prefix, detached) = match read_ahead {
            Some((log, cuts, prefix, detached))
                if Arc::ptr_eq(&log, &source.log) && cuts == source.log.cut_count() =>
            {
                (prefix, detached)
            }
            _ => (
                source.log.read_fork_prefix(session_id, through_seq)?,
                acp_detached(&source.log, through_seq)?,
            ),
        };
        // A forked origin is copied verbatim from the source's `SessionCreated`
        // event, so a fork of a child stays inside the same tree.
        let location = self.placement_for(&source.meta.origin);
        let root = location.root_of().unwrap_or(session_id);
        // A forked root opens a tree of its own, locked when it publishes. A
        // forked child is prepared and published *inside* its root's directory,
        // so the root's lock has to be this process's before a byte is written
        // there — including the temporary directory below. Nobody holding it is
        // the cold-store fork: take it now, the way an adoption through a child
        // would.
        let (capability, fork_tree) = match location {
            SessionLocation::Root => {
                let authority = WriteAuthority::new();
                (authority.capability(), ForkTree::NewRoot(authority))
            }
            SessionLocation::Child { .. } => {
                let (capability, acquired) = self.hold_tree(root, session_id)?;
                (capability, ForkTree::Joined(acquired))
            }
        };
        self.record_location(session_id, location);
        let destination_parent = self.publish_parent_for(location, session_id)?;
        let final_dir = self.dir_for_placement(location, session_id);
        let temporary =
            destination_parent.join(format!(".{session_id}.{}.tmp", SessionId::new_v7()));
        #[cfg(unix)]
        fs::create_dir(&temporary).map_err(|source| SessionError::Io {
            path: temporary.clone(),
            source,
        })?;
        #[cfg(windows)]
        create_windows_session_directory(&temporary)?;
        #[cfg(unix)]
        fs::set_permissions(&temporary, fs::Permissions::from_mode(0o700)).map_err(|source| {
            SessionError::Io {
                path: temporary.clone(),
                source,
            }
        })?;
        let result = (|| {
            // The fork is assembled in memory as a buffered log at its final
            // path, then written whole: one buffered write and one sync
            // instead of a reopened, reparsed file and a sync per record.
            let log =
                EventLog::fork_buffered(final_dir.join(EVENTS_FILE), prefix, capability.clone());
            let mut fork_projection = projection(log.clone())?;
            // A prefix cut inside a run leaves it open; the fork closes it.
            let open_runs = fork_projection
                .runs
                .values()
                .filter(|run| run.status == SessionStatus::Running)
                .map(|run| run.id)
                .collect::<Vec<_>>();
            for run in open_runs {
                let event = log.append_owned(
                    &capability,
                    Some(run),
                    origin.clone(),
                    EventPayload::run_finished(cookie_agent_protocol::RunOutcome::Interrupted {
                        reason: Some(cookie_agent_protocol::diagnostics::headline(
                            "session forked",
                        )),
                    }),
                )?;
                fork_projection.observe_appended(&event)?;
            }
            // The source's ACP sessions stay its own: the fork's agent
            // branches off them at its first turn.
            for detached in detached {
                let event = log.append_owned(
                    &capability,
                    None,
                    origin.clone(),
                    EventPayload::AcpSessionUpdated {
                        update: cookie_agent_protocol::AcpSessionUpdate {
                            detached: Some(detached),
                            ..Default::default()
                        },
                    },
                )?;
                fork_projection.observe_appended(&event)?;
            }
            let title = fork_title(fork_projection.meta.title.as_ref())?;
            let event = log.append_owned(
                &capability,
                None,
                cookie_agent_protocol::EventOrigin::new("user")
                    .expect("static event origin is valid"),
                EventPayload::SessionTitleCommitted {
                    change: SessionTitleChange::UserSet {
                        title,
                        client_rename_id: ClientRenameId::new(format!("fork-{session_id}"))
                            .expect("fork rename ID is bounded"),
                    },
                    input_through_seq: through_seq,
                },
            )?;
            fork_projection.observe_appended(&event)?;
            // The source's settings (`docs/site/specs/session-setup.md`
            // section 4.4): a new tree's grants are its own, and a fork
            // before the tip runs on the model of its last kept run. Its log
            // reads as format 9 from here, as the file says.
            let mut settings = source.settings().clone();
            for grant in &mut settings.tree_grants {
                grant.grant_id = cookie_agent_protocol::TreeApprovalGrantId::new_v7();
                grant.root_session_id = session_id;
            }
            if !matches!(location, SessionLocation::Root) {
                settings.tree_grants.clear();
            }
            if through_seq < source.log.physical_tip_seq() {
                settings.model = settings_file::reverted_model(&fork_projection);
            }
            if log.history_format() < Some(cookie_agent_protocol::HISTORY_FORMAT) {
                let event = log.append_owned(
                    &capability,
                    None,
                    origin.clone(),
                    EventPayload::HistoryFormatRaised {
                        history_format: cookie_agent_protocol::HISTORY_FORMAT,
                    },
                )?;
                fork_projection.observe_appended(&event)?;
            }
            settings.version = cookie_agent_protocol::SessionSettings::VERSION;
            settings_file::write(&temporary, &settings)?;
            fork_projection.set_settings(settings);
            let log_path = temporary.join(EVENTS_FILE);
            #[cfg(windows)]
            create_windows_session_file(&log_path)?;
            let existing_root;
            let owner_root = if matches!(location, SessionLocation::Root) {
                temporary.as_path()
            } else {
                existing_root = self.tree_root_dir(root);
                existing_root.as_path()
            };
            let (lines, mut digests) =
                log.write_whole_indexed(&log_path, source.log.path(), owner_root)?;
            let reviewer = self.stage_fork_reviewer(
                source_id,
                through_seq,
                &log,
                &temporary,
                owner_root,
                &capability,
            )?;
            digests.extend(reviewer);
            write_projection_cache(
                &temporary.join(SESSION_META_FILE),
                &fork_projection.meta,
                &log,
                CacheSync::Durable,
            )?;
            if matches!(location, SessionLocation::Root) {
                prepare_tree(&temporary, &digests).map_err(|source| SessionError::Io {
                    path: temporary.clone(),
                    source,
                })?;
                artifact_cleanup::queue_candidates(&temporary, &digests).map_err(|source| {
                    SessionError::Io {
                        path: temporary.clone(),
                        source,
                    }
                })?;
                convert::seal_artifact_ownership(&temporary)?;
            }
            // Only a root opens a tree, and only a root takes a lock: on unix
            // inside the temporary directory that is about to become the root,
            // on Windows from the sidecar path derived from the final one. A
            // forked child publishes into a tree this process already holds.
            #[cfg(unix)]
            let lock_root_dir = &temporary;
            #[cfg(windows)]
            let lock_root_dir = &final_dir;
            let published_tree = match fork_tree {
                ForkTree::NewRoot(authority) => {
                    let lock =
                        match try_acquire(lock_root_dir).map_err(|source| SessionError::Io {
                            path: owner_lock_path(lock_root_dir),
                            source,
                        })? {
                            SessionOwnership::Owned(lock) => lock,
                            SessionOwnership::Foreign => {
                                return Err(SessionError::SessionLocked(session_id));
                            }
                        };
                    Some(TreeOwnership::Owned {
                        _lock: lock,
                        authority,
                    })
                }
                ForkTree::Joined(Some((lock, authority))) => Some(TreeOwnership::Owned {
                    _lock: lock,
                    authority,
                }),
                ForkTree::Joined(None) => None,
            };
            #[cfg(any(test, feature = "test-support"))]
            if let Some(hook) = self
                .publish_hook
                .lock()
                .expect("publish hook lock poisoned")
                .take()
            {
                let _ = hook.reached.send(session_id);
                let _ = hook.release.recv();
            }
            fsync_directory(&temporary)?;
            self.publish_prepared_dir(&temporary, &final_dir, session_id)?;
            fsync_directory(&destination_parent)?;
            {
                let mut ownership = self
                    .ownership
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                match published_tree {
                    Some(tree) => {
                        ownership.trees.insert(root, tree);
                    }
                    None => match ownership.trees.get(&root) {
                        Some(tree) if tree.is_settled() => {}
                        _ => return Err(SessionError::SessionLocked(session_id)),
                    },
                }
                ownership.writable.insert(session_id, root);
            }
            log.mark_written(lines);
            let fork_origin = fork_projection.meta.origin.clone();
            self.journal_root(&fork_projection.meta);
            self.residency
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .resident
                .insert(session_id, Arc::new(fork_projection));
            self.note_placed_child(&location, &fork_origin, session_id);
            if let SessionLocation::Child { root } = location {
                self.persist_subagent_index(root)?;
            }
            Ok(session_id)
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&temporary);
        }
        result
    }

    fn persist_buffered(
        &self,
        session_id: SessionId,
        projection: &SessionProjection,
    ) -> Result<(), SessionError> {
        self.write_capability(session_id, false)?;
        let location = self.placement_for(&projection.meta.origin);
        // Only a root's publication takes a lock; a child publishes into a tree
        // this process already holds, which `write_capability` just proved.
        let root = location.root_of().unwrap_or(session_id);
        // A session publishes under its own slot only, so the tree's members
        // publish one at a time: a child's `subagents/` scaffold must not
        // appear between the root's emptiness check and its rename.
        let gate = keyed_gate(&self.tree_publish_locks, root);
        let _publishing = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.record_location(session_id, location);
        self.note_placed_child(&location, &projection.meta.origin, session_id);
        let destination_parent = self.publish_parent_for(location, session_id)?;
        let final_dir = self.dir_for_placement(location, session_id);
        let temporary =
            destination_parent.join(format!(".{session_id}.{}.tmp", SessionId::new_v7()));
        #[cfg(unix)]
        create_unix_session_directory_all(&temporary)?;
        #[cfg(windows)]
        create_windows_session_directory(&temporary)?;
        let result = (|| {
            let log_path = temporary.join(EVENTS_FILE);
            #[cfg(windows)]
            create_windows_session_file(&log_path)?;
            let existing_root;
            let owner_root = if matches!(location, SessionLocation::Root) {
                temporary.as_path()
            } else {
                existing_root = self.tree_root_dir(root);
                existing_root.as_path()
            };
            let (lines, _) =
                projection
                    .log
                    .write_whole_indexed(&log_path, projection.log.path(), owner_root)?;
            if matches!(location, SessionLocation::Root) {
                convert::seal_artifact_ownership(&temporary)?;
            }
            write_projection_cache(
                &temporary.join(SESSION_META_FILE),
                &projection.meta,
                &projection.log,
                CacheSync::Durable,
            )?;
            // What its creation and its first writes set, when anything.
            if *projection.settings() != empty_settings() {
                settings_file::write(&temporary, projection.settings())?;
            }
            #[cfg(unix)]
            let lock_root_dir = &temporary;
            #[cfg(windows)]
            let lock_root_dir = &final_dir;
            let lock = match location {
                SessionLocation::Root => {
                    match try_acquire(lock_root_dir).map_err(|source| SessionError::Io {
                        path: owner_lock_path(lock_root_dir),
                        source,
                    })? {
                        SessionOwnership::Owned(lock) => Some(lock),
                        SessionOwnership::Foreign => {
                            return Err(SessionError::SessionLocked(session_id));
                        }
                    }
                }
                SessionLocation::Child { .. } => None,
            };
            #[cfg(any(test, feature = "test-support"))]
            if let Some(hook) = self
                .publish_hook
                .lock()
                .expect("publish hook lock poisoned")
                .take()
            {
                let _ = hook.reached.send(session_id);
                let _ = hook.release.recv();
            }
            fsync_directory(&temporary)?;
            self.publish_prepared_dir(&temporary, &final_dir, session_id)?;
            fsync_directory(&destination_parent)?;
            let mut ownership = self
                .ownership
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match lock {
                // The root's own publication settles its tree, carrying the
                // authority its children are already writing under.
                Some(lock) => {
                    let state = ownership
                        .trees
                        .remove(&root)
                        .ok_or(SessionError::SessionLocked(session_id))?;
                    match state {
                        TreeOwnership::PendingPublish { authority } => {
                            ownership.trees.insert(
                                root,
                                TreeOwnership::Owned {
                                    _lock: lock,
                                    authority,
                                },
                            );
                        }
                        state => {
                            ownership.trees.insert(root, state);
                            return Err(SessionError::SessionLocked(session_id));
                        }
                    }
                }
                None => match ownership.trees.get(&root) {
                    Some(tree) if tree.is_settled() => {}
                    _ => return Err(SessionError::SessionLocked(session_id)),
                },
            }
            Ok::<_, SessionError>(lines)
        })();
        let lines = match result {
            Ok(lines) => lines,
            Err(error) => {
                let _ = fs::remove_dir_all(&temporary);
                return Err(error);
            }
        };
        projection.log.mark_written(lines);
        // The child directory is durable now, so the cache may name it (§3.4).
        if let SessionLocation::Child { root } = location {
            self.persist_subagent_index(root)?;
            self.refresh_child_recovery(projection);
        }
        Ok(())
    }

    pub fn persist_buffered_session(&self, id: SessionId) -> Result<(), SessionError> {
        // Publishing a buffered session makes it a member of its tree, so the
        // tree has to be flat before `mutation` is taken — a cold root would
        // otherwise stay unflattened with a child filed into it, and a load
        // cannot run under the lock its install phase needs (§3.2).
        if self.tree_load_pending_for(id) {
            self.ensure_tree_for(id)?;
        }
        // Use the same slot and tree publication gate as a first append.
        // Buffered sessions stay resident. Never wait for a cold reopen
        // under the slot: the reopen takes it to install its projection.
        loop {
            let mutation = self.lock_session(id);
            self.ensure_open()?;
            if let Some(projection) = self.get_resident(id) {
                if !projection.log.is_persisted() {
                    self.persist_buffered(id, &projection)?;
                    self.journal_root(&projection.meta);
                }
                return Ok(());
            }
            drop(mutation);
            if self.get(id)?.log.is_persisted() {
                return Ok(());
            }
        }
    }

    #[must_use]
    pub fn all(&self) -> Vec<Arc<SessionProjection>> {
        self.residency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .resident
            .values()
            .cloned()
            .collect()
    }

    /// Whether a session is filed inside another session's tree.
    fn is_filed_child(&self, id: SessionId) -> bool {
        matches!(
            self.cached_location(id),
            Some(SessionLocation::Child { .. })
        )
    }

    /// Existence check that never opens an event log: the location cache and, for
    /// unknown ids, a directory probe.
    pub fn session_exists(&self, id: SessionId) -> bool {
        self.resolve_dir(id).is_ok()
    }

    fn cached_origin(&self, id: SessionId) -> Option<SessionOrigin> {
        let residency = self
            .residency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(session) = residency.resident.get(&id) {
            return Some(session.meta.origin.clone());
        }
        residency
            .evicted
            .get(&id)
            .map(|summary| summary.meta.origin.clone())
    }

    /// The `metadata` cache of the session `id` in `dir`. A cache that does
    /// not decode, or names another session, is rebuilt from the session's
    /// log, and rewritten when this process owns the session; a missing one
    /// is the error it is, since a session directory without it is still
    /// being published.
    fn read_meta(&self, id: SessionId, dir: &Path) -> Result<SessionMeta, SessionError> {
        let path = meta_path(dir);
        let error = match read_cache(&path, &dir.join(EVENTS_FILE)) {
            Ok(meta) if meta.session_id == id => return Ok(meta),
            Ok(_) => format!("session {id} metadata names another session"),
            Err(error @ SessionError::Io { .. }) => return Err(error),
            Err(error) => error.to_string(),
        };
        eprintln!("{error}; rebuilding it from the session's log");
        let log = self.read_only_log(id, dir.join(EVENTS_FILE))?;
        let meta = projection(log)?.meta.clone();
        if self.is_owned(id) {
            write_cache(&path, &meta, CacheSync::Atomic)?;
        }
        Ok(meta)
    }

    /// Summaries of every session in the tree that holds `id`: its root and
    /// each descendant. The caller completes the tree first; nothing outside
    /// that tree is consulted (tree-local sessions, T1).
    pub fn tree_summaries(&self, id: SessionId) -> Result<Vec<SessionSummary>, SessionError> {
        let root = self.root_of(id)?;
        let mut summaries = vec![self.summary(root)?];
        for member in self.tree_members(root) {
            if let Some(session) = self.get_resident(member) {
                summaries.push(summary_from_projection(&session));
            } else if let Some(summary) = self.cached_summary(member) {
                summaries.push(summary);
            }
        }
        // Archived subagents count from the tree index.
        summaries.extend(
            self.archived_members(root)
                .into_iter()
                .map(|member| member.summary),
        );
        Ok(summaries)
    }

    /// One session's summary: a resident projection, a cached summary the store
    /// can prove is current, or — after completing the owning root's tree — the
    /// answer the bulk pass installed (§2.4, §3.2).
    ///
    /// A summary that cannot be proven current is *pre-load* data: the persisted
    /// `subagents/index.json` is a cache, and the one thing that proves a cached
    /// entry has fallen behind is a disagreement with the session's own
    /// authoritative `metadata` file. Serving it anyway is how a usage query ends
    /// up reporting an incomplete tree (`session_usage` and
    /// `Engine::session_tree_usage` both answer from this method), so the tree is
    /// completed first. The hot path stays lock-light: an already-loaded tree
    /// costs one placement probe and one tree-state probe, no filesystem access,
    /// and a caller holding `mutation` never starts a load here (§3.2, review F2).
    pub fn summary(&self, id: SessionId) -> Result<SessionSummary, SessionError> {
        if self.summary_cache_is_current(id)
            && let Some(summary) = self.cached_summary(id)
        {
            return Ok(summary);
        }
        self.ensure_tree_for(id)?;
        if self.summary_cache_is_current(id)
            && let Some(summary) = self.cached_summary(id)
        {
            return Ok(summary);
        }
        self.get(id)
            .map(|session| summary_from_projection(&session))
    }

    /// Whether the in-memory summary of `id` may be served *without* completing
    /// its tree: either the pass has run, so the cache holds what it installed, or
    /// the seed it holds still agrees with the session's authoritative `metadata`
    /// cache (§2.3, §3.4).
    fn summary_cache_is_current(&self, id: SessionId) -> bool {
        let root = match self.cached_location(id) {
            Some(SessionLocation::Child { root }) => root,
            // A root — or a session whose placement this store has not resolved
            // yet, in which case the tree in question can only be its own.
            Some(SessionLocation::Root) | None => id,
        };
        let trees = self
            .trees
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match trees.get(&root) {
            // Nothing was ever recorded about this tree, so nothing cached in it
            // has been proven against a log.
            None => false,
            Some(state) => state.loaded || !state.stale_seeds.contains(&id),
        }
    }

    /// Whether `id` already has a residency entry (resident or evicted).
    fn is_known(&self, id: SessionId) -> bool {
        let residency = self
            .residency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        residency.resident.contains_key(&id) || residency.evicted.contains_key(&id)
    }

    /// Installs an evicted summary without ever displacing fresher in-memory
    /// state (resident projections or an already-cached summary).
    fn cache_summary(&self, id: SessionId, summary: SessionSummary) {
        let mut residency = self
            .residency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if residency.resident.contains_key(&id) {
            return;
        }
        residency.evicted.entry(id).or_insert(summary);
    }

    /// Where the descendants of a *root* `id` live (one flat level, whatever the
    /// depth). Descendants are always filed under the root's own directory, so
    /// this needs no placement lookup.
    fn subagents_dir(&self, root: SessionId) -> PathBuf {
        self.path_for(SessionLocation::Root, root)
            .join(SUBAGENTS_DIR)
    }

    fn subagent_index_path(&self, root: SessionId) -> PathBuf {
        self.subagents_dir(root).join(SUBAGENT_INDEX_FILE)
    }

    fn read_subagent_index(&self, root: SessionId) -> Option<SubagentIndex> {
        let bytes = fs::read(self.subagent_index_path(root)).ok()?;
        let index = serde_json::from_slice::<SubagentIndex>(&bytes).ok()?;
        (index.version == SUBAGENT_INDEX_VERSION).then_some(index)
    }

    /// Every descendant filed under `root`, at any depth, without opening a log:
    /// the seeded tree state plus the location cache. All descendants share one
    /// directory level, so depth comes from `origin`, not from nesting.
    fn tree_members(&self, root: SessionId) -> Vec<SessionId> {
        let mut members = self
            .trees
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&root)
            .map(|state| {
                state
                    .children
                    .values()
                    .flatten()
                    .copied()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        members.extend(self.located_children(root));
        // Ids order as their text does.
        members.sort_unstable();
        members.dedup();
        members
    }

    fn located_children(&self, root: SessionId) -> Vec<SessionId> {
        self.locations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .filter(|(_, location)| {
                matches!(location, SessionLocation::Child { root: parent } if *parent == root)
            })
            .map(|(id, _)| *id)
            .collect()
    }

    /// Files a newly created session under its root: tree edge plus placement,
    /// in memory only. The durable `index.json` rewrite waits until the child
    /// directory is actually published (`persist_buffered`, `fork`), because an
    /// index naming a session that was never published is exactly the stale entry
    /// startup then has to reject (review L10, §3.4).
    fn note_placed_child(&self, location: &SessionLocation, origin: &SessionOrigin, id: SessionId) {
        let SessionLocation::Child { root } = location else {
            return;
        };
        let parent = match origin {
            SessionOrigin::Delegated {
                parent_session_id, ..
            } => *parent_session_id,
            _ => *root,
        };
        self.record_child_edge(*root, parent, id);
    }

    /// Records the `parent -> child` edge plus the child's placement, and the
    /// root's index cache is refreshed by the caller.
    fn record_child_edge(&self, root: SessionId, parent: SessionId, child: SessionId) {
        let mut trees = self
            .trees
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let siblings = trees
            .entry(root)
            .or_default()
            .children
            .entry(parent)
            .or_default();
        if !siblings.contains(&child) {
            siblings.push(child);
        }
    }

    /// Best-effort listing for callers that do not use it as a reachability
    /// snapshot (e.g. displaying the pre-load subagent count).
    fn child_dir_ids(&self, root: SessionId) -> Vec<SessionId> {
        self.scan_child_dirs(root, false).unwrap_or_default()
    }

    /// Descendant ids from the flat directory. A reachability snapshot must
    /// distinguish "no children" from "could not enumerate the children".
    fn scan_child_dirs(
        &self,
        root: SessionId,
        strict: bool,
    ) -> Result<Vec<SessionId>, SessionError> {
        let dir = self.subagents_dir(root);
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(source) if !strict || source.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Vec::new());
            }
            Err(source) => return Err(SessionError::Io { path: dir, source }),
        };
        let mut ids = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(source) if !strict || source.kind() == std::io::ErrorKind::NotFound => continue,
                Err(source) => return Err(SessionError::Io { path: dir, source }),
            };
            let Ok(id) = entry.file_name().to_string_lossy().parse::<SessionId>() else {
                continue; // e.g. index.json or a staging file
            };
            let path = entry.path();
            // Follow symlinks just as Path::is_dir did, but propagate errors.
            match fs::metadata(&path) {
                Ok(metadata) if metadata.is_dir() => ids.push(id),
                Ok(_) => {}
                Err(source) if !strict || source.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => return Err(SessionError::Io { path, source }),
            }
        }
        ids.sort_unstable();
        Ok(ids)
    }

    /// Sweeps the per-child ownership locks an older build wrote.
    ///
    /// Ownership is the tree's, so the only lock this build writes or reads is
    /// the root's. Anything matching a legacy child layout directly under
    /// `subagents/` — `<child>/owner.lock` on unix, `<child-id>.owner.lock` as
    /// a Windows sidecar — is dead weight. The sweep is best-effort: a file
    /// another process still holds open simply stays, and is never consulted.
    pub(super) fn remove_legacy_child_locks(&self, root: SessionId) {
        let Ok(entries) = fs::read_dir(self.subagents_dir(root)) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.path().is_dir() {
                if name.parse::<SessionId>().is_ok() {
                    let _ = fs::remove_file(entry.path().join(OWNER_LOCK_FILE));
                }
            } else if name
                .strip_suffix(OWNER_LOCK_SUFFIX)
                .is_some_and(|id| id.parse::<SessionId>().is_ok())
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    /// Residency-only summary lookup (never opens a log, never completes a tree).
    ///
    /// This is the store's *non-triggering* summary read: `children`, the durable
    /// index rewrite and the listings want the cache exactly as it stands. A
    /// caller serving a session has to go through [`Self::summary`], which proves
    /// the cache current first (§3.2).
    fn cached_summary(&self, id: SessionId) -> Option<SessionSummary> {
        let residency = self
            .residency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(session) = residency.resident.get(&id) {
            return Some(summary_from_projection(session));
        }
        residency.evicted.get(&id).cloned()
    }

    /// Whether `id`'s child directory under `root` exists, i.e. the session has
    /// been published. A buffered child is in memory only and must stay out of
    /// the durable cache.
    fn is_published_child(&self, root: SessionId, id: SessionId) -> bool {
        self.path_for(SessionLocation::Child { root }, id).is_dir()
    }

    /// Rebuilds a root's child-summary cache and atomically rewrites it, whole
    /// (§3.4), when it changed. Nothing syncs it: each entry read is checked
    /// against its child's own `metadata`, and a missing or damaged file is
    /// rebuilt. A tree another process holds keeps the file that process wrote,
    /// unless it leaves out a child.
    fn persist_subagent_index(&self, root: SessionId) -> Result<(), SessionError> {
        // Rebuilt from shared state and written whole: two rebuilds of one
        // root run one at a time, so the later state is the one that lands.
        let gate = keyed_gate(&self.index_locks, root);
        let _rebuilding = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.persist_subagent_index_locked(root)
    }

    /// Rebuilds the index with this root's index gate already held.
    fn persist_subagent_index_locked(&self, root: SessionId) -> Result<(), SessionError> {
        let cached = self
            .trees
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&root)
            .map(|state| state.terminal_runs.clone())
            .unwrap_or_default();
        let holds = self.holds_tree(root);
        let path = self.subagent_index_path(root);
        // A `SubagentIndex`, written one entry at a time to digest each.
        let mut bytes =
            format!("{{\"version\":{SUBAGENT_INDEX_VERSION},\"children\":[").into_bytes();
        let mut indexed = HashMap::new();
        for id in self.tree_members(root) {
            let runs = cached.get(&id).cloned().unwrap_or_default();
            let Some(entry) = self.subagent_index_entry(root, id, runs)? else {
                continue;
            };
            if !indexed.is_empty() {
                bytes.push(b',');
            }
            bytes.extend_from_slice(&entry);
            indexed.insert(id, entry_digest(&entry));
        }
        bytes.extend_from_slice(b"]}");
        let (repair, written) = self
            .trees
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&root)
            .map(|state| (state.index_repair_pending, state.indexed.clone()))
            .unwrap_or_default();
        let unchanged = match written {
            Some(written) => !repair && written == indexed && path.is_file(),
            // The first time, as after a restart, the file itself says.
            None => fs::read(&path).is_ok_and(|held| held == bytes),
        };
        if !unchanged
            && (!indexed.is_empty() || path.is_file())
            && (repair || !self.held_elsewhere(root))
        {
            write_subagent_index(&path, &bytes)?;
            #[cfg(any(test, feature = "test-support"))]
            self.index_writes
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(state) = self
            .trees
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get_mut(&root)
        {
            state.index_repair_pending = false;
            // Another process may write the file of a tree this one does not hold.
            state.indexed = holds.then_some(indexed);
        }
        Ok(())
    }

    /// Whether a process other than this one holds the tree rooted at `root`.
    fn held_elsewhere(&self, root: SessionId) -> bool {
        let held_here = self
            .ownership
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .trees
            .get(&root)
            .is_some_and(|tree| tree.authority().is_some());
        !held_here && !crate::ownership::is_unheld(&self.tree_root_dir(root)).unwrap_or(false)
    }

    /// What `subagents/index.json` holds of the child `id`; `None` for one it
    /// leaves out.
    fn subagent_index_entry(
        &self,
        root: SessionId,
        id: SessionId,
        terminal_runs: BTreeMap<String, SessionStatus>,
    ) -> Result<Option<Vec<u8>>, SessionError> {
        // Only a published child may be named: the cache is rewritten
        // from inside tree loads and appends, and an entry for a session
        // whose directory does not exist yet is exactly the crash-window
        // staleness startup then has to reject (§3.4, review L10).
        if !self.is_published_child(root, id) {
            return Ok(None);
        }
        let Some(mut summary) = self.cached_summary(id) else {
            return Ok(None);
        };
        // A seed takes these fields from the child's own `metadata`
        // cache, not this index, and its usage from its log. Leave them out so
        // folding an old tree for a read does not rewrite its index to add them.
        summary.meta.attachments.clear();
        summary.meta.last_incoming_message = None;
        summary.meta.settings = Default::default();
        summary.usage = None;
        serde_json::to_vec(&IndexedChild {
            summary,
            terminal_runs,
        })
        .map(Some)
        .map_err(|source| SessionError::Json {
            path: self.subagent_index_path(root),
            source,
        })
    }

    /// Whether `subagents/index.json`, as last written, holds the child `id` as it
    /// is now. The caller holds the root's index gate.
    fn subagent_index_holds(&self, root: SessionId, id: SessionId) -> Result<bool, SessionError> {
        let (written, runs) = {
            let trees = self
                .trees
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(state) = trees.get(&root).filter(|state| !state.index_repair_pending) else {
                return Ok(false);
            };
            (
                state
                    .indexed
                    .as_ref()
                    .and_then(|indexed| indexed.get(&id).copied()),
                state.terminal_runs.get(&id).cloned().unwrap_or_default(),
            )
        };
        let entry = self.subagent_index_entry(root, id, runs)?;
        Ok(entry.map(|entry| entry_digest(&entry)) == written
            && self.subagent_index_path(root).is_file())
    }

    /// Remembers a terminal run status for the delegation registry cache, then
    /// refreshes the owning root's index.
    fn record_terminal_run(
        &self,
        id: SessionId,
        run_id: RunId,
        status: SessionStatus,
    ) -> Result<(), SessionError> {
        let Ok(root) = self.root_of(id) else {
            return Ok(());
        };
        if root == id {
            return Ok(());
        }
        let parent = match self.cached_origin(id) {
            Some(SessionOrigin::Delegated {
                parent_session_id, ..
            }) => parent_session_id,
            _ => root,
        };
        let refreshed = {
            let mut trees = self
                .trees
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let state = trees.entry(root).or_default();
            let siblings = state.children.entry(parent).or_default();
            if !siblings.contains(&id) {
                siblings.push(id);
            }
            state
                .terminal_runs
                .entry(id)
                .or_default()
                .insert(run_id.to_string(), status)
                .is_none()
        };
        if refreshed {
            self.persist_subagent_index(root)?;
        }
        Ok(())
    }

    /// Terminal run statuses for a child, served from the index/tree cache
    /// without paging the child log (§4.1.3).
    #[allow(dead_code)] // consumed by the delegation registry rebuild (P2)
    pub fn terminal_run_status(&self, id: SessionId, run_id: RunId) -> Option<SessionStatus> {
        let root = self.root_of(id).ok()?;
        let trees = self
            .trees
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        trees
            .get(&root)?
            .terminal_runs
            .get(&id)?
            .get(&run_id.to_string())
            .copied()
    }

    pub fn session_usage(
        &self,
        id: SessionId,
    ) -> Result<cookie_agent_protocol::SessionUsageResult, SessionError> {
        // Terminal run records are the source of truth once the tree is complete
        // and every run has closed (§3.4.1, review L14); before that the durable
        // store simply has no answer, and the fold's stamps are reported so the
        // number never reads lower than the transcript footer.
        //
        // `summary` is what makes that "once" real: it completes the owning root's
        // tree before serving, so a cost question about an unloaded tree is
        // answered from the bulk pass instead of from the pre-load cache (§3.2).
        let mut usage = self.summary(id)?.usage_rollup;
        if usage.request_count == 0 {
            // A summary that arrived without usage — a session whose metadata cache
            // had to be rebuilt, or one that was seeded from discovery alone — is
            // not an answer to "what did this session cost": fold its log, which is
            // the same stamped accounting the transcript footer shows.
            usage = self.get(id)?.usage_rollup.clone();
        }
        Ok(cookie_agent_protocol::SessionUsageResult {
            session: id,
            usage: crate::usage::with_pricing(usage),
            session_count: None,
            storage_bytes: None,
        })
    }

    /// The bytes `id`'s own files take on disk, as file sizes: its folder,
    /// without a root's `subagents/` folder, so a tree's sessions add up
    /// without counting a child twice. A root's figure includes the tree's
    /// blobs. Read each time it is asked; entries that vanish during the
    /// walk, and symbolic links, count for nothing.
    pub fn storage_bytes(&self, id: SessionId) -> Result<u64, SessionError> {
        let dir = match self.resolve_dir(id) {
            Ok(dir) => dir,
            Err(SessionError::Archived(_)) => {
                return Ok(self.archived_storage_bytes(id).unwrap_or(0));
            }
            Err(error) => return Err(error),
        };
        let mut total = 0_u64;
        let mut pending = vec![(dir, true)];
        while let Some((dir, top)) = pending.pop() {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                if top && entry.file_name() == SUBAGENTS_DIR {
                    continue;
                }
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if kind.is_dir() {
                    pending.push((entry.path(), false));
                } else if kind.is_file()
                    && let Ok(metadata) = entry.metadata()
                {
                    total = total.saturating_add(metadata.len());
                }
            }
        }
        Ok(total)
    }

    /// Counts one `events.jsonl` open+fold of `id` (§8.2 #5 counts reads, not
    /// load attempts, so a hidden second fold cannot hide behind a cached flag).
    fn note_log_open(&self, id: SessionId) {
        #[cfg(any(test, feature = "test-support"))]
        {
            *self
                .log_opens
                .lock()
                .expect("log open counter lock poisoned")
                .entry(id)
                .or_insert(0) += 1;
        }
        #[cfg(not(any(test, feature = "test-support")))]
        let _ = id;
    }

    /// How many times this store opened and folded `id`'s `events.jsonl`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn log_open_count(&self, id: SessionId) -> usize {
        *self
            .log_opens
            .lock()
            .expect("log open counter lock poisoned")
            .get(&id)
            .unwrap_or(&0)
    }

    #[must_use]
    pub fn is_resident(&self, id: SessionId) -> bool {
        self.residency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .resident
            .contains_key(&id)
    }

    /// Resident delegated sessions per root tree, for the per-tree residency
    /// cap (tree-local C10).
    #[must_use]
    pub fn resident_subagent_counts(&self) -> HashMap<SessionId, usize> {
        let mut counts = HashMap::new();
        for session in self
            .residency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .resident
            .values()
        {
            if let SessionOrigin::Delegated {
                root_session_id, ..
            } = session.meta.origin
            {
                *counts.entry(root_session_id).or_insert(0) += 1;
            }
        }
        counts
    }

    /// The store, `<data_root>/sessions/`: `layout.json`, the activity
    /// journals, the runtime revision index, and the month folders of roots.
    #[must_use]
    pub fn sessions_dir_path(&self) -> &Path {
        &self.sessions_dir
    }

    /// The folder of the root session `id`, whether or not it exists.
    #[must_use]
    pub fn root_dir(&self, id: SessionId) -> PathBuf {
        self.root_path(id)
    }

    #[must_use]
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// Best-effort directory for `id`, *without* locating anything: an unknown id
    /// is guessed as a root, which is structurally wrong for a child. Production paths must use [`Self::resolve_dir`]; this stays
    /// available to tests, which know where they put their own fixtures.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn session_dir(&self, id: SessionId) -> PathBuf {
        self.cached_location(id)
            .map(|location| self.path_for(location, id))
            .unwrap_or_else(|| self.root_path(id))
    }

    /// Metadata cache path to *read*.
    pub fn meta_cache_path(&self, id: SessionId) -> Result<PathBuf, SessionError> {
        Ok(meta_path(&self.resolve_dir(id)?))
    }

    pub fn is_persisted(&self, id: SessionId) -> Result<bool, SessionError> {
        Ok(self.resident_log(id)?.1)
    }

    /// Every direct child of `parent`, resolved by placement, preferring live
    /// summaries to disk caches. Fails if the tree itself cannot be completed;
    /// a missing index is recoverable (§3.4).
    pub fn children(&self, parent: SessionId) -> Result<Vec<ChildSummary>, SessionError> {
        let mut children = self.tree_child_ids(parent)?;
        Ok(children
            .remove(&parent)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|id| self.child_summary(id))
            .collect())
    }

    /// Takes one membership snapshot of the tree containing `id`, bucketed by
    /// parent. Includes live, not-yet-published children. Walkers can reuse it
    /// without rescanning the flat `subagents/` directory at each node.
    pub fn tree_child_ids(
        &self,
        id: SessionId,
    ) -> Result<HashMap<SessionId, Vec<SessionId>>, SessionError> {
        self.ensure_tree_for(id)?;
        let root = self.root_of(id)?;
        self.discover_filed_children(root)?;
        let mut children = self
            .trees
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&root)
            .map(|state| state.children.clone())
            .unwrap_or_default();
        // Placement plus origin also covers children seeded from a foreign
        // owner's new index after our local tree load finished.
        for id in self.located_children(root) {
            let parent = match self.cached_origin(id) {
                Some(SessionOrigin::Delegated {
                    parent_session_id, ..
                }) => parent_session_id,
                Some(_) => root,
                None => continue,
            };
            children.entry(parent).or_default().push(id);
        }
        for siblings in children.values_mut() {
            siblings.sort_unstable();
            siblings.dedup();
            siblings.retain(|id| self.is_known(*id));
        }
        Ok(children)
    }

    /// Discover children published since the bulk load (including by another
    /// process). Check membership against the entire root, not just the bucket
    /// being listed. The settled path doesn't reopen metadata or the index.
    fn discover_filed_children(&self, root: SessionId) -> Result<(), SessionError> {
        // Finishes what a crash left of an archive first, so its folders are
        // never adopted.
        self.child_archives(root);
        let filed = self.scan_child_dirs(root, true)?;
        let known = |id| {
            self.cached_location(id) == Some(SessionLocation::Child { root }) && self.is_known(id)
        };
        let index_missing = || !filed.is_empty() && !self.subagent_index_path(root).is_file();
        let index_state = || {
            self.trees
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(&root)
                .map(|state| (state.loaded, state.index_repair_pending))
                .unwrap_or_default()
        };
        if filed.iter().copied().all(known) && !index_missing() && index_state() == (true, false) {
            return Ok(());
        }

        // Serialize discovery with index writers. Seed first so a new child
        // that another owner already indexed does not cause a local rewrite.
        let gate = keyed_gate(&self.index_locks, root);
        let _repair = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.seed_tree_from_index(root);
        for id in filed.iter().copied() {
            if !known(id) {
                // Do not report a partial tree when reachability callers need
                // to know about a filed member whose metadata cannot be read.
                self.adopt_filed_child(root, id)?;
            }
        }
        if index_missing() {
            self.mark_index_repair_pending(root);
        }
        if index_state().1 {
            // Keep pending set on error, so the next walk retries even though
            // the new children are already known in memory.
            self.persist_subagent_index_locked(root)?;
        }
        Ok(())
    }

    fn mark_index_repair_pending(&self, root: SessionId) {
        self.trees
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(root)
            .or_default()
            .index_repair_pending = true;
    }

    /// Whether `id` is a root of this store — by cached placement or by the
    /// top-level directory it lives in. A root can never be another tree's child,
    /// and trusting an index entry that says otherwise would give a real root a
    /// wrong-layout path (review L9).
    fn is_indexed_root(&self, id: SessionId) -> bool {
        matches!(self.cached_location(id), Some(SessionLocation::Root))
            || self.root_path(id).is_dir()
    }

    /// Checks one `index.json` entry against the directory it claims: the child
    /// directory must exist, must not be a root of this store, and its own
    /// metadata cache must parse, name that directory, and place it inside
    /// `root`. `None` means "ignore the entry" — never an error (§3.4).
    fn validated_index_child(&self, root: SessionId, id: SessionId) -> Option<SessionMeta> {
        let dir = self.path_for(SessionLocation::Child { root }, id);
        if !dir.is_dir() {
            eprintln!("subagent index for {root} names {id}, which has no directory");
            return None;
        }
        if self.root_path(id).is_dir() {
            eprintln!("subagent index for {root} names root session {id}; ignored");
            return None;
        }
        let meta = match self.read_meta(id, &dir) {
            Ok(meta) => meta,
            Err(error) => {
                eprintln!("subagent index for {root}: child {id} is unreadable: {error}");
                return None;
            }
        };
        match meta.origin {
            SessionOrigin::Delegated {
                root_session_id, ..
            } if root_session_id == root => {}
            _ => {
                eprintln!("subagent index for {root} names {id}, which is not in its tree");
                return None;
            }
        }
        Some(meta)
    }

    /// Adopts a child published before its index entry (e.g. after a crash).
    /// The caller batches durable repair for all discoveries in the root.
    fn adopt_filed_child(&self, root: SessionId, id: SessionId) -> Result<(), SessionError> {
        let dir = self.path_for(SessionLocation::Child { root }, id);
        let meta = match self.read_meta(id, &dir) {
            Ok(meta) => meta,
            Err(SessionError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                // No metadata yet: ignore an empty publication scaffold, but
                // do not hide a file whose events may already retain artifacts.
                let path = dir.join(EVENTS_FILE);
                return match fs::metadata(&path) {
                    Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    Err(source) => Err(SessionError::Io { path, source }),
                    Ok(_) => Err(SessionError::Io {
                        path: meta_path(&dir),
                        source,
                    }),
                };
            }
            Err(error) => return Err(error),
        };
        let parent = match meta.origin {
            SessionOrigin::Delegated {
                parent_session_id, ..
            } => parent_session_id,
            _ => root,
        };
        // Mark this before installing membership: another reader seeing the
        // child in memory must also see that its repair has not completed.
        self.mark_index_repair_pending(root);
        self.record_location(id, SessionLocation::Child { root });
        self.cache_summary(
            id,
            SessionSummary {
                meta,
                usage: None,
                usage_rollup: UsageRollup::default(),
            },
        );
        self.record_child_edge(root, parent, id);
        Ok(())
    }

    /// Project of a session that has already been loaded, inheriting its
    /// root's project without opening or rebuilding either session log.
    pub fn project_of_loaded_session(&self, id: SessionId) -> Option<ProjectId> {
        let meta = self.summary_meta(id).ok()?;
        match meta.origin {
            SessionOrigin::Root => meta.project,
            SessionOrigin::Delegated {
                root_session_id, ..
            } => self.summary_meta(root_session_id).ok()?.project,
        }
    }

    /// Metadata for a tree member without rebuilding its log.
    fn summary_meta(&self, id: SessionId) -> Result<SessionMeta, SessionError> {
        if let Some(session) = self.get_resident(id) {
            return Ok(session.meta.clone());
        }
        if let Some(summary) = self.cached_summary(id) {
            return Ok(summary.meta);
        }
        // Tree assembly must never page a child log in implicitly.
        Err(SessionError::Missing(id))
    }

    /// Listing view of one child, preferring the live projection for resident
    /// sessions and the summary cache otherwise.
    fn child_summary(&self, id: SessionId) -> Option<ChildSummary> {
        if let Some(session) = self.get_resident(id) {
            return Some(ChildSummary {
                session_id: session.meta.session_id,
                agent: session.meta.creation_selection.agent.clone(),
                title: session.meta.title.clone(),
                title_updated_seq: session.meta.title_updated_seq,
                status: session.status,
                usage: session.usage.clone(),
            });
        }
        let summary = self.cached_summary(id)?;
        Some(ChildSummary {
            session_id: summary.meta.session_id,
            agent: summary.meta.creation_selection.agent.clone(),
            title: summary.meta.title.clone(),
            title_updated_seq: summary.meta.title_updated_seq,
            status: summary.meta.status,
            usage: summary.usage,
        })
    }

    pub fn tree(&self, id: SessionId) -> Result<SessionTree, SessionError> {
        if let Some(at) = self.archived_location(id) {
            return self.archived_tree(id, at);
        }
        let mut children = self.tree_child_ids(id)?;
        let root = self.root_of(id)?;
        // Archived subagents join the tree from its index.
        let mut archived = HashMap::new();
        for member in self.archived_members(root) {
            let meta = member.summary.meta;
            if let SessionOrigin::Delegated {
                parent_session_id, ..
            } = meta.origin
            {
                let siblings = children.entry(parent_session_id).or_default();
                if !siblings.contains(&meta.session_id) {
                    siblings.push(meta.session_id);
                }
            }
            archived.insert(meta.session_id, meta);
        }
        let mut metadata = HashMap::new();
        metadata.insert(id, self.get(id)?.metadata());
        let mut queue = children.get(&id).cloned().unwrap_or_default();
        while let Some(current) = queue.pop() {
            if metadata.contains_key(&current) {
                continue;
            }
            let meta = match archived.remove(&current) {
                Some(meta) => meta,
                None => self.summary_meta(current)?,
            };
            metadata.insert(current, meta);
            if let Some(descendants) = children.get(&current) {
                queue.extend(descendants);
            }
        }

        fn build_tree(
            id: SessionId,
            metadata: &mut HashMap<SessionId, SessionMeta>,
            children: &HashMap<SessionId, Vec<SessionId>>,
        ) -> Result<SessionTree, SessionError> {
            let session = metadata.remove(&id).ok_or(SessionError::Missing(id))?;
            let mut subtrees = Vec::new();
            for &child in children.get(&id).into_iter().flatten() {
                // Consume each member once, even if stale edges name it twice
                // or form a cycle.
                if metadata.contains_key(&child) {
                    subtrees.push(build_tree(child, metadata, children)?);
                }
            }
            Ok(SessionTree {
                session,
                children: subtrees,
            })
        }

        build_tree(id, &mut metadata, &children)
    }

    pub fn release_ownership(&self) {
        // The sessions leave memory with this, before any lock.
        let resident = self
            .residency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .resident
            .keys()
            .copied()
            .collect::<Vec<_>>();
        for id in resident {
            self.refresh_state(id, |log| {
                log.state_behind().is_some_and(|behind| behind > 0)
            });
        }
        self.release_reviewers();
        self.closed.store(true, Ordering::Release);
        let _mutation = self.lock_mutation();
        *self
            .artifact_cleanup
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Default::default();
        // Best effort, like the writer suspension below: a tip an in-run append
        // deferred is written before the tree is released to other processes.
        let stale = self
            .residency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .stale_meta_caches
            .iter()
            .copied()
            .collect::<Vec<_>>();
        for id in stale {
            let _ = self.flush_stale_meta_cache(id);
        }
        let unjournaled = self
            .residency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .unjournaled
            .iter()
            .copied()
            .collect::<Vec<_>>();
        for id in unjournaled {
            self.journal_if_behind(id);
        }
        for session in self.all() {
            session.log.suspend_writer();
            self.refresh_child_recovery(&session);
        }
        // Dropping every tree entry drops every tree lock and every tree
        // authority, which invalidates all of their logs at once.
        let mut ownership = self
            .ownership
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        ownership.trees.clear();
        ownership.writable.clear();
        ownership.adopting.clear();
    }

    fn ensure_open(&self) -> Result<(), SessionError> {
        if self.closed.load(Ordering::Acquire) {
            Err(SessionError::StoreClosed)
        } else {
            Ok(())
        }
    }
}

impl Drop for SessionStore {
    fn drop(&mut self) {
        self.release_ownership();
    }
}

/// Removes a member from the owner set as one durable directory move. A
/// crash during recursive unlink can only leave a hidden tombstone, not a
/// published log missing its owner records (or a log whose deletion returns
/// on a power failure after a janitor has collected its blobs).
fn retire_member_dir(directory: &Path) -> Result<(), SessionError> {
    let parent = directory.parent().expect("session member has a parent");
    let tombstone = parent.join(format!(".retired-{}.tmp", SessionId::new_v7()));
    match fs::rename(directory, &tombstone) {
        Ok(()) => fsync_directory(parent)?,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(SessionError::Io {
                path: directory.to_owned(),
                source,
            });
        }
    }
    if let Err(error) = fs::remove_dir_all(&tombstone) {
        eprintln!(
            "could not remove retired session member {}: {error}",
            tombstone.display()
        );
    }
    Ok(())
}

/// The gate for `key` in a map of lazily created per-session gates.
/// Moves the blobs of a prepared `blobs/` folder into the tree's, then
/// removes it. A blob the tree has already is the same content.
fn merge_blobs(prepared: &Path, into: &Path) -> Result<(), SessionError> {
    let io_error = |path: &Path| {
        let path = path.to_owned();
        move |source| SessionError::Io { path, source }
    };
    for entry in fs::read_dir(prepared).map_err(io_error(prepared))? {
        let entry = entry.map_err(io_error(prepared))?;
        let destination = into.join(entry.file_name());
        if destination.symlink_metadata().is_ok() {
            fs::remove_file(entry.path()).map_err(io_error(&entry.path()))?;
        } else {
            fs::rename(entry.path(), &destination).map_err(io_error(&destination))?;
        }
    }
    fs::remove_dir(prepared).map_err(io_error(prepared))?;
    fsync_directory(into).map_err(SessionError::from)
}

/// Trees the background converts at once after the daemon is ready.
const BACKGROUND_CONVERSION_THREADS: usize = 2;

pub(super) fn keyed_gate(
    gates: &Mutex<HashMap<SessionId, Arc<Mutex<()>>>>,
    key: SessionId,
) -> Arc<Mutex<()>> {
    Arc::clone(
        gates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(key)
            .or_insert_with(|| Arc::new(Mutex::new(()))),
    )
}

/// Drops `key`'s gate unless something holds or waits on it: each of those
/// has a handle of its own, taken under the map's lock.
pub(super) fn release_gate(gates: &Mutex<HashMap<SessionId, Arc<Mutex<()>>>>, key: SessionId) {
    let mut gates = gates
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if gates
        .get(&key)
        .is_some_and(|gate| Arc::strong_count(gate) == 1)
    {
        gates.remove(&key);
    }
}

/// What [`SessionStore::resume_fit`] found.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResumeFit {
    /// The cursor no longer matches its timestamp.
    Stale,
    /// The events after the cursor fit the budget.
    Fits,
    /// They do not.
    TooLarge,
}

/// Whether a replay from `cursor` would mix branches: the reader saw the event
/// there at `timestamp`, and a revert has since replaced it (or cut below it).
fn cursor_is_stale(
    log: &EventLog,
    cursor: Option<u64>,
    timestamp: Option<jiff::Timestamp>,
) -> bool {
    match (cursor, timestamp) {
        (Some(cursor), Some(timestamp)) if cursor > 0 => !log.event_matches(cursor, timestamp),
        _ => false,
    }
}

#[cfg(test)]
mod tests;

#[cfg(all(test, windows))]
mod windows_tests {
    use cookie_agent_protocol::{
        AgentMode, AgentRevision, CatalogRevision, ClientRunId, CwdIdentity, EventPayload,
        ModelRevision, ProviderStateRevision, RecipeRegistryRevision, RunId, RuntimeRevision,
        SessionId, SessionOrigin,
    };

    use crate::ownership::owner_lock_path;

    use super::{LAYOUT_MARKER_FILE, SESSION_META_FILE, SESSIONS_ROOT_DIR, SessionStore};

    fn revision(label: char) -> String {
        format!("sha256:{}", label.to_string().repeat(64))
    }

    #[test]
    fn windows_session_store_applies_private_acls_before_use() {
        let temporary = tempfile::tempdir().expect("temporary root");
        let cwd = temporary.path().join("workspace");
        std::fs::create_dir(&cwd).expect("workspace");
        let data = temporary.path().join("data");
        let store = SessionStore::open(&data, &cwd).unwrap_or_else(|error| {
            panic!("Windows session store open failed for data={data:?}, cwd={cwd:?}: {error:?}")
        });
        let sessions_root = store.sessions_dir_path();
        for path in [
            sessions_root.to_owned(),
            sessions_root.join(LAYOUT_MARKER_FILE),
        ] {
            cookie_agent_models::secure_store::verify_windows_private_creation(&path)
                .unwrap_or_else(|error| {
                    panic!("private ACL validation failed for {path:?}: {error:?}")
                });
        }
    }

    #[test]
    fn windows_session_store_uses_preexisting_untrusted_sessions_acl() {
        let temporary = tempfile::tempdir().expect("temporary root");
        let cwd = temporary.path().join("workspace");
        std::fs::create_dir(&cwd).expect("workspace");
        let data = temporary.path().join("data");
        std::fs::create_dir_all(data.join(SESSIONS_ROOT_DIR)).expect("ordinary sessions folder");
        SessionStore::open(&data, &cwd).expect("ordinary existing sessions folder");
    }

    #[test]
    fn windows_buffered_session_persists_private_files_before_writing() {
        let temporary = tempfile::tempdir().expect("temporary root");
        let cwd = temporary.path().join("workspace");
        std::fs::create_dir(&cwd).expect("workspace");
        let data = temporary.path().join("data");
        let store = SessionStore::open(&data, &cwd).expect("session store");
        let session_id = SessionId::new_v7();
        let agent = crate::test_support::agent_snapshot("test", AgentMode::Primary);
        let selection = crate::test_support::run_selection("test");
        let binding = agent.fallback_chain[0].decode().expect("test binding");
        let runtime_revision = RuntimeRevision::new(revision('1')).unwrap();
        let catalog_revision = CatalogRevision::new(revision('2')).unwrap();
        let provider_state_revision = ProviderStateRevision::new(revision('3')).unwrap();
        let model_revision = ModelRevision::new(revision('4')).unwrap();
        let agent_revision = AgentRevision::new(revision('5')).unwrap();
        let recipe_registry_revision = RecipeRegistryRevision::new(revision('6')).unwrap();
        store
            .create(
                session_id,
                cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
                EventPayload::SessionCreated {
                    history_format: cookie_agent_protocol::HISTORY_FORMAT,
                    short_id: "test_00000000".into(),
                    origin: SessionOrigin::Root,
                    cwd_identity: CwdIdentity::new("workspace:test").unwrap(),
                    creation_selection: selection.clone(),
                    creation_agent: Some(Box::new(agent.clone())),
                    delegation_ceiling: None,
                    inherited_models: Vec::new(),
                    cron: None,
                    webhook: None,
                    revisions: cookie_agent_protocol::RuntimeRevisions {
                        runtime_revision: runtime_revision.clone(),
                        catalog_revision: catalog_revision.clone(),
                        provider_state_revision: provider_state_revision.clone(),
                        model_revision: model_revision.clone(),
                        agent_revision: agent_revision.clone(),
                        recipe_registry_revision: recipe_registry_revision.clone(),
                        manifest_revision: binding.manifest_revision.clone(),
                    },
                },
            )
            .expect("buffered session");
        let run_id = RunId::new_v7();
        store
            .append(
                session_id,
                Some(run_id),
                cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
                EventPayload::RunStarted {
                    client_run_id: ClientRunId::new("windows-buffered-session").unwrap(),
                    selection,
                    agent: Some(Box::new(agent)),
                    revisions: Some(cookie_agent_protocol::RuntimeRevisions {
                        runtime_revision,
                        catalog_revision,
                        provider_state_revision,
                        model_revision,
                        agent_revision,
                        recipe_registry_revision,
                        manifest_revision: binding.manifest_revision.clone(),
                    }),
                    internal_agents: crate::test_support::internal_agent_definitions(),
                    input_through_seq: 1,
                },
            )
            .expect("start buffered run");
        store
            .append(
                session_id,
                Some(run_id),
                cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
                EventPayload::UserInputSubmitted {
                    content: "persist me".into(),
                    client_input_id: None,
                },
            )
            .expect("persist first input");

        let session_dir = store.root_dir(session_id);
        for path in [
            session_dir.clone(),
            session_dir.join("events.jsonl"),
            session_dir.join(SESSION_META_FILE),
            owner_lock_path(&session_dir),
        ] {
            cookie_agent_models::secure_store::verify_windows_private_creation(&path)
                .unwrap_or_else(|error| {
                    panic!("private ACL validation failed for {path:?}: {error}")
                });
        }
    }
}

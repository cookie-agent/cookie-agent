//! Delegation-tree loading: gates, folds, harvests, and product delivery.

use super::child_recovery_lifecycle::Candidate;
use super::*;

/// Lazy-tree state for one root session (§3.1 of the storage spec).
#[derive(Debug, Default)]
pub struct TreeState {
    /// The one-time bulk child pass completed *and* the engine accepted its
    /// products. Publication order is
    /// `Unloaded -> Loading -> (products applied + index written) -> Loaded`:
    /// a stale fold, a failed pass or a rejected observer never sets this.
    pub(super) loaded: bool,
    /// A discovery repair has not yet refreshed `index.json`.
    pub(super) index_repair_pending: bool,
    /// The digest of each entry of `index.json` as this store last wrote or found
    /// it; `None` before.
    pub(super) indexed: Option<HashMap<SessionId, u64>>,
    /// Direct children keyed by parent session, covering the whole tree. Edges
    /// come from child `origin` metadata, not from directory nesting: every
    /// descendant of a root is filed one level under `<root>/subagents/`.
    pub(super) children: HashMap<SessionId, Vec<SessionId>>,
    /// Terminal run statuses observed per child, persisted into `index.json`.
    pub(super) terminal_runs: HashMap<SessionId, BTreeMap<String, SessionStatus>>,
    /// Restart-stable tree grants folded in by the bulk load (4.3), retained so
    /// grant rebuilds stay O(cached data) instead of O(logs).
    pub(super) grants: Vec<cookie_agent_protocol::TreeApprovalGrant>,
    /// Children whose logs carry goal-producer state (4.4).
    pub(super) producer_sessions: Vec<SessionId>,
    /// What the loaded children reported about their own role as delegation
    /// parents, harvested by the one fold so a nested registry rebuild never
    /// reopens a child log (4.1.3).
    pub(super) parent_facts: HashMap<SessionId, ParentRunFacts>,
    /// Children whose `index.json` entry disagrees with that session's own
    /// authoritative `metadata` cache. The disagreement is the one thing a
    /// summary cache cannot explain to itself — the session moved after the
    /// index was written — so it marks the cached summary *pre-load data* that
    /// [`SessionStore::summary`] refuses to serve before the tree is complete
    /// (§3.4). Cleared by the bulk pass, which installs the fold's answer.
    pub(super) stale_seeds: HashSet<SessionId>,
    /// Stamped products from slow reads, awaiting a write under tree ownership.
    pub(super) pending_child_recovery: Vec<Candidate>,
}

/// Products of a completed [`SessionStore::load_tree`] pass that the engine
/// folds into its singletons (delegation registry, approvals, producers).
#[derive(Debug)]
pub struct TreeLoadProducts {
    pub root: SessionId,
    /// `(parent_session_id, run_id, payload)` delegation records held in child logs.
    pub delegations: Vec<(
        SessionId,
        Option<cookie_agent_protocol::RunId>,
        EventPayload,
    )>,
    /// Restart-stable tree approval grants held in child logs.
    pub grants: Vec<cookie_agent_protocol::TreeApprovalGrant>,
    /// Children whose logs carry goal-producer state needing reconciliation.
    pub producer_sessions: Vec<SessionId>,
    pub producer_projections: Vec<(SessionId, crate::goal_projection::GoalProducerProjection)>,
    /// Every child summary the pass produced, for usage and listing caches.
    pub summaries: Vec<SessionSummary>,
    /// Per-child delegation-parent facts (4.1.3).
    pub parent_facts: HashMap<SessionId, ParentRunFacts>,
}

impl TreeLoadProducts {
    pub(super) fn for_root(root: SessionId) -> Self {
        Self {
            root,
            delegations: Vec::new(),
            grants: Vec::new(),
            producer_sessions: Vec::new(),
            producer_projections: Vec::new(),
            summaries: Vec::new(),
            parent_facts: HashMap::new(),
        }
    }
}

/// What the delegation registry needs about a session acting as a delegation
/// *parent*, harvested from that parent's own log while it is folded (4.1.3).
/// Carrying these facts is what lets a nested registry rebuild run without
/// reopening a child log for queued-delegation lookups.
#[derive(Clone, Debug)]
pub struct ParentRunFacts {
    /// Tree root the parent belongs to (the parent itself when it is a root).
    pub root_session_id: SessionId,
    /// The parent is itself delegated, which suppresses its background slot.
    pub delegated: bool,
    /// `(parent run, child)` pairs of queued delegations: the run of each
    /// `queued` stage, paired with the child its invocation started.
    pub queued: Vec<(cookie_agent_protocol::RunId, SessionId)>,
    /// Delegations whose delivery a producer message already accepted.
    pub producer_accepted: Vec<cookie_agent_protocol::InvocationId>,
    /// Runs of this parent that reached `Interrupted`.
    pub interrupted_runs: Vec<cookie_agent_protocol::RunId>,
}

impl ParentRunFacts {
    /// The facts of one already-read projection, from what its log folded. Never
    /// reads a log.
    pub(super) fn from_projection(projection: &SessionProjection) -> Self {
        let state = projection.log.state();
        Self::from_parts(
            &projection.meta,
            state.harvest().queued().to_vec(),
            state.harvest().producer_accepted().to_vec(),
            interrupted_runs(projection),
        )
    }

    fn from_parts(
        meta: &SessionMeta,
        queued: Vec<(RunId, SessionId)>,
        producer_accepted: Vec<cookie_agent_protocol::InvocationId>,
        interrupted_runs: Vec<RunId>,
    ) -> Self {
        let (root_session_id, delegated) = match meta.origin {
            SessionOrigin::Delegated {
                root_session_id, ..
            } => (root_session_id, true),
            _ => (meta.session_id, false),
        };
        Self {
            root_session_id,
            delegated,
            queued,
            producer_accepted,
            interrupted_runs,
        }
    }
}

fn interrupted_runs(projection: &SessionProjection) -> Vec<RunId> {
    projection
        .runs
        .iter()
        .filter(|(_, run)| run.status == SessionStatus::Interrupted)
        .map(|(id, _)| *id)
        .collect()
}

fn terminal_runs(projection: &SessionProjection) -> BTreeMap<RunId, SessionStatus> {
    projection
        .runs
        .iter()
        .filter(|(_, run)| is_terminal_status(run.status))
        .map(|(id, run)| (*id, run.status))
        .collect()
}

/// The complete contribution of a settled child that has no complex harvest.
/// It is not a projection: it cannot serve history or be adopted for writes.
/// No grant, delegation payload, producer message or turn content is copied.
#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SavedChild {
    meta: SessionMeta,
    #[serde(deserialize_with = "serde::Deserialize::deserialize")]
    usage: Option<Usage>,
    // SessionSummary's wire encoding omits observations and overflow flags.
    // These are part of the actual in-memory tree-load product.
    #[serde(with = "super::fold::rollup_whole")]
    usage_rollup: UsageRollup,
    terminal_runs: BTreeMap<RunId, SessionStatus>,
    // Preserve the full projection's order, not the terminal map's key order.
    interrupted_runs: Vec<RunId>,
    /// What the latest run said last, which archiving keeps. `None` when it is
    /// longer than [`Self::MAX_TEXT_BYTES`]: the log has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) last_text: Option<String>,
}

impl SavedChild {
    // Cheap preflight for the largest repeated fields before cloning them.
    // The encoder still applies the real byte cap; these are not fold limits.
    const MAX_RUNS: usize = 2_048;
    const MAX_MODELS: usize = 256;
    /// Small enough that text of any kind fits the file beside the rest.
    const MAX_TEXT_BYTES: usize = 16 * 1024;

    /// Capture only facts that can substitute for the *whole* contribution of
    /// this child. If anything would need a more complicated (or potentially
    /// sensitive) product, require the normal fold, including its taint checks.
    pub(super) fn capture(projection: &SessionProjection) -> Option<Self> {
        if projection.runs.len() > Self::MAX_RUNS
            || projection.usage_rollup.by_model.len() > Self::MAX_MODELS
            || !Self::eligible_meta(&projection.meta, projection.meta.session_id)
            || projection.log.is_render_only()
            || !projection.log.diagnostics().is_empty()
            || projection
                .runs
                .values()
                .any(|run| !is_terminal_status(run.status))
        {
            return None;
        }
        let state = projection.log.state();
        let harvest = state.harvest();
        if !harvest.grants().is_empty()
            || !harvest.delegations().is_empty()
            || !harvest.queued().is_empty()
            || !harvest.producer_accepted().is_empty()
            || !state.queue().is_empty()
            || !state.carried_inputs().is_empty()
            || !state.runless_pending_inputs().is_empty()
            // One its ended run left open waits for nobody: resuming the child
            // cancels it. Every run here has ended.
            || state.open_approvals().any(|open| open.run.is_none())
            || crate::goal_projection::producer_state_pending(
                &state.producers(),
                state.run_streak().held,
            )
        {
            return None;
        }
        let SessionSummary {
            meta,
            usage,
            usage_rollup,
        } = summary_from_projection(projection);
        let child = Self {
            meta,
            usage,
            usage_rollup,
            terminal_runs: terminal_runs(projection),
            interrupted_runs: interrupted_runs(projection),
            last_text: super::last_text::last_text(&projection.log)
                .ok()
                .filter(|text| text.len() <= Self::MAX_TEXT_BYTES),
        };
        child.valid_for(projection.meta.session_id).then_some(child)
    }

    fn eligible_meta(meta: &SessionMeta, id: SessionId) -> bool {
        let SessionOrigin::Delegated {
            root_session_id,
            parent_session_id,
            depth,
            ..
        } = meta.origin
        else {
            return false;
        };
        meta.session_id == id
            && root_session_id != id
            && parent_session_id != id
            && depth > 0
            && (depth == 1) == (root_session_id == parent_session_id)
            && meta.validate().is_ok()
            && is_terminal_status(meta.status)
            && meta.skipped_events.is_empty()
            && meta.waiting_on.is_empty()
            && meta.queue.is_empty()
            && meta.needs_you.is_empty()
    }

    /// Structural checks for decoded products, in addition to the I/O layer's
    /// version, identity, stamp and checksum checks. Placement is checked at use.
    pub(super) fn valid_for(&self, id: SessionId) -> bool {
        if self.terminal_runs.len() > Self::MAX_RUNS
            || self.interrupted_runs.len() > self.terminal_runs.len()
            || self.usage_rollup.by_model.len() > Self::MAX_MODELS
            || !Self::eligible_meta(&self.meta, id)
            || self
                .terminal_runs
                .values()
                .any(|status| !is_terminal_status(*status))
        {
            return false;
        }
        let mut interrupted = HashSet::new();
        self.interrupted_runs.iter().all(|id| {
            interrupted.insert(*id)
                && self.terminal_runs.get(id) == Some(&SessionStatus::Interrupted)
        }) && interrupted.len()
            == self
                .terminal_runs
                .values()
                .filter(|status| **status == SessionStatus::Interrupted)
                .count()
    }

    fn apply(self, fold: &mut TreeFold) {
        let facts =
            ParentRunFacts::from_parts(&self.meta, Vec::new(), Vec::new(), self.interrupted_runs);
        fold.apply_child(
            SessionSummary {
                meta: self.meta,
                usage: self.usage,
                usage_rollup: self.usage_rollup,
            },
            self.terminal_runs,
            facts,
        );
    }
}

fn belongs_to_tree(meta: &SessionMeta, root: SessionId) -> bool {
    matches!(meta.origin, SessionOrigin::Delegated { root_session_id, .. } if root_session_id == root)
}

/// Where one root's lazy tree load stands (§3.1). The gate is what a concurrent
/// trigger waits on, so `Loaded` is only ever observed after the products of the
/// pass were applied.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TreeLoadStatus {
    /// No pass has completed.
    #[default]
    Unloaded,
    /// A pass owns the root: either folding, or delivering products it installed.
    Loading,
    /// Installed and durable, but the engine rejected the products. Retryable
    /// without a second fold: the queued products are delivered again.
    Pending,
    /// Fold complete, index durable, products applied.
    Loaded,
}

/// Per-root load gate: a driver marker plus the waiters a completing load wakes.
/// Deliberately *not* a plain mutex — the observer callback must run with no
/// store lock held (D3) while concurrent triggers still cannot take the fast
/// path, so waiters park on a completion record instead of on the guard.
#[derive(Debug, Default)]
pub(super) struct TreeGate {
    pub(super) status: Mutex<TreeLoadStatus>,
    pub(super) ready: Condvar,
}

impl TreeGate {
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn status(&self) -> TreeLoadStatus {
        *self
            .status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Publishes a new status and wakes every waiter.
    pub(super) fn settle(&self, status: TreeLoadStatus) {
        *self
            .status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = status;
        self.ready.notify_all();
    }

    /// Claims the right to drive one load cycle, or `None` when the tree is
    /// already loaded.
    pub(super) fn acquire(&self) -> Option<TreeLoadStatus> {
        let mut status = self
            .status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            match *status {
                TreeLoadStatus::Loaded => return None,
                TreeLoadStatus::Loading => {
                    status = self
                        .ready
                        .wait(status)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
                _ => {
                    let from = *status;
                    *status = TreeLoadStatus::Loading;
                    drop(status);
                    return Some(from);
                }
            }
        }
    }
}

/// Completed loads waiting for the engine hook that consumes them (D5).
#[derive(Default)]
pub(super) struct PendingLoads {
    /// Engine hook installed by [`SessionStore::set_tree_load_observer`].
    pub(super) observer: Option<Arc<dyn TreeLoadObserver>>,
    /// Products of finished passes, keyed by root, each claimed exactly once.
    pub(super) queued: HashMap<SessionId, Arc<TreeLoadProducts>>,
    /// Roots whose own driver thread is delivering their products right now, so
    /// a drain from another thread can never claim them a second time.
    pub(super) driving: HashSet<SessionId>,
}

impl std::fmt::Debug for PendingLoads {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PendingLoads")
            .field("observer", &self.observer.is_some())
            .field("queued", &self.queued.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// Callback the engine installs so store-side tree loads reach engine singletons
/// even when the load was triggered from inside the store. A failing observer
/// fails the load, so the access that triggered it fails closed, and its
/// products stay queued for the next attempt rather than being dropped.
pub trait TreeLoadObserver: Send + Sync {
    fn tree_loaded(&self, products: Arc<TreeLoadProducts>) -> Result<(), TreeLoadRejection>;
}

/// Why the engine rejected a tree load's products. The engine reports its
/// own error type, which [`SessionError::TreeRejected`] carries back to it.
pub type TreeLoadRejection = Box<dyn std::error::Error + Send + Sync>;

/// How many unlocked folds a load may lose to a concurrent writer before the
/// pass falls back to folding with `mutation` held (L1).
pub(super) const TREE_LOAD_RACES: usize = 3;

/// A browse may leave candidates in memory until ownership is acquired.
/// Limit each tree's staged recovery data independently of its child count.
const CHILD_RECOVERY_BACKFILL_BYTES: usize = 8 * 1024 * 1024;

/// How many driver turns one [`SessionStore::load_tree`] call allows itself:
/// a fold, plus a couple of handovers around a rejected load.
pub(super) const TREE_LOAD_TURNS: usize = 4;

/// Outcome of trying to publish one fold.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Install {
    /// The fold still matches what is on disk and in memory: installed.
    Published,
    /// A writer moved a child (or added one) underneath the read phase: the
    /// fold is stale and was *not* installed.
    Stale,
}

/// Before/after proof that one session log did not move while it was folded.
///
/// Ordinary folds use this signal, deliberately not just a durable byte count:
/// a resident log holds its newest records in a buffered writer, so the file
/// can stay the same size while the log moves. Cache hits instead require
/// nonresidency and revalidate their exact on-disk source stamps.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LogFingerprint {
    /// Tip of this process's resident log for the session (`None` when the
    /// session is not resident and the fold read the file itself).
    pub resident_tip: Option<u64>,
    /// Bytes of `events.jsonl` visible on disk.
    pub durable_len: u64,
}

/// Sources a cache hit depended on, rechecked before it can be installed.
struct RecoveredChild {
    id: SessionId,
    log: PathBuf,
    stamp: child_recovery::Stamp,
}

/// One read phase of a tree load: what was harvested, plus the fingerprints and
/// the child listing that prove the harvest is still current when it is
/// installed.
pub(super) struct TreeFold {
    pub(super) products: TreeLoadProducts,
    /// Children the pass based itself on, in directory order.
    pub(super) children: Vec<SessionId>,
    /// Log fingerprints taken before ordinary folds (including the root).
    pub(super) fingerprints: HashMap<SessionId, LogFingerprint>,
    /// Stronger proofs required for children that skipped opening their log.
    recovered: Vec<RecoveredChild>,
    /// Slow folds eligible to backfill the cache once installed and owned.
    pending_child_recovery: Vec<Candidate>,
    /// Every grant the pass saw, restart-stable or not (§4.3).
    pub(super) tree_grants: Vec<cookie_agent_protocol::TreeApprovalGrant>,
    pub(super) edges: HashMap<SessionId, Vec<SessionId>>,
    pub(super) terminal_runs: HashMap<SessionId, BTreeMap<String, SessionStatus>>,
    /// The root's own summary, folded by the same pass so asking for it
    /// afterwards never reads the root log again (tree-local C6). Kept apart
    /// from `products.summaries`, which describe the children only.
    pub(super) root_summary: Option<SessionSummary>,
}

impl TreeFold {
    pub(super) fn for_root(root: SessionId) -> Self {
        Self {
            products: TreeLoadProducts::for_root(root),
            children: Vec::new(),
            fingerprints: HashMap::new(),
            recovered: Vec::new(),
            pending_child_recovery: Vec::new(),
            tree_grants: Vec::new(),
            edges: HashMap::new(),
            terminal_runs: HashMap::new(),
            root_summary: None,
        }
    }

    /// Records one folded log contributes to the engine, whoever holds it in the
    /// tree: grants, delegation records (each lives in its parent's log), and
    /// goal-producer state. All of it is what the log folded, so this reads no log.
    fn harvest_records(&mut self, projection: &SessionProjection) {
        let state = projection.log.state();
        let harvest = state.harvest();
        // What its log recorded before format 9, and what a root's settings
        // hold since (`docs/site/specs/session-setup.md` section 4.6), which
        // can repeat the former.
        for grant in harvest
            .grants()
            .iter()
            .chain(&projection.settings().tree_grants)
        {
            if self
                .tree_grants
                .iter()
                .any(|known| known.grant_id == grant.grant_id)
            {
                continue;
            }
            // The visible-grant rebuild needs every grant; only
            // the approval store filters to restart-stable ones.
            if restart_stable_grant(grant) {
                self.products.grants.push(grant.clone());
            }
            self.tree_grants.push(grant.clone());
        }
        for delegation in harvest.delegations() {
            if !projection
                .log
                .delegation_record_tainted(&delegation.payload, delegation.seq)
            {
                self.products.delegations.push((
                    projection.meta.session_id,
                    delegation.run,
                    delegation.payload.clone(),
                ));
            }
        }
        let producers = state.producers();
        if crate::goal_projection::producer_state_pending(&producers, state.run_streak().held) {
            self.products
                .producer_sessions
                .push(projection.meta.session_id);
            self.products
                .producer_projections
                .push((projection.meta.session_id, (*producers).clone()));
        }
    }

    fn apply_child(
        &mut self,
        summary: SessionSummary,
        runs: BTreeMap<RunId, SessionStatus>,
        facts: ParentRunFacts,
    ) {
        let id = summary.meta.session_id;
        let parent = match summary.meta.origin {
            SessionOrigin::Delegated {
                parent_session_id, ..
            } => parent_session_id,
            _ => self.products.root,
        };
        self.products.summaries.push(summary);
        self.products.parent_facts.insert(id, facts);
        self.edges.entry(parent).or_default().push(id);
        if !runs.is_empty() {
            self.terminal_runs.insert(
                id,
                runs.into_iter()
                    .map(|(id, status)| (id.to_string(), status))
                    .collect(),
            );
        }
    }

    fn harvest_child(&mut self, projection: &SessionProjection) {
        self.harvest_records(projection);
        self.apply_child(
            summary_from_projection(projection),
            terminal_runs(projection),
            ParentRunFacts::from_projection(projection),
        );
    }
}

/// RAII claim on one root's load gate. Publishing a status is deliberate;
/// anything that leaves the turn without one (an IO failure, a `?` return, a
/// panic) restores a *retryable* state and wakes the waiters, so a root can
/// never wedge in `Loading`.
pub(super) struct TreeLoadDriver {
    pub(super) gate: Arc<TreeGate>,
    pub(super) root: SessionId,
    pub(super) settled: bool,
}

impl TreeLoadDriver {
    pub(super) fn new(gate: Arc<TreeGate>, root: SessionId) -> Self {
        TREE_LOAD_DRIVERS.with(|drivers| drivers.borrow_mut().push(root));
        Self {
            gate,
            root,
            settled: false,
        }
    }

    /// Publishes the outcome of this turn and wakes every waiter.
    pub(super) fn settle(&mut self, status: TreeLoadStatus) {
        self.settled = true;
        self.gate.settle(status);
    }

    /// Completes a load: the durable install is already in place, so the store
    /// can be marked loaded before the gate releases the waiters.
    pub(super) fn publish_loaded(&mut self, store: &SessionStore) {
        store.mark_tree_loaded(self.root);
        self.settle(TreeLoadStatus::Loaded);
    }
}

impl Drop for TreeLoadDriver {
    fn drop(&mut self) {
        TREE_LOAD_DRIVERS.with(|drivers| {
            let mut drivers = drivers.borrow_mut();
            if let Some(index) = drivers.iter().position(|id| *id == self.root) {
                drivers.remove(index);
            }
        });
        if !self.settled {
            self.gate.settle(TreeLoadStatus::Unloaded);
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Debug)]
pub(super) struct EvictionTransitionHook {
    pub(super) reached: Mutex<Option<tokio::sync::oneshot::Sender<SessionId>>>,
    pub(super) release: Mutex<std::sync::mpsc::Receiver<()>>,
}

/// Test-only load hook. Hand-written `Debug`: the payload is a `dyn Fn`, and the
/// store derives `Debug`.
#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
#[allow(clippy::type_complexity)]
pub(super) struct TreeLoadReadHook(
    pub(super) std::sync::Mutex<Option<Arc<dyn Fn(SessionId) + Send + Sync>>>,
);

#[cfg(any(test, feature = "test-support"))]
impl TreeLoadReadHook {
    pub(super) fn installed(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some()
    }
}

#[cfg(any(test, feature = "test-support"))]
impl std::fmt::Debug for TreeLoadReadHook {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TreeLoadReadHook")
            .field("installed", &self.installed())
            .finish_non_exhaustive()
    }
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Debug)]
pub(super) struct PublishHook {
    pub(super) reached: std::sync::mpsc::Sender<SessionId>,
    pub(super) release: std::sync::mpsc::Receiver<()>,
}

/// Marks a scope in which reading child event logs is legal (§3.3).
pub(super) struct TreeLoadReads;

impl TreeLoadReads {
    pub(super) fn begin() -> Self {
        TREE_LOAD_READS.with(|depth| depth.set(depth.get() + 1));
        Self
    }

    pub(super) fn active() -> bool {
        TREE_LOAD_READS.with(|depth| depth.get() > 0)
    }
}

impl Drop for TreeLoadReads {
    fn drop(&mut self) {
        TREE_LOAD_READS.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

thread_local! {
    /// Roots this thread is loading, or is delivering the products of. Re-entering
    /// the store from an observer callback must never wait on its own gate.
    pub(super) static TREE_LOAD_DRIVERS: std::cell::RefCell<Vec<SessionId>> = const {
        std::cell::RefCell::new(Vec::new())
    };
}

thread_local! {
    /// Depth of the enclosing `load_tree` read phase on this thread.
    pub(super) static TREE_LOAD_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl SessionStore {
    #[cfg(any(test, feature = "test-support"))]
    pub fn install_eviction_transition_hook_for_test(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<SessionId>,
        std::sync::mpsc::Sender<()>,
    ) {
        let (reached, receiver) = tokio::sync::oneshot::channel();
        let (release, release_receiver) = std::sync::mpsc::channel();
        *self
            .eviction_transition_hook
            .lock()
            .expect("eviction transition hook lock poisoned") = Some(EvictionTransitionHook {
            reached: Mutex::new(Some(reached)),
            release: Mutex::new(release_receiver),
        });
        (receiver, release)
    }

    /// Test-only seam: fires at the end of a bulk load's read phase, right before
    /// the fold is verified and installed, i.e. exactly inside the window a stale
    /// publication would slip through (review L1).
    #[cfg(any(test, feature = "test-support"))]
    pub fn install_tree_load_read_hook_for_test(
        &self,
        hook: impl Fn(SessionId) + Send + Sync + 'static,
    ) {
        *self
            .tree_load_read_hook
            .0
            .lock()
            .expect("hook lock poisoned") = Some(Arc::new(hook));
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn run_tree_load_read_hook(&self, root: SessionId) {
        // Held across the call: the hook runs with no store lock, and a test that
        // appends from inside it must reach the same `mutation` mutex normally.
        let hook = self
            .tree_load_read_hook
            .0
            .lock()
            .expect("hook lock poisoned")
            .clone();
        if let Some(hook) = hook {
            hook(root);
        }
    }

    #[cfg(test)]
    pub(super) fn install_publish_hook_for_test(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<SessionId>,
        std::sync::mpsc::Sender<()>,
    ) {
        let (reached, reached_receiver) = std::sync::mpsc::channel();
        let (release, release_receiver) = std::sync::mpsc::channel();
        *self
            .publish_hook
            .lock()
            .expect("publish hook lock poisoned") = Some(PublishHook {
            reached,
            release: release_receiver,
        });
        (reached_receiver, release)
    }

    /// The root whose tree must be complete before serving `id` (§3.2).
    pub fn ensure_tree_for(&self, id: SessionId) -> Result<(), SessionError> {
        if self.mutation_held() {
            // Deadlock safety net, not a serving path: a caller that takes
            // `mutation` must complete the tree *before* it takes the lock
            // ([`Self::fork`], [`Self::persist_buffered_session`],
            // [`Self::begin_write`]). Reaching this branch means it did, and the
            // load's install phase needs the same lock it already holds.
            return Ok(());
        }
        if self.resolve_dir(id).is_err() {
            // Unknown sessions stay unknown: the caller reports the miss, and a
            // later create can still place them.
            return Ok(());
        }
        let root = match self.cached_location(id) {
            Some(SessionLocation::Child { root }) => root,
            _ => id,
        };
        if TREE_LOAD_DRIVERS.with(|drivers| drivers.borrow().contains(&root)) {
            // This thread owns the load, or runs the observer callback it
            // triggered: the tree is being published right now, and waiting on
            // the gate here would deadlock the callback against its own load.
            return Ok(());
        }
        self.load_tree(root)
    }

    /// Cheap pre-check for a read that can be answered from memory *before* it
    /// reaches [`Self::get`] — a cached summary, a fork source, a buffered
    /// publish. Those paths would otherwise serve pre-load data for a tree whose
    /// bulk pass has not run (§3.2).
    ///
    /// `false` means "a load cannot be pending here", so the caller skips
    /// `ensure_tree_for` entirely and the common already-loaded path stays free:
    /// one placement probe and one tree-state probe, no filesystem access, and
    /// never a load started under `mutation` (a per-root gate guard or the
    /// mutation lock must not be held when a load begins).
    pub(super) fn tree_load_pending_for(&self, id: SessionId) -> bool {
        if self.mutation_held() {
            return false;
        }
        let root = match self.cached_location(id) {
            // Placement is not cached: `ensure_tree_for` has to resolve the
            // directory to know what to load, so let it make that call.
            None => return true,
            Some(SessionLocation::Child { root }) => root,
            Some(SessionLocation::Root) => id,
        };
        !self.tree_is_loaded(root)
    }

    /// Whether `root`'s tree is complete: loaded, installed, and published.
    pub(super) fn tree_is_loaded(&self, root: SessionId) -> bool {
        self.trees
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&root)
            .is_some_and(|state| state.loaded)
    }

    /// Whether the child tree of `root` was bulk-loaded *and applied* in this
    /// process. Set only after the engine accepted the load's products.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn is_tree_loaded(&self, root: SessionId) -> bool {
        self.tree_is_loaded(root)
    }

    /// The load gate of one root, created on first use.
    pub(super) fn tree_gate(&self, root: SessionId) -> Arc<TreeGate> {
        let mut locks = self
            .tree_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(
            locks
                .entry(root)
                .or_insert_with(|| Arc::new(TreeGate::default())),
        )
    }

    /// Marks the tree complete. Always happens before the gate publishes, so a
    /// waiter woken by the completion record can never miss the installed state.
    pub(super) fn mark_tree_loaded(&self, root: SessionId) {
        self.trees
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(root)
            .or_default()
            .loaded = true;
    }

    /// Marks the loaded tree of `root` unloaded, for a tree paged out whole,
    /// after `forget` dropped what the engine kept from its load: the next
    /// use folds the tree again and hands that over anew. `forget` runs
    /// under the tree's load gate, so no load of the tree can start, and
    /// hand over again what it is dropping, until it returns. A tree being
    /// loaded, or not loaded, is left as it is, and `forget` does not run.
    pub fn unload_tree(&self, root: SessionId, forget: impl FnOnce()) -> bool {
        let gate = self.tree_gate(root);
        let mut status = gate
            .status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *status != TreeLoadStatus::Loaded {
            return false;
        }
        forget();
        if let Some(state) = self
            .trees
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get_mut(&root)
        {
            state.loaded = false;
        }
        *status = TreeLoadStatus::Unloaded;
        true
    }

    /// Reads and folds every child log of `root` exactly once per process
    /// (§3.3), harvesting what the engine singletons need — delegation records,
    /// restart-stable grants, producer state, manifest bindings, artifact
    /// references and summaries — and leaving no child resident. Idempotent;
    /// concurrent triggers coalesce per root, and a trigger that arrives while a
    /// load is in flight waits for its completion record instead of taking the
    /// fast path (§3.1).
    pub fn load_tree(&self, root: SessionId) -> Result<(), SessionError> {
        let gate = self.tree_gate(root);
        for _ in 0..TREE_LOAD_TURNS {
            // `acquire` joins an in-flight load rather than racing it, so only
            // one thread ever folds; `from` says whether products of a rejected
            // load are still waiting to be delivered.
            let Some(from) = gate.acquire() else {
                // The root reports loaded. That is a promise about the *store*
                // side of a pass; a pass that ran while no observer was
                // installed (or whose delivery a drain never reached) can still
                // be holding products back, and serving a tree read on top of
                // unapplied products is exactly what `Loaded` must never mean.
                return self.redeliver_unclaimed_load(root);
            };
            let mut driver = TreeLoadDriver::new(Arc::clone(&gate), root);
            let outcome = if from == TreeLoadStatus::Pending {
                self.deliver_queued_load(root, &mut driver)
            } else {
                self.run_tree_load(root, &mut driver).map(|()| true)
            };
            // Dropping `driver` publishes whatever the turn settled, so a
            // failure here always leaves the root retryable.
            match outcome? {
                true => return Ok(()),
                // A rejected load's products vanished (claimed elsewhere): the
                // tree still needs its pass.
                false => continue,
            }
        }
        Err(SessionError::TreeContended(root))
    }

    /// One full turn: fold, install, write the index, then hand the
    /// products to the engine. `Loaded` is published last, and only if all of it
    /// succeeded (§3.1, review L2).
    pub(super) fn run_tree_load(
        &self,
        root: SessionId,
        driver: &mut TreeLoadDriver,
    ) -> Result<(), SessionError> {
        self.ensure_open()?;
        // Parsing and folding a whole tree takes long enough to stall the other
        // tasks of an async worker.
        crate::blocking::off_worker(|| {
            let products = self.fold_tree(root)?;
            // The cache rewrite stays inside the driver's claim: `Loaded` promises an
            // `index.json` that matches what was installed (§3.4).
            self.persist_subagent_index(root)?;
            self.publish_load_products(products, driver)
        })
    }

    /// Runs the read/install loop. An unlocked fold is verified against the
    /// fingerprints taken with it and thrown away when a writer moved one of the
    /// snapshots underneath it (L1); a fold that keeps losing that race runs
    /// again with `mutation` held, where no writer can move at all.
    pub(super) fn fold_tree(&self, root: SessionId) -> Result<TreeLoadProducts, SessionError> {
        for _ in 0..TREE_LOAD_RACES {
            let mut fold = self.harvest_tree(root, true)?;
            if self.install_tree_fold(root, &mut fold)? == Install::Published {
                return Ok(fold.products);
            }
        }
        let _mutation = self.lock_mutation();
        // A cache hit can never be required for progress: after losing the
        // optimistic attempts, run the original read path under the guard.
        let mut fold = self.harvest_tree(root, false)?;
        if self.install_tree_fold(root, &mut fold)? != Install::Published {
            // Only a writer outside this process can move a log while `mutation`
            // is held, which the single-writer ownership model does not allow.
            return Err(SessionError::TreeContended(root));
        }
        Ok(fold.products)
    }

    /// The read phase of one bulk pass. No store lock is held, so the pass
    /// cannot block appends and cannot re-enter the store's write paths (D3).
    fn harvest_tree(&self, root: SessionId, use_recovery: bool) -> Result<TreeFold, SessionError> {
        let mut fold = TreeFold::for_root(root);
        let _reads = TreeLoadReads::begin();
        // The root log belongs to the tree's one pass too: its delegation
        // records, grants, producer state, and facts as a parent arrive with
        // the tree rather than from a work-dir-wide scan (tree-local C1).
        // The fingerprint is taken even when there is nothing to fold yet, so a
        // root that publishes mid-pass invalidates this read.
        fold.fingerprints.insert(root, self.log_fingerprint(root));
        let root_log = self.path_for(SessionLocation::Root, root).join(EVENTS_FILE);
        let root_projection = match self.get_resident(root) {
            Some(session) => Some(session),
            // A child can publish before its root, so a root that never got a
            // durable log has no records of its own to harvest.
            None if fs::metadata(&root_log).map_or(true, |log| log.len() == 0) => None,
            // Read through the parsed-log cache: a resume that loads this
            // tree adopts the root next and takes the parse over.
            None => Some(self.open_snapshot(root, true)?),
        };
        if let Some(projection) = root_projection {
            fold.harvest_records(&projection);
            fold.products.parent_facts.insert(
                projection.meta.session_id,
                ParentRunFacts::from_projection(&projection),
            );
            fold.root_summary = Some(summary_from_projection(&projection));
        }
        fold.children = self.child_dir_ids(root);
        let mut backfill_bytes = CHILD_RECOVERY_BACKFILL_BYTES;
        for child in fold.children.clone() {
            // Sample the resident tip first as for the ordinary fingerprint.
            // Resolve this exact path the same way as the ordinary open: another
            // placement can take precedence over the directory in this listing.
            let resident_tip = self.resident_log_tip(child);
            let log = self
                .resolve_dir(child)
                .ok()
                .map(|dir| dir.join(EVENTS_FILE));
            let stamp = if use_recovery
                && resident_tip.is_none()
                && self.cached_location(child) == Some(SessionLocation::Child { root })
            {
                log.as_deref().and_then(child_recovery::stamp)
            } else {
                None
            };
            if let (Some(log), Some(expected)) = (&log, &stamp)
                && let Some(saved) = child_recovery::load(log, child, expected)
                && belongs_to_tree(&saved.meta, root)
            {
                saved.apply(&mut fold);
                fold.recovered.push(RecoveredChild {
                    id: child,
                    log: log.clone(),
                    stamp: expected.clone(),
                });
                continue;
            }

            // Use the length already sampled with the strong stamp, if any.
            let durable_len = stamp.as_ref().map_or_else(
                || {
                    log.as_ref()
                        .and_then(|path| fs::metadata(path).ok())
                        .map_or(0, |meta| meta.len())
                },
                child_recovery::Stamp::len,
            );
            fold.fingerprints.insert(
                child,
                LogFingerprint {
                    resident_tip,
                    durable_len,
                },
            );
            // If the tip was resident, obtain the projection after sampling it
            // to avoid pairing a stale projection with a just-appended tip. If
            // it wasn't, the install check rejects a new resident appearing.
            if let Some(projection) = resident_tip.and_then(|_| self.get_resident(child)) {
                fold.harvest_child(&projection);
            } else {
                let projection = self.open_snapshot(child, false)?;
                fold.harvest_child(&projection);
                // Reserve room for one bounded encode before capturing. Only
                // staged bytes count against the budget: an ineligible or
                // oversized child doesn't block later candidates, and a later
                // cold pass skips the hits we already managed to backfill.
                if backfill_bytes >= child_recovery::LIMIT
                    && let Some(expected) = stamp
                    && log.as_deref() == Some(projection.log.path())
                    && belongs_to_tree(&projection.meta, root)
                    && let Some(candidate) =
                        child_recovery_lifecycle::capture(&projection, expected)
                    && let Some(remaining) = backfill_bytes.checked_sub(candidate.encoded_len())
                {
                    backfill_bytes = remaining;
                    fold.pending_child_recovery.push(candidate);
                }
            }
        }
        #[cfg(any(test, feature = "test-support"))]
        self.run_tree_load_read_hook(root);
        Ok(fold)
    }

    fn resident_log_tip(&self, id: SessionId) -> Option<u64> {
        self.get_resident(id)
            .map(|session| session.log.physical_tip_seq())
    }

    /// Fingerprint of one session log: this process's resident tip plus the
    /// durable byte length. Both only ever grow, so equal fingerprints before
    /// and after a fold prove the snapshot being installed is the current one.
    pub(super) fn log_fingerprint(&self, id: SessionId) -> LogFingerprint {
        LogFingerprint {
            resident_tip: self.resident_log_tip(id),
            durable_len: self
                .resolve_dir(id)
                .ok()
                .and_then(|directory| fs::metadata(directory.join(EVENTS_FILE)).ok())
                .map_or(0, |metadata| metadata.len()),
        }
    }

    /// Publishes a fold's in-memory state. Every snapshot is re-checked under
    /// `mutation` held exclusively first, which waits out every append (they
    /// hold it shared) and every create and publish: a fold that raced a
    /// writer is dropped here and read again.
    /// Never sets `loaded` — that waits for the products (L1, L2).
    pub(super) fn install_tree_fold(
        &self,
        root: SessionId,
        fold: &mut TreeFold,
    ) -> Result<Install, SessionError> {
        let _mutation = self.lock_mutation();
        self.ensure_open()?;
        if self.child_dir_ids(root) != fold.children {
            return Ok(Install::Stale);
        }
        for (child, fingerprint) in &fold.fingerprints {
            if &self.log_fingerprint(*child) != fingerprint {
                return Ok(Install::Stale);
            }
        }
        for child in &fold.recovered {
            if self.get_resident(child.id).is_some()
                || self.cached_location(child.id) != Some(SessionLocation::Child { root })
                || child_recovery::stamp(&child.log).as_ref() != Some(&child.stamp)
            {
                return Ok(Install::Stale);
            }
        }
        {
            let mut residency = self
                .residency
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for summary in fold.products.summaries.iter().chain(&fold.root_summary) {
                let id = summary.meta.session_id;
                if residency.resident.contains_key(&id) {
                    continue;
                }
                residency.evicted.insert(id, summary.clone());
            }
        }
        let mut trees = self
            .trees
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let state = trees.entry(root).or_default();
        for (parent, children) in &fold.edges {
            let slot = state.children.entry(*parent).or_default();
            for child in children {
                if !slot.contains(child) {
                    slot.push(*child);
                }
            }
        }
        for (child, runs) in &fold.terminal_runs {
            let slot = state.terminal_runs.entry(*child).or_default();
            for (run_id, status) in runs {
                slot.entry(run_id.to_owned()).or_insert(*status);
            }
        }
        for (child, facts) in &fold.products.parent_facts {
            state.parent_facts.insert(*child, facts.clone());
        }
        // Every summary the seed was standing in for now has the fold's answer
        // behind it, so the staleness record is spent (§3.4).
        state.stale_seeds.clear();
        state.grants = fold.tree_grants.clone();
        state.producer_sessions = fold.products.producer_sessions.clone();
        drop(trees);
        self.remember_child_recovery(root, std::mem::take(&mut fold.pending_child_recovery));
        Ok(Install::Published)
    }

    /// Queues a completed load and delivers it (§3.3(d)). The observer runs with
    /// no store lock and no gate guard held, so re-entering the store from the
    /// callback cannot depend on lock luck (review L4).
    pub(super) fn publish_load_products(
        &self,
        products: TreeLoadProducts,
        driver: &mut TreeLoadDriver,
    ) -> Result<(), SessionError> {
        let root = products.root;
        let observer = {
            let mut pending = self
                .pending_loads
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            pending.queued.insert(root, Arc::new(products));
            let Some(observer) = pending.observer.clone() else {
                // Nothing to deliver to *yet*. The products stay keyed by root
                // until an observer claims them, and the load itself is
                // complete (D5). They also stay *owed*: every later access to
                // this root funnels through `load_tree`, which hands them to the
                // hook before that access may serve the tree (§3.3, review F5).
                driver.publish_loaded(self);
                return Ok(());
            };
            // Claim it for this thread before releasing the queue, so a drain
            // from another thread can never apply the same products twice.
            pending.driving.insert(root);
            observer
        };
        let Some(claimed) = self.claim_queued_load(root) else {
            // Already claimed by this driver's own insert: nothing to apply.
            driver.publish_loaded(self);
            return Ok(());
        };
        self.deliver_products(root, &observer, claimed, driver)
    }

    /// Re-delivers the products of a load whose observer rejected them once.
    /// Returns `false` when nothing is queued, which tells the caller the tree
    /// needs its pass after all.
    pub(super) fn deliver_queued_load(
        &self,
        root: SessionId,
        driver: &mut TreeLoadDriver,
    ) -> Result<bool, SessionError> {
        let (observer, claimed) = {
            let mut pending = self
                .pending_loads
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(observer) = pending.observer.clone() else {
                driver.publish_loaded(self);
                return Ok(true);
            };
            let claimed = pending.queued.remove(&root);
            if claimed.is_some() {
                pending.driving.insert(root);
            }
            (observer, claimed)
        };
        let Some(products) = claimed else {
            // No driver marker is set, so settling `Unloaded` is enough to let
            // the caller take the fold turn.
            return Ok(false);
        };
        self.deliver_products(root, &observer, products, driver)?;
        Ok(true)
    }

    pub(super) fn deliver_products(
        &self,
        root: SessionId,
        observer: &Arc<dyn TreeLoadObserver>,
        products: Arc<TreeLoadProducts>,
        driver: &mut TreeLoadDriver,
    ) -> Result<(), SessionError> {
        let result = observer.tree_loaded(Arc::clone(&products));
        let mut pending = self
            .pending_loads
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pending.driving.remove(&root);
        match result {
            Ok(()) => {
                drop(pending);
                driver.publish_loaded(self);
                Ok(())
            }
            Err(error) => {
                // Retryable: the products stay queued and the gate leaves
                // `Pending`, so the next trigger delivers them again without a
                // second fold. The tree is *not* marked loaded (review L2).
                pending.queued.entry(root).or_insert(products);
                drop(pending);
                driver.settle(TreeLoadStatus::Pending);
                Err(SessionError::TreeRejected(error))
            }
        }
    }

    /// Atomically takes one root's queued products for delivery.
    pub(super) fn claim_queued_load(&self, root: SessionId) -> Option<Arc<TreeLoadProducts>> {
        self.pending_loads
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .queued
            .remove(&root)
    }

    /// Delivers products a completed load is still holding back for a root whose
    /// gate already reports `Loaded`.
    ///
    /// This is what keeps `Loaded` honest without an observer: a pass that
    /// finished with no hook installed (or whose queue a drain abandoned on an
    /// earlier root's failure) left the products unapplied, and no read of that
    /// tree may be served until the hook that arrived has applied them. The
    /// access that triggered it fails closed, and the products stay queued for
    /// the next one — the durable install stands, so no second fold is needed
    /// (§3.3, D5, review F5).
    pub(super) fn redeliver_unclaimed_load(&self, root: SessionId) -> Result<(), SessionError> {
        let (observer, products) = {
            let mut pending = self
                .pending_loads
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(observer) = pending.observer.clone() else {
                // Still no hook in this process: nothing can apply them yet, and
                // this is the store-only case the pass was designed for.
                return Ok(());
            };
            if pending.driving.contains(&root) {
                // Another thread is applying this root's products right now.
                return Ok(());
            }
            (observer, pending.queued.remove(&root))
        };
        let Some(products) = products else {
            return Ok(());
        };
        match observer.tree_loaded(Arc::clone(&products)) {
            Ok(()) => Ok(()),
            Err(error) => {
                self.pending_loads
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .queued
                    .entry(root)
                    .or_insert(products);
                Err(SessionError::TreeRejected(error))
            }
        }
    }

    /// Delivers every completed load that is waiting for the engine hook,
    /// skipping the ones another thread's driver owns (D5). Each product set is
    /// claimed exactly once; a rejection leaves it queued for the next call.
    pub fn drain_pending_loads(&self) -> Result<(), SessionError> {
        let (observer, claimed) = {
            let mut pending = self
                .pending_loads
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(observer) = pending.observer.clone() else {
                return Ok(());
            };
            let roots = pending
                .queued
                .keys()
                .filter(|root| !pending.driving.contains(root))
                .copied()
                .collect::<Vec<_>>();
            let mut claimed = Vec::with_capacity(roots.len());
            for root in roots {
                if let Some(products) = pending.queued.remove(&root) {
                    pending.driving.insert(root);
                    claimed.push((root, products));
                }
            }
            (observer, claimed)
        };
        for position in 0..claimed.len() {
            let (root, products) = &claimed[position];
            if let Err(error) = observer.tree_loaded(Arc::clone(products)) {
                let mut pending = self
                    .pending_loads
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                // Everything claimed from here on went undelivered, so it all
                // goes back: dropping it would lose a completed load, and
                // leaving its `driving` marker set would wedge the root against
                // every later delivery pass (D5).
                for (root, products) in claimed[position..].iter() {
                    pending.driving.remove(root);
                    pending
                        .queued
                        .entry(*root)
                        .or_insert_with(|| Arc::clone(products));
                }
                return Err(SessionError::TreeRejected(error));
            }
            self.pending_loads
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .driving
                .remove(root);
        }
        Ok(())
    }

    /// Grants installed by tree loads, so a rebuild stays O(cached data) (§4.3).
    pub fn loaded_tree_grants(&self) -> Vec<cookie_agent_protocol::TreeApprovalGrant> {
        self.trees
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .filter(|state| state.loaded)
            .flat_map(|state| state.grants.clone())
            .collect()
    }

    /// Sessions of loaded trees, root included, whose log carried goal-producer
    /// state when the tree loaded. A tree that was never loaded contributes
    /// nothing: its producer state is reconciled by its own load (tree-local
    /// C7).
    pub fn loaded_producer_sessions(&self) -> Vec<SessionId> {
        let mut ids = self
            .trees
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .filter(|state| state.loaded)
            .flat_map(|state| state.producer_sessions.clone())
            .collect::<Vec<_>>();
        ids.sort_by_key(|id| id.to_string());
        ids.dedup();
        ids
    }

    /// What the delegation registry needs about `id` acting as a delegation
    /// parent, without reopening a child log: the resident projection first,
    /// then the facts the tree load folded, and only for a session the load
    /// cannot know about (a root, or a store that never files children) its own
    /// log (§4.1.3).
    ///
    /// `None` means "not knowable yet": `id` is a filed child whose tree has not
    /// been bulk-loaded, so its facts do not exist anywhere. Callers must treat
    /// the parent as unresolved — the log is *not* a legal read here (§3.3).
    pub fn parent_run_facts(&self, id: SessionId) -> Result<Option<ParentRunFacts>, SessionError> {
        if let Some(session) = self.get_resident(id) {
            return Ok(Some(ParentRunFacts::from_projection(&session)));
        }
        if let Some(facts) = self.cached_parent_facts(id) {
            return Ok(Some(facts));
        }
        // Resolving placement costs a directory probe, never a log read, and is
        // what tells a filed child from a root in a store that has not looked at
        // this session yet.
        if self.resolve_dir(id).is_ok() && self.is_filed_child(id) {
            // A child log is folded by exactly one thing: its tree's bulk pass.
            // That pass is the only producer of these facts, so arriving here
            // means the tree is still unloaded — and reading the log now would
            // fold it a second time, outside the coalesced pass and at a second,
            // differently-timed moment (§3.3, §4.1.3). The registry re-runs when
            // that tree's load delivers its products, and that is what resolves
            // this parent.
            return Ok(None);
        }
        let projection = self.get_log_only(id)?;
        Ok(Some(ParentRunFacts::from_projection(&projection)))
    }

    /// Facts the bulk pass harvested for `id`.
    ///
    /// Deliberately *not* gated on the tree being fully published: the pass
    /// installs these under `mutation` from a fold it verified against its own
    /// fingerprints, and the engine applying the other products (grants,
    /// delegation records) has no bearing on what this child's log said. Waiting
    /// for `loaded` would push a caller back onto a cold child log read, which is
    /// precisely what these facts exist to avoid (§4.1.3).
    pub(super) fn cached_parent_facts(&self, id: SessionId) -> Option<ParentRunFacts> {
        self.trees
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .find_map(|state| state.parent_facts.get(&id).cloned())
    }

    /// Installs the engine hook that receives tree load products and delivers
    /// everything a completed load already queued (§3.3, D5).
    pub fn set_tree_load_observer(
        &self,
        observer: Arc<dyn TreeLoadObserver>,
    ) -> Result<(), SessionError> {
        self.pending_loads
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .observer = Some(observer);
        self.drain_pending_loads()
    }

    /// Seeded child ids, summaries and the terminal-run cache from a root's
    /// persisted `subagents/index.json` (never from a child log).
    ///
    /// The file is a cache, so each entry is validated against the directory it
    /// claims before anything is trusted from it, and duplicates are ignored. A
    /// stale or corrupt entry is simply dropped: the directory scan or a later
    /// tree load recovers the child, and a bad index stays a non-event (§3.4,
    /// review L9). Seeded summaries carry `usage: None` — the derived per-session
    /// total is only ever served from a log that was actually folded (D8).
    pub(super) fn seed_tree_from_index(&self, root: SessionId) {
        let Some(index) = self.read_subagent_index(root) else {
            return;
        };
        let mut edges = Vec::new();
        let mut terminal_runs = HashMap::new();
        let mut stale_seeds = Vec::new();
        let mut seen = HashSet::new();
        for child in index.children {
            let id = child.summary.meta.session_id;
            if !seen.insert(id) {
                eprintln!("subagent index for {root} names session {id} twice; ignored");
                continue;
            }
            if self.is_indexed_root(id) {
                eprintln!("subagent index for {root} names root session {id}; ignored");
                continue;
            }
            if self.cached_location(id) != Some(SessionLocation::Child { root })
                || !self.is_known(id)
            {
                // Fresh placement: prove the directory exists and agrees first.
                let validated = self.validated_index_child(root, id);
                if validated.is_none() {
                    continue;
                }
                let authoritative = validated.expect("checked above");
                // Compare only what the index carries (see `persist_subagent_index`).
                // An attachment or an incoming message moves the child's tip
                // anyway, and the settings follow from its folds.
                let indexed = SessionMeta {
                    attachments: Vec::new(),
                    last_incoming_message: None,
                    settings: Default::default(),
                    ..authoritative.clone()
                };
                if indexed != child.summary.meta {
                    // The entry disagrees with the session's own authoritative
                    // `metadata` cache: the child moved on after this index was
                    // written, so nothing it says about the child is current.
                    // The placement stays trusted (the directory proved it) and
                    // the entry keeps feeding the listings, but a read that
                    // *serves* this summary has to complete the tree first —
                    // that pass, not the cache, is what can answer for it now
                    // (§3.4, §3.2).
                    stale_seeds.push(id);
                }
                if !self.is_known(id) {
                    self.cache_summary(
                        id,
                        SessionSummary {
                            meta: authoritative,
                            usage: None,
                            usage_rollup: child.summary.usage_rollup.clone(),
                        },
                    );
                }
                self.record_location(id, SessionLocation::Child { root });
            }
            let parent = match self.cached_origin(id) {
                Some(SessionOrigin::Delegated {
                    parent_session_id, ..
                }) => parent_session_id,
                _ => root,
            };
            edges.push((parent, id));
            if !child.terminal_runs.is_empty() {
                terminal_runs.insert(id, child.terminal_runs);
            }
        }
        let mut trees = self
            .trees
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let state = trees.entry(root).or_default();
        if state.loaded {
            // Keep terminal runs for newly discovered foreign children so a
            // later repair preserves them. Do not import runs of a known child
            // from a stale index: a local revert may have removed them.
            let known: HashSet<_> = state.children.values().flatten().copied().collect();
            for (id, runs) in terminal_runs {
                if !known.contains(&id) {
                    let cached = state.terminal_runs.entry(id).or_default();
                    for (run, status) in runs {
                        cached.entry(run).or_insert(status);
                    }
                }
            }
        } else {
            state.terminal_runs = terminal_runs;
            state.stale_seeds.extend(stale_seeds);
        }
        for (parent, id) in edges {
            let siblings = state.children.entry(parent).or_default();
            if !siblings.contains(&id) {
                siblings.push(id);
            }
        }
    }

    /// Test-only: the load gate state of one root, as the store sees it.
    #[cfg(any(test, feature = "test-support"))]
    pub fn tree_load_status(&self, root: SessionId) -> TreeLoadStatus {
        self.tree_gate(root).status()
    }
}

use std::{
    collections::HashMap,
    num::NonZeroU32,
    sync::{Arc, Mutex},
};

use cookie_agent_protocol::{
    EventOrigin, EventSubscriptionMessage, EventsSubscribeResult, ExtensionBusEventParams,
    ExtensionEmitStatus, PersistedToolResult as ToolResult, PluginDiagnosticKind, RunId,
    SafeToolError, SessionId, StoredEvent, ToolCallId, ToolCallTermination, ToolTerminationOutcome,
};
use tokio::sync::{mpsc, oneshot};

use crate::runtime::ToolCallFailureCode;
use crate::runtime::{
    Engine, EngineError, Event, MAX_COMPACTION_DEFERRED_COMMANDS, MAX_COMPACTION_DEFERRED_RESUMES,
    PendingInput, SESSION_MAILBOX_CAPACITY, SessionCommand, ToolFailure, helpers::safe_error,
};
use crate::timing::{Meter, record};

/// A tree's residency lock, held; its hold is recorded when it drops, and
/// the tree's entry leaves the map once nobody holds or waits for it.
pub(in crate::runtime) struct HeldResidency<'a> {
    guard: Option<tokio::sync::OwnedMutexGuard<()>>,
    lock: Arc<tokio::sync::Mutex<()>>,
    locks: &'a ResidencyLocks,
    root: SessionId,
    since: std::time::Instant,
    purpose: &'static str,
    session: SessionId,
}

impl Drop for HeldResidency<'_> {
    fn drop(&mut self) {
        record(Meter::ResidencyHold, self.since.elapsed(), || {
            format!("{} session {}", self.purpose, self.session)
        });
        self.guard.take();
        self.locks.release(self.root, &self.lock);
    }
}

/// One residency lock per session tree, keyed by the tree's root
/// (`docs/site/specs/store-locks-and-durability.md` section 4.4): what
/// opens, adopts, or evicts a session serializes with the commands to its
/// tree only, so one tree's slow open or eviction never stalls another.
#[derive(Default)]
pub(crate) struct ResidencyLocks {
    trees: Mutex<HashMap<SessionId, Arc<tokio::sync::Mutex<()>>>>,
}

impl ResidencyLocks {
    fn lock_for(&self, root: SessionId) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(
            self.trees
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .entry(root)
                .or_default(),
        )
    }

    /// Drops `root`'s entry when `lock` is the last handle besides the
    /// map's: nobody else holds it or waits for it.
    fn release(&self, root: SessionId, lock: &Arc<tokio::sync::Mutex<()>>) {
        let mut trees = self
            .trees
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if trees
            .get(&root)
            .is_some_and(|held| Arc::ptr_eq(held, lock) && Arc::strong_count(held) == 2)
        {
            trees.remove(&root);
        }
    }

    /// Whether `root`'s tree lock is free (tests only).
    #[cfg(test)]
    pub(crate) fn is_free_for_test(&self, root: SessionId) -> bool {
        self.trees
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&root)
            .is_none_or(|lock| lock.try_lock().is_ok())
    }

    /// Holds `root`'s tree lock until the returned guard drops (tests only).
    #[cfg(test)]
    pub(crate) async fn hold_for_test(&self, root: SessionId) -> tokio::sync::OwnedMutexGuard<()> {
        self.lock_for(root).lock_owned().await
    }
}

use crate::{actor::SessionActor, blocking::off_worker, events, session::SessionError};

use super::producers;

/// Per-session mailbox and run state owned by [`crate::runtime::Inner`].
#[derive(Default)]
pub(crate) struct SessionRuntimeState {
    pub(in crate::runtime) actors: Mutex<HashMap<SessionId, SessionActor<SessionCommand>>>,
    pub(in crate::runtime) active: crate::runtime::runs::ActiveRuns,
    pub(in crate::runtime) producers: Mutex<HashMap<SessionId, producers::SessionProducers>>,
    /// Each delegated session that waits on something live, keyed to its
    /// direct parent, which waits on it as a `subagent` (see
    /// `Engine::refresh_live_waiting`). Its lock serializes those refreshes
    /// and is taken before the producer, run, and store locks, never under
    /// them.
    pub(in crate::runtime) waking_children: Mutex<HashMap<SessionId, SessionId>>,
    /// The task driving each in-flight run loop.
    ///
    /// Shutdown joins these after cancelling their runs, so a run task gets to
    /// write its `RunCancelled` while the session actors and the store are
    /// still up. A task drops its own entry when it finishes, and a new
    /// registration sweeps whatever finished without being noticed.
    pub(in crate::runtime) run_tasks: Mutex<HashMap<RunId, tokio::task::JoinHandle<()>>>,
    /// The residency lock of each session tree; see [`ResidencyLocks`].
    pub(crate) residency: ResidencyLocks,
    /// Forks made with a client fork id, so a retry returns the same fork:
    /// (source, key) -> (through seq, fork).
    pub(in crate::runtime) forks:
        Mutex<HashMap<(SessionId, cookie_agent_protocol::ClientForkId), (u64, SessionId)>>,
    /// Per-session order for steers, held across plugin input interception
    /// so two steers are admitted in the order they arrived.
    pub(in crate::runtime) steer_order: Mutex<HashMap<SessionId, Arc<tokio::sync::Mutex<()>>>>,
    /// The latest steers clients submitted with a key, oldest first, so a
    /// resent steer resolves to its admission instead of steering twice.
    pub(in crate::runtime) recent_steers: Mutex<
        std::collections::VecDeque<(SessionId, cookie_agent_protocol::ClientRunId, RunId, u64)>,
    >,
}

/// Removes a run task's join handle when its task ends, however it ends.
pub(in crate::runtime) struct RunTaskSlot {
    pub(in crate::runtime) engine: Engine,
    pub(in crate::runtime) run_id: RunId,
}

impl Drop for RunTaskSlot {
    fn drop(&mut self) {
        if let Ok(mut tasks) = self.engine.inner.sessions.run_tasks.lock() {
            tasks.remove(&self.run_id);
        }
    }
}

impl Engine {
    /// Records the task driving `run_id` so shutdown can wait for it.
    ///
    /// A task that finished before its handle arrived here has already dropped
    /// its slot, so the sweep is what retires the handle it left behind.
    pub(in crate::runtime) fn register_run_task(
        &self,
        run_id: RunId,
        task: tokio::task::JoinHandle<()>,
    ) {
        let mut tasks = self
            .inner
            .sessions
            .run_tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        tasks.retain(|_, task| !task.is_finished());
        tasks.insert(run_id, task);
    }

    /// Waits for the in-flight run tasks, then aborts whatever is left.
    ///
    /// Called from shutdown while the session actors and the store are still
    /// up, so a cancelled run's terminal event lands in its log instead of
    /// being repaired as a restart interruption on the next startup.
    pub(in crate::runtime) async fn join_run_tasks(&self, bound: std::time::Duration) {
        let tasks = self
            .inner
            .sessions
            .run_tasks
            .lock()
            .map(|mut tasks| tasks.drain().map(|(_, task)| task).collect::<Vec<_>>())
            .unwrap_or_default();
        if tasks.is_empty() {
            return;
        }
        let deadline = tokio::time::Instant::now() + bound;
        for mut task in tasks {
            if tokio::time::timeout_at(deadline, &mut task).await.is_err() {
                task.abort();
                let _ = task.await;
            }
        }
    }

    /// Replays every event after `cursor` and registers a live tail.
    pub async fn subscribe(
        &self,
        session: SessionId,
        cursor: Option<u64>,
    ) -> Result<
        (
            EventsSubscribeResult,
            mpsc::Receiver<EventSubscriptionMessage>,
        ),
        EngineError,
    > {
        let (result, receiver) = self
            .subscribe_page(session, cursor, None, None, None)
            .await?;
        Ok((
            result,
            receiver.expect("an unlimited subscription is always its final page"),
        ))
    }

    /// One page of at most `limit` events after `cursor`. Only the final page
    /// (no `has_more`) registers the live tail and returns its receiver. A
    /// tail registered for an `owner` replaces the one it already holds for
    /// the session: the earlier receiver ends once drained, and nothing
    /// published afterwards reaches it.
    /// Ends `owner`'s live tail on `session`. Returns whether it had one.
    pub fn unsubscribe(&self, session: SessionId, owner: crate::session::TailOwner) -> bool {
        self.inner.store.unsubscribe_events(session, owner)
    }

    /// Whether any client holds a live tail on `session`.
    #[must_use]
    pub fn has_live_tail(&self, session: SessionId) -> bool {
        self.inner.store.has_live_tail(session)
    }

    pub async fn subscribe_page(
        &self,
        session: SessionId,
        cursor: Option<u64>,
        cursor_timestamp: Option<jiff::Timestamp>,
        limit: Option<NonZeroU32>,
        owner: Option<crate::session::TailOwner>,
    ) -> Result<
        (
            EventsSubscribeResult,
            Option<mpsc::Receiver<EventSubscriptionMessage>>,
        ),
        EngineError,
    > {
        // History comes from the session's own log. Completing the tree
        // reads every subagent's log, so it starts now in the background
        // and only the final page, which goes live, waits for it.
        let store = Arc::clone(&self.inner.store);
        let history = off_worker(|| store.history_page(session, cursor, cursor_timestamp, limit))?;
        if let Some(page) = history {
            // Once per replay, from its first page: the load gate makes a
            // second trigger wait for the first.
            if cursor.is_none_or(|cursor| cursor == 0) {
                self.load_tree_in_background(session);
            }
            return Ok((page, None));
        }
        // Complete the tree only: a full `get` here would parse and fold a
        // log this process does not own just to learn that, and the snapshot
        // fallback reads it again.
        off_worker(|| store.ensure_tree_for(session))?;
        if !self.inner.store.is_owned(session) {
            return Err(EngineError::SessionOwnedByAnotherProcess(session));
        }
        // A history page or live-tail registration appends nothing.
        self.on_actor_unreconciled(session, move |engine| {
            Ok(engine.inner.store.subscribe_events(
                session,
                cursor,
                cursor_timestamp,
                limit,
                owner,
            )?)
        })
        .await
    }

    /// Completes `session`'s tree on a blocking thread, for the final page
    /// to find it done. A failure is left for that page's own load to
    /// report.
    fn load_tree_in_background(&self, session: SessionId) {
        let store = Arc::clone(&self.inner.store);
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        drop(runtime.spawn_blocking(move || {
            let _ = store.ensure_tree_for(session);
        }));
    }

    /// One page of events for a session this process does not own. It never
    /// registers a live tail.
    pub fn snapshot_events(
        &self,
        session: SessionId,
        cursor: Option<u64>,
        cursor_timestamp: Option<jiff::Timestamp>,
        limit: Option<NonZeroU32>,
    ) -> Result<EventsSubscribeResult, EngineError> {
        Ok(self
            .inner
            .store
            .snapshot_events(session, cursor, cursor_timestamp, limit)?)
    }

    /// Whether `session`'s events after `cursor` fit in `budget` bytes of
    /// `view`: the check of `event.subscribe`'s resume or tail. It loads no
    /// tree and registers no tail.
    pub fn resume_fit(
        &self,
        session: SessionId,
        cursor: Option<u64>,
        cursor_timestamp: Option<jiff::Timestamp>,
        view: cookie_agent_protocol::EventsView,
        budget: usize,
    ) -> Result<crate::session::ResumeFit, EngineError> {
        let store = Arc::clone(&self.inner.store);
        Ok(off_worker(|| {
            store.resume_fit(session, cursor, cursor_timestamp, view, budget)
        })?)
    }

    /// The newest-first answer to `event.subscribe` with `from: "tail"`:
    /// the newest events within `budget` bytes in `view`, the history
    /// window before them, and the live tail, registered where they end.
    /// `SessionOwnedByAnotherProcess` for a session this process does not
    /// own: see [`Self::snapshot_tail`].
    ///
    /// It waits for neither the session's tree nor its opening
    /// ([`crate::session::SessionStore::subscribe_tail`]). A display read
    /// never starts recovery; explicit adoption or work still loads the tree.
    pub async fn subscribe_tail(
        &self,
        session: SessionId,
        view: cookie_agent_protocol::EventsView,
        budget: usize,
        owner: Option<crate::session::TailOwner>,
    ) -> Result<
        (
            EventsSubscribeResult,
            Option<mpsc::Receiver<EventSubscriptionMessage>>,
        ),
        EngineError,
    > {
        if !self.inner.store.is_owned(session) {
            return Err(EngineError::SessionOwnedByAnotherProcess(session));
        }
        let store = Arc::clone(&self.inner.store);
        let (answer, receiver) = off_worker(|| store.subscribe_tail(session, view, budget, owner))?;
        Ok((answer, Some(receiver)))
    }

    /// [`Self::subscribe_tail`] for a session this process does not own: no
    /// live tail.
    pub fn snapshot_tail(
        &self,
        session: SessionId,
        view: cookie_agent_protocol::EventsView,
        budget: usize,
    ) -> Result<EventsSubscribeResult, EngineError> {
        let store = Arc::clone(&self.inner.store);
        Ok(off_worker(|| store.snapshot_tail(session, view, budget))?)
    }

    /// Older history of `session` (`event.page`), cut from its own log
    /// alone: no tree load, no opening for writing, no tail.
    pub fn events_page(
        &self,
        params: cookie_agent_protocol::EventsPageParams,
    ) -> Result<cookie_agent_protocol::EventsPageResult, EngineError> {
        let store = Arc::clone(&self.inner.store);
        off_worker(|| {
            // The client holds the header of what starts at `before`.
            let delta = matches!(params.header, cookie_agent_protocol::PageHeader::Delta);
            let budget = cookie_agent_protocol::history_window_bytes(params.max_bytes);
            let crate::events::OlderPage {
                window: page,
                header_at_end,
            } = match store.page_from_tail(
                params.session,
                params.before,
                params.view,
                budget,
                delta,
            ) {
                Some(page) => page,
                None => store.readable_log(params.session)?.older_page(
                    params.before,
                    params.view,
                    budget,
                    delta,
                )?,
            };
            let header = match params.header {
                cookie_agent_protocol::PageHeader::Full => page.header,
                cookie_agent_protocol::PageHeader::None => Vec::new(),
                cookie_agent_protocol::PageHeader::Delta => {
                    cookie_agent_protocol::display_view::header_delta(
                        &header_at_end.unwrap_or_default(),
                        page.header,
                    )
                }
            };
            Ok(cookie_agent_protocol::EventsPageResult {
                events: page.events,
                header,
                older_cursor: page.older_cursor,
                cut: page.cut,
                spans: Vec::new(),
            })
        })
    }

    /// How many events `view` holds of `session`'s own log: what a client
    /// reading its whole history counts against (`view_events`).
    pub fn view_event_count(
        &self,
        session: SessionId,
        view: cookie_agent_protocol::EventsView,
    ) -> Result<u64, EngineError> {
        let store = Arc::clone(&self.inner.store);
        off_worker(|| {
            let log = store.readable_log(session)?;
            if view.is_full() {
                return Ok(log.record_count());
            }
            // The reader asking is about to pass over the log itself; this is
            // one more pass, once per such reader, keeping no events.
            let mut count = cookie_agent_protocol::display_view::DisplayCount::default();
            for event in log.history()? {
                count.observe(&*event?);
            }
            Ok(count.shown())
        })
    }

    /// The stored event at `seq` of `session`'s own log, whole
    /// (`event.read`).
    pub fn read_event(
        &self,
        session: SessionId,
        seq: u64,
    ) -> Result<Option<Arc<StoredEvent>>, EngineError> {
        let store = Arc::clone(&self.inner.store);
        off_worker(|| {
            if let Some(event) = store.event_from_bookmark(session, seq) {
                return Ok(Some(event));
            }
            let log = store.readable_log(session)?;
            Ok(log.history_range(seq..=seq)?.next().transpose()?)
        })
    }

    /// Subscribes to a currently running call's retained output and live tail.
    /// Output is ephemeral and intentionally separate from event cursors.
    pub fn subscribe_tool_output(
        &self,
        call: ToolCallId,
        stream: cookie_agent_protocol::OutputStream,
    ) -> Option<(
        cookie_agent_protocol::OutputSnapshot,
        mpsc::Receiver<events::OutputMessage>,
    )> {
        let hub = self.output_hub(call)?;
        Some(hub.subscribe(stream, 256))
    }

    pub fn tool_output_streams(
        &self,
        call_id: ToolCallId,
    ) -> Option<Vec<cookie_agent_protocol::OutputStream>> {
        Some(self.output_hub(call_id)?.streams())
    }

    // Release the daemon-wide map before reading one call's snapshot.
    fn output_hub(&self, call: ToolCallId) -> Option<events::OutputHub> {
        self.inner
            .output
            .hubs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&call)
            .cloned()
    }

    /// Ends this call's live output and counts its snapshot toward retention once.
    pub(in crate::runtime) fn finalize_output_hub(
        &self,
        call: ToolCallId,
        hub: &events::OutputHub,
    ) {
        const FINALIZED_HUB_RETENTION: usize = 128;
        /// What the kept hubs hold at most together: a hub holds up to 64 KiB
        /// a stream, but most calls print far less.
        const FINALIZED_HUB_RETENTION_BYTES: u64 = 2 * 1024 * 1024;
        if !hub.finalize_once() {
            return;
        }
        let bytes = hub.retained_bytes();
        let mut hubs = self
            .inner
            .output
            .hubs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut finalized = self
            .inner
            .output
            .finalized_hubs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        finalized.hubs.push_back((call, bytes));
        finalized.bytes += bytes;
        while finalized.hubs.len() > FINALIZED_HUB_RETENTION
            || (finalized.bytes > FINALIZED_HUB_RETENTION_BYTES && finalized.hubs.len() > 1)
        {
            let Some((expired, bytes)) = finalized.hubs.pop_front() else {
                break;
            };
            finalized.bytes -= bytes;
            hubs.remove(&expired);
        }
    }

    pub async fn append(
        &self,
        session: SessionId,
        run: Option<RunId>,
        origin: EventOrigin,
        event: Event,
    ) -> Result<(), EngineError> {
        self.append_through_actor(session, run, origin, event, false)
            .await
    }

    /// [`Self::append`] for the user's own input: returns once the record
    /// is written, and its sync runs in the background
    /// ([`crate::session::SessionStore::append_acknowledged`]).
    pub(in crate::runtime) async fn append_acknowledged(
        &self,
        session: SessionId,
        run: Option<RunId>,
        origin: EventOrigin,
        event: Event,
    ) -> Result<(), EngineError> {
        self.append_through_actor(session, run, origin, event, true)
            .await
    }

    pub(in crate::runtime) async fn append_through_actor(
        &self,
        session: SessionId,
        run: Option<RunId>,
        origin: EventOrigin,
        event: Event,
        acknowledged: bool,
    ) -> Result<(), EngineError> {
        let handoff = self.inner.artifacts.hold(session).await;
        self.request(session, |reply| SessionCommand::Append {
            _artifact_handoff: handoff,
            run,
            origin,
            event: Box::new(event),
            acknowledged,
            reply,
        })
        .await
    }

    /// Commits a completed tool invocation through its session actor.
    pub async fn submit_tool_result(
        &self,
        session: SessionId,
        run: RunId,
        tool_call_id: ToolCallId,
        result: Result<ToolResult, String>,
    ) -> Result<(), EngineError> {
        let result = result.map_err(|message| ToolFailure {
            partial_output: None,
            code: ToolCallFailureCode::ExecutionFailed,
            message,
        });
        self.submit_tool_result_status(session, run, tool_call_id, result, false, None)
            .await
            .and_then(|committed| {
                committed
                    .then_some(())
                    .ok_or_else(|| EngineError::ToolFailed("tool call is no longer pending".into()))
            })
    }

    /// Commits a tool call's end: its `result`, cancelled when `cancelled`,
    /// with `presentation`, the call's final one, when it differs from the
    /// one its start stored.
    pub(in crate::runtime) async fn submit_tool_result_status(
        &self,
        session: SessionId,
        run: RunId,
        tool_call_id: ToolCallId,
        result: Result<ToolResult, ToolFailure>,
        cancelled: bool,
        presentation: Option<cookie_agent_protocol::PreparedPresentation>,
    ) -> Result<bool, EngineError> {
        // A tool termination touches nothing producer reconciliation reads.
        let handoff = self.inner.artifacts.hold(session).await;
        self.on_actor_unreconciled(session, move |engine| {
            let _artifact_handoff = handoff;
            let pending = engine.inner.store.get(session).is_ok_and(|projection| {
                projection
                    .runs
                    .get(&run)
                    .is_some_and(|run| run.pending_calls.contains_key(&tool_call_id))
            });
            let response = if !pending {
                Ok(false)
            } else {
                (|| {
                    let owner = engine.tool_call_owner(session, run, tool_call_id)?;
                    let event = match result {
                        Ok(result) => Event::ToolCallTerminated {
                            termination: ToolCallTermination {
                                tool_call_id,
                                owner,
                                outcome: if cancelled {
                                    ToolTerminationOutcome::Cancelled
                                } else {
                                    ToolTerminationOutcome::Completed
                                },
                                result: Some(result),
                                error: cancelled.then(|| SafeToolError {
                                    code: crate::runtime::safe_code(
                                        crate::runtime::CANCELLED_AFTER_COMPLETION,
                                    ),
                                    message: safe_error("tool call cancelled after it started"),
                                }),
                                presentation,
                            },
                        },
                        Err(failure) => Event::ToolCallTerminated {
                            termination: ToolCallTermination {
                                tool_call_id,
                                owner,
                                outcome: if cancelled {
                                    ToolTerminationOutcome::Cancelled
                                } else {
                                    ToolTerminationOutcome::Failed
                                },
                                result: failure.partial_output.map(|result| *result),
                                error: Some(SafeToolError {
                                    code: failure.code.safe_code(),
                                    message: safe_error(&failure.message),
                                }),
                                presentation,
                            },
                        },
                    };
                    engine.append_direct(
                        session,
                        Some(run),
                        crate::runtime::event_origin("engine:tool-result"),
                        event,
                    )?;
                    Ok(true)
                })()
            };
            if let Some(capture) = engine
                .inner
                .output
                .captures
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&tool_call_id)
            {
                capture.release_publication();
            }
            response
        })
        .await
    }

    /// [`Self::append`] for a commit point that shares its sync with the
    /// ones appended after it: it is written, but neither synced nor
    /// published, until [`Self::sync_appended`], which the caller runs
    /// before anything acts on it. A turn's tool call starts are appended
    /// this way, so one sync covers them all before any tool runs.
    pub(in crate::runtime) async fn append_deferring_sync(
        &self,
        session: SessionId,
        run: Option<RunId>,
        origin: EventOrigin,
        event: Event,
    ) -> Result<Arc<StoredEvent>, EngineError> {
        self.on_actor_unreconciled(session, move |engine| {
            engine.append_direct_with_sync(session, run, origin, event, false, AppendSync::Defer)
        })
        .await
    }

    /// Syncs what [`Self::append_deferring_sync`] wrote to `session`'s log,
    /// then publishes those records, `appended`, to plugins as every other
    /// append does once it returns.
    pub(in crate::runtime) fn sync_appended(
        &self,
        session: SessionId,
        appended: &[Arc<StoredEvent>],
    ) -> Result<(), EngineError> {
        off_worker(|| self.inner.store.sync_appended(session))?;
        for envelope in appended {
            let drops = self.inner.plugins.stream_session_event(envelope);
            self.record_plugin_drops(session, drops);
        }
        Ok(())
    }

    pub(crate) fn append_direct(
        &self,
        session: SessionId,
        run: Option<RunId>,
        origin: EventOrigin,
        event: Event,
    ) -> Result<(), EngineError> {
        self.append_direct_with_mode(session, run, origin, event, false)
            .map(|_| ())
    }

    pub(in crate::runtime) fn append_direct_record(
        &self,
        session: SessionId,
        run: Option<RunId>,
        origin: EventOrigin,
        event: Event,
    ) -> Result<Arc<StoredEvent>, EngineError> {
        self.append_direct_with_mode(session, run, origin, event, false)
    }

    /// [`Self::append_direct`] for the user's own input: returns once the
    /// record is written, and its sync runs in the background
    /// ([`crate::session::SessionStore::append_acknowledged`]).
    pub(in crate::runtime) fn append_acknowledged_direct(
        &self,
        session: SessionId,
        run: Option<RunId>,
        origin: EventOrigin,
        event: Event,
    ) -> Result<(), EngineError> {
        self.append_direct_with_sync(session, run, origin, event, false, AppendSync::Acknowledge)
            .map(|_| ())
    }

    pub(crate) fn append_recovery_direct(
        &self,
        session: SessionId,
        run: Option<RunId>,
        origin: EventOrigin,
        event: Event,
    ) -> Result<(), EngineError> {
        self.append_direct_with_mode(session, run, origin, event, true)
            .map(|_| ())
    }

    fn append_direct_with_mode(
        &self,
        session: SessionId,
        run: Option<RunId>,
        origin: EventOrigin,
        event: Event,
        recovery: bool,
    ) -> Result<Arc<StoredEvent>, EngineError> {
        self.append_direct_with_sync(session, run, origin, event, recovery, AppendSync::Wait)
    }

    /// Appends `event`, a commit point synced as `sync` says.
    fn append_direct_with_sync(
        &self,
        session: SessionId,
        run: Option<RunId>,
        origin: EventOrigin,
        mut event: Event,
        recovery: bool,
        sync: AppendSync,
    ) -> Result<Arc<StoredEvent>, EngineError> {
        if let Event::ToolCallTerminated { termination } = &mut event {
            // Finalization and after-result hooks can await after the executor succeeds.
            // Freeze status and retained-output state together at this append boundary.
            let cancelled = run.is_some_and(|run| {
                self.inner
                    .sessions
                    .active
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .get(&run)
                    .is_some_and(|active| {
                        active.session == session && active.cancellation.is_cancelled()
                    })
            });
            if cancelled
                && matches!(
                    termination.outcome,
                    ToolTerminationOutcome::Completed | ToolTerminationOutcome::Failed
                )
            {
                let finalized = termination.outcome == ToolTerminationOutcome::Completed;
                termination.outcome = ToolTerminationOutcome::Cancelled;
                termination.error.get_or_insert_with(|| SafeToolError {
                    code: if finalized {
                        crate::runtime::safe_code(crate::runtime::CANCELLED_AFTER_COMPLETION)
                    } else {
                        ToolCallFailureCode::ExecutionFailed.safe_code()
                    },
                    message: safe_error("tool call cancelled after it started"),
                });
            }
            if termination.outcome != ToolTerminationOutcome::Completed
                && let Some(result) = &mut termination.result
            {
                let was_incomplete = result.retained_output.as_mut().map(|retained| {
                    let was_incomplete = retained.incomplete;
                    retained.incomplete = true;
                    was_incomplete
                });
                if termination.outcome == ToolTerminationOutcome::Cancelled
                    || was_incomplete.is_some_and(|incomplete| {
                        !incomplete
                            || cookie_agent_protocol::display_text(&result.display)
                                .trim()
                                .is_empty()
                    })
                {
                    result.display =
                        cookie_agent_protocol::text_display(match termination.outcome {
                            ToolTerminationOutcome::Cancelled => {
                                if result.retained_output.is_some() {
                                    "Tool cancelled; retained output is incomplete."
                                } else {
                                    "Tool cancelled; output is incomplete."
                                }
                            }
                            ToolTerminationOutcome::Interrupted => {
                                "Tool interrupted; retained output is incomplete."
                            }
                            _ => "Tool failed; retained output is incomplete.",
                        });
                }
            }
        }
        let run_edge = run.and_then(|run| match &event {
            Event::RunStarted { .. } => Some((run, false)),
            Event::RunFinished { .. } => Some((run, true)),
            _ => None,
        });
        let started = match &event {
            Event::ToolCallTerminated { termination } => Some((
                termination.tool_call_id,
                crate::runtime::background_tasks::completed_start(termination),
            )),
            _ => None,
        };
        // Input to steer reaches a running ACP turn through its agent's
        // steering extension (`docs/site/specs/acp-agents.md` section 15).
        let steers = !recovery
            && match &event {
                Event::UserInputAdmitted { .. } => run.is_some(),
                Event::ProducerMessageAccepted { mode, .. } => {
                    *mode == cookie_agent_protocol::ProducerDeliveryMode::Steer
                }
                _ => false,
            };
        if let Event::ModelTurnCommitted { warnings, .. } = &mut event
            && !warnings.is_empty()
        {
            // Filter where the session actor serializes live appends. The
            // first warning becomes seen only once its turn is recorded.
            self.inner
                .store
                .log(session)?
                .state()
                .dedup_model_warnings(warnings);
        }
        let was_persisted = self.inner.store.is_persisted(session)?;
        let envelope = if recovery {
            self.inner
                .store
                .append_recovery(session, run, origin, event)
        } else {
            match sync {
                AppendSync::Wait => self.inner.store.append(session, run, origin, event),
                AppendSync::Acknowledge => self
                    .inner
                    .store
                    .append_acknowledged(session, run, origin, event),
                AppendSync::Defer => self
                    .inner
                    .store
                    .append_deferring_sync(session, run, origin, event),
            }
        };
        if let Some((tool_call_id, completed)) = started {
            let started_seq = envelope.as_ref().ok().filter(|_| completed).map(|e| e.seq);
            self.settle_background_job(tool_call_id, started_seq);
        }
        let envelope = envelope?;
        if crate::runtime::delegation::changes_subagent_waits(&envelope.payload) {
            self.subagent_changed(session);
        }
        if steers {
            self.inner.acp.processes.steering_input(session);
        }
        if let Some((run, ended)) = run_edge {
            self.observe_subagent_run(session, run, ended);
            if ended {
                self.observe_cron_run(session, run);
                self.observe_webhook_run(session, run);
            }
        }
        if let (Event::ToolCallTerminated { termination }, Some(run)) =
            (&envelope.payload, envelope.run_id)
        {
            self.observe_delegate_call_ended(session, run, termination.tool_call_id);
        }
        if !recovery {
            self.observe_push_event(session, &envelope.payload);
        }
        if !was_persisted && self.inner.store.is_persisted(session)? {
            for durable in self.inner.store.log(session)?.history()? {
                let drops = self.inner.plugins.stream_session_event(&*durable?);
                self.record_plugin_drops(session, drops);
            }
        } else if sync != AppendSync::Defer {
            let drops = self.inner.plugins.stream_session_event(&envelope);
            self.record_plugin_drops(session, drops);
        }
        Ok(envelope)
    }

    /// Delivers live-only stream output (text and reasoning deltas, tool
    /// progress) to event tails and plugins. It is never stored: the
    /// committed turn and the tool termination are its durable record.
    pub(in crate::runtime) fn publish_transient(
        &self,
        session: SessionId,
        run: impl Into<Option<RunId>>,
        payload: Event,
    ) {
        let Some(event) = self
            .inner
            .store
            .publish_transient(session, run.into(), payload)
        else {
            return;
        };
        let drops = self.inner.plugins.stream_transient_event(&event);
        self.record_plugin_drops(session, drops);
    }

    /// Durably marks the start of a streamed part when the attempt's output
    /// switches to `kind` (or first begins), ahead of the part's first
    /// live-only delta.
    pub(in crate::runtime) async fn mark_output_part(
        &self,
        session: SessionId,
        run: RunId,
        attempt_id: cookie_agent_protocol::AttemptId,
        streaming: &mut Option<cookie_agent_protocol::StreamedOutputKind>,
        kind: cookie_agent_protocol::StreamedOutputKind,
    ) -> Result<(), EngineError> {
        if *streaming == Some(kind) {
            return Ok(());
        }
        *streaming = Some(kind);
        self.append(
            session,
            Some(run),
            crate::runtime::event_origin("engine:model-loop"),
            Event::ModelOutputStarted { attempt_id, kind },
        )
        .await
    }

    fn record_plugin_drops(
        &self,
        session: SessionId,
        drops: Vec<crate::plugin::PluginDeliveryDrop>,
    ) {
        for drop in drops {
            let class = match drop.class {
                crate::plugin::PluginDeliveryClass::Chunk => "chunk",
                crate::plugin::PluginDeliveryClass::Ordinary => "ordinary",
                crate::plugin::PluginDeliveryClass::Terminal => "terminal",
            };
            self.queue_plugin_diagnostic(
                session,
                drop.plugin,
                PluginDiagnosticKind::EventDrop,
                format!("plugin {class} event buffer overflow; event delivery was dropped"),
                1,
            );
        }
    }

    pub(crate) fn record_plugin_diagnostic(
        &self,
        session: SessionId,
        plugin: String,
        kind: PluginDiagnosticKind,
        message: String,
    ) {
        self.queue_plugin_diagnostic(session, plugin, kind, message, 1);
    }

    fn queue_plugin_diagnostic(
        &self,
        session_id: SessionId,
        plugin: String,
        kind: PluginDiagnosticKind,
        message: String,
        count: u64,
    ) {
        let message = cookie_agent_protocol::diagnostics::detail(&message).to_string();
        self.inner
            .plugin_diagnostics
            .accumulator
            .record((session_id, plugin, kind, message), count);
    }

    pub(crate) async fn publish_plugin_emit(
        &self,
        request: crate::plugin::PluginEmitRequest,
    ) -> crate::plugin::PluginEmitOutcome {
        let session_id = request.session_id;
        if let crate::plugin::PluginEmitContext::Rejected {
            diagnostic_session_id,
            reason,
        } = &request.context
        {
            let message = format!("plugin emit context rejected: {reason}");
            if let Some(diagnostic_session_id) = diagnostic_session_id {
                self.queue_plugin_diagnostic(
                    *diagnostic_session_id,
                    request.plugin.clone(),
                    PluginDiagnosticKind::ContextMismatch,
                    message,
                    1,
                );
            } else {
                self.inner
                    .plugins
                    .note_offender_diagnostic(&request.plugin, message);
            }
            return crate::plugin::PluginEmitOutcome {
                bus: ExtensionEmitStatus::Dropped,
                reason: Some(reason.clone()),
            };
        }
        let payload_bytes =
            serde_json::to_vec(&request.payload).map_or(usize::MAX, |bytes| bytes.len());
        let event_bytes = serde_json::to_vec(&serde_json::json!({
            "plugin": request.plugin,
            "name": request.name,
            "payload": request.payload,
        }))
        .map_or(usize::MAX, |bytes| bytes.len());
        let invalid_name = request.name.is_empty()
            || request.name.chars().count() > crate::plugin::MAX_PLUGIN_EVENT_NAME_CHARS
            || request.name.chars().any(char::is_control);
        if invalid_name
            || payload_bytes > crate::plugin::MAX_PLUGIN_EVENT_PAYLOAD_BYTES
            || event_bytes > crate::plugin::MAX_PLUGIN_EVENT_TOTAL_BYTES
        {
            self.queue_plugin_diagnostic(
                session_id,
                request.plugin.clone(),
                PluginDiagnosticKind::OversizedEvent,
                "plugin event name or serialized event exceeds its protocol limit".into(),
                1,
            );
            return crate::plugin::PluginEmitOutcome {
                bus: ExtensionEmitStatus::Dropped,
                reason: Some(format!(
                    "event name must be 1-{} control-free characters, payload at most {} bytes, and total event at most {} bytes",
                    crate::plugin::MAX_PLUGIN_EVENT_NAME_CHARS,
                    crate::plugin::MAX_PLUGIN_EVENT_PAYLOAD_BYTES,
                    crate::plugin::MAX_PLUGIN_EVENT_TOTAL_BYTES,
                )),
            };
        }
        if let Err(reason) =
            self.inner
                .plugins
                .check_publish_quota(&request.plugin, session_id, event_bytes)
        {
            self.queue_plugin_diagnostic(
                session_id,
                request.plugin.clone(),
                PluginDiagnosticKind::RateLimited,
                reason.into(),
                1,
            );
            return crate::plugin::PluginEmitOutcome {
                bus: ExtensionEmitStatus::Dropped,
                reason: Some(reason.into()),
            };
        }

        if !request.publish_bus {
            return crate::plugin::PluginEmitOutcome {
                bus: ExtensionEmitStatus::Rejected,
                reason: Some("plugin did not declare `publish_bus`".into()),
            };
        }
        {
            let event = crate::EngineEvent::PluginEvent {
                session_id,
                plugin: request.plugin.clone(),
                name: request.name.clone(),
                payload: request.payload.clone(),
            };
            let _ = self.inner.engine_events.send(event);
            let drops = self.inner.plugins.stream_bus_event(
                &ExtensionBusEventParams {
                    session_id,
                    context_id: None,
                    plugin: request.plugin.clone(),
                    name: request.name.clone(),
                    payload: request.payload.clone(),
                },
                Some(&request.plugin),
            );
            self.record_plugin_drops(session_id, drops);
        }
        crate::plugin::PluginEmitOutcome {
            bus: ExtensionEmitStatus::Published,
            reason: None,
        }
    }

    /// Takes the residency lock of `session`'s tree for `purpose`, timing
    /// the wait and, until the returned guard drops, the hold.
    pub(in crate::runtime) async fn lock_residency(
        &self,
        purpose: &'static str,
        session: SessionId,
    ) -> HeldResidency<'_> {
        let root = self.inner.store.tree_root(session);
        let locks = &self.inner.sessions.residency;
        let lock = locks.lock_for(root);
        let waited = std::time::Instant::now();
        let guard = Arc::clone(&lock).lock_owned().await;
        let since = std::time::Instant::now();
        record(Meter::ResidencyWait, since - waited, || {
            format!("{purpose} session {session}")
        });
        HeldResidency {
            guard: Some(guard),
            lock,
            locks,
            root,
            since,
            purpose,
            session,
        }
    }

    /// Queues `command` on `session`'s actor, adopting the session and
    /// starting its actor first. Holds the residency lock of the session's
    /// tree only while queueing, never while the command runs.
    async fn send_command(
        &self,
        session: SessionId,
        command: SessionCommand,
    ) -> Result<(), EngineError> {
        // Heavy work first, locks after (store locks and durability, section
        // 4.4): the session's tree is completed, and a session this process
        // paged out reopened, off the async workers before the residency
        // lock. What fails here fails again below, under the lock, where it
        // is reported.
        if !self.inner.store.write_is_prepared(session) {
            let _ = off_worker(|| self.inner.store.prepare_write(session));
        }
        let _residency = self.lock_residency("a command to", session).await;
        self.ensure_session_owned(session)?;
        self.spawn_actor(session)?;
        let actor = self
            .inner
            .sessions
            .actors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&session)
            .cloned()
            .ok_or(EngineError::MissingActor(session))?;
        actor
            .send(command)
            .await
            .map_err(|_| EngineError::ActorStopped)
    }

    /// Sends one of the typed commands the actor loop special-cases and
    /// waits for its reply.
    pub(in crate::runtime) async fn request<T>(
        &self,
        session: SessionId,
        command: impl FnOnce(oneshot::Sender<Result<T, EngineError>>) -> SessionCommand,
    ) -> Result<T, EngineError> {
        let (reply, receiver) = oneshot::channel();
        self.send_command(session, command(reply)).await?;
        receiver.await.map_err(|_| EngineError::ActorStopped)?
    }

    /// Runs `call` on `session`'s actor, serialized with every other command
    /// for that session, then reconciles the session's producers.
    pub(in crate::runtime) async fn on_actor<T: Send + 'static>(
        &self,
        session: SessionId,
        call: impl FnOnce(&Engine) -> Result<T, EngineError> + Send + 'static,
    ) -> Result<T, EngineError> {
        self.call_on_actor(session, true, move |engine| async move {
            off_worker(|| call(&engine))
        })
        .await
    }

    /// Changes `session`'s settings on its actor, as an append runs there
    /// (`docs/site/specs/session-setup.md` section 4.2).
    pub(in crate::runtime) async fn update_settings(
        &self,
        session: SessionId,
        change: impl FnOnce(&mut cookie_agent_protocol::SessionSettings) + Send + 'static,
    ) -> Result<cookie_agent_protocol::SessionSettings, EngineError> {
        self.on_actor_unreconciled(session, move |engine| {
            Ok(engine.inner.store.update_settings(session, change)?)
        })
        .await
    }

    /// [`Self::on_actor`] for work that touches nothing producer
    /// reconciliation reads, so no reconciliation follows it.
    pub(in crate::runtime) async fn on_actor_unreconciled<T: Send + 'static>(
        &self,
        session: SessionId,
        call: impl FnOnce(&Engine) -> Result<T, EngineError> + Send + 'static,
    ) -> Result<T, EngineError> {
        self.call_on_actor(session, false, move |engine| async move {
            off_worker(|| call(&engine))
        })
        .await
    }

    /// [`Self::on_actor`] for work that awaits while it holds the actor.
    pub(in crate::runtime) async fn on_actor_async<T, Fut>(
        &self,
        session: SessionId,
        call: impl FnOnce(Engine) -> Fut + Send + 'static,
    ) -> Result<T, EngineError>
    where
        T: Send + 'static,
        Fut: std::future::Future<Output = Result<T, EngineError>> + Send + 'static,
    {
        self.call_on_actor(session, true, call).await
    }

    async fn call_on_actor<T, F, Fut>(
        &self,
        session: SessionId,
        reconcile_producers: bool,
        call: F,
    ) -> Result<T, EngineError>
    where
        T: Send + 'static,
        F: FnOnce(Engine) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T, EngineError>> + Send + 'static,
    {
        let (command, receiver) = SessionCommand::call(reconcile_producers, call);
        self.send_command(session, command).await?;
        receiver.await.map_err(|_| EngineError::ActorStopped)?
    }

    pub(in crate::runtime) async fn prompt_events(
        &self,
        session: SessionId,
        run: RunId,
    ) -> Result<super::claims::ClaimedPrompt, EngineError> {
        #[cfg(test)]
        if let Some(hook) = {
            self.inner
                .test_hooks
                .prompt_before_claim_hook
                .lock()
                .expect("prompt before-claim hook lock poisoned")
                .take()
        } {
            if let Some(reached) = hook
                .reached
                .lock()
                .expect("prompt before-claim reached lock poisoned")
                .take()
            {
                let _ = reached.send(());
            }
            hook.release.notified().await;
        }
        let events = self
            .request(session, |reply| SessionCommand::PromotePendingInputs {
                run,
                reply,
            })
            .await?;
        #[cfg(test)]
        if let Some(hook) = {
            self.inner
                .test_hooks
                .prompt_snapshot_hook
                .lock()
                .expect("prompt snapshot hook lock poisoned")
                .take()
        } {
            if let Some(reached) = hook
                .reached
                .lock()
                .expect("prompt snapshot reached lock poisoned")
                .take()
            {
                let _ = reached.send(());
            }
            hook.release.notified().await;
        }
        Ok(events)
    }

    pub(crate) fn spawn_actor(&self, session: SessionId) -> Result<(), EngineError> {
        let mut actors = self
            .inner
            .sessions
            .actors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.ensure_not_shutting_down()?;
        if !self.inner.store.is_owned(session) {
            return Err(EngineError::SessionOwnedByAnotherProcess(session));
        }
        if actors.contains_key(&session) {
            return Ok(());
        }
        self.inner
            .compaction
            .context_token_estimators
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(session)
            .or_default();
        let engine = self.clone();
        let runtime = tokio::runtime::Handle::try_current()
            .ok()
            .or_else(|| self.inner.runtime.clone());
        let actor =
            SessionActor::spawn(SESSION_MAILBOX_CAPACITY, runtime.as_ref(), move |command| {
                let engine = engine.clone();
                async move { engine.handle_actor_command(session, command).await }
            });
        actors.insert(session, actor);
        Ok(())
    }

    /// Refuses to change `session` when a newer build wrote a state event
    /// this one does not know: such a session can only be viewed. Every
    /// append checks the same in the event log; this answers before a
    /// request starts any work.
    pub(crate) fn ensure_appendable(&self, session: SessionId) -> Result<(), EngineError> {
        self.inner
            .store
            .log(session)?
            .ensure_appendable()
            .map_err(EngineError::Event)
    }

    pub(crate) fn ensure_session_owned(&self, session: SessionId) -> Result<(), EngineError> {
        self.ensure_not_shutting_down()?;
        let adoption_lock = self.inner.store.adoption_lock(session);
        let _adoption = adoption_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.ensure_not_shutting_down()?;
        let write_open = self
            .inner
            .store
            .begin_write(session)
            .map_err(|error| match error {
                SessionError::SessionLocked(_) => {
                    EngineError::SessionOwnedByAnotherProcess(session)
                }
                SessionError::StoreClosed => EngineError::ActorStopped,
                error => error.into(),
            })?;
        if let Err(error) = self.ensure_not_shutting_down() {
            if write_open == crate::session::WriteOpen::Adopting {
                self.inner.store.rollback_adoption(session);
            }
            return Err(error);
        }
        // Nothing is repaired in a render-only session: it takes no appends.
        let render_only = write_open == crate::session::WriteOpen::Adopting
            && self
                .inner
                .store
                .log(session)
                .is_ok_and(|log| log.is_render_only());
        if write_open == crate::session::WriteOpen::Adopting {
            if !render_only && let Err(error) = self.reconcile_session(session) {
                self.inner.store.rollback_adoption(session);
                return Err(error);
            }
            if let Err(error) = self.ensure_not_shutting_down() {
                self.inner.store.rollback_adoption(session);
                return Err(error);
            }
            if let Err(error) = self.inner.store.commit_adoption(session) {
                self.inner.store.rollback_adoption(session);
                return Err(if matches!(error, SessionError::StoreClosed) {
                    EngineError::ActorStopped
                } else {
                    error.into()
                });
            }
            self.ensure_not_shutting_down()?;
            if render_only {
                return Ok(());
            }
            let root = self.inner.store.root_of(session).unwrap_or(session);
            if root == session {
                self.interrupt_stale_descendants_under_adoption(root);
            }
            if let Err(error) = self.recover_missing_delegation_children(session) {
                eprintln!("session {session} missing-child recovery deferred: {error}");
            }
            if let Err(error) = self.rebuild_delegation_registry(root, true) {
                eprintln!("session {session} delegation recovery deferred: {error}");
            }
        }
        Ok(())
    }

    /// Close the abandoned runs throughout an adopted root's tree before
    /// delegation recovery can mistake them for live work. The caller holds
    /// the tree-wide adoption gate: do not recurse into `ensure_session_owned`.
    fn interrupt_stale_descendants_under_adoption(&self, root: SessionId) {
        let store = &self.inner.store;
        let summaries = match store.tree_summaries(root) {
            Ok(summaries) => summaries,
            Err(error) => {
                eprintln!("session {root} descendant recovery deferred: {error}");
                return;
            }
        };
        for child in summaries.into_iter().map(|summary| summary.meta) {
            let id = child.session_id;
            if id == root || child.status != cookie_agent_protocol::SessionStatus::Running {
                continue;
            }
            if self.ensure_not_shutting_down().is_err() {
                return;
            }
            match store.begin_write(id) {
                // An owned session's actor is the authority, not the sweep.
                Ok(crate::session::WriteOpen::AlreadyOwned) => {}
                Ok(crate::session::WriteOpen::Adopting) => {
                    let repair = (|| -> Result<(), EngineError> {
                        let projection = store.get(id)?;
                        if !projection.log.is_render_only()
                            && projection.status == cookie_agent_protocol::SessionStatus::Running
                        {
                            self.reconcile_session(id)?;
                        }
                        Ok(())
                    })();
                    // Keep the durable repair, but relinquish the temporary
                    // writer. Registry recovery must not treat the child as
                    // an opened parent and start its own deferred work merely
                    // because someone opened the root.
                    store.rollback_adoption(id);
                    if let Err(error) = repair {
                        eprintln!("session {id} restart interruption deferred: {error}");
                    }
                }
                Err(error) => eprintln!("session {id} restart interruption deferred: {error}"),
            }
        }
    }

    pub(in crate::runtime) fn ensure_not_shutting_down(&self) -> Result<(), EngineError> {
        if self
            .inner
            .delegation
            .admission_tasks_closing
            .load(std::sync::atomic::Ordering::Acquire)
        {
            Err(EngineError::ActorStopped)
        } else {
            Ok(())
        }
    }

    pub(in crate::runtime) fn reserve_compaction(&self, session: SessionId) -> bool {
        self.inner
            .compaction
            .in_progress
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(session)
    }

    pub(in crate::runtime) async fn finish_compaction(
        &self,
        session: SessionId,
    ) -> Result<(), EngineError> {
        self.on_actor_async(session, move |engine| async move {
            engine.release_compaction_direct(session).await;
            Ok(())
        })
        .await
    }

    /// Releases `session`'s compaction hold and replays the commands it
    /// deferred, in arrival order. Called on the session actor.
    ///
    /// The replay future is boxed as a named type: callers of this function
    /// are themselves reachable from [`Self::handle_actor_command`], so an
    /// opaque return type would make that recursion unresolvable.
    pub(in crate::runtime) fn release_compaction_direct(
        &self,
        session: SessionId,
    ) -> futures_util::future::BoxFuture<'_, ()> {
        if let Some(state) = self
            .inner
            .sessions
            .producers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&session)
        {
            state.starting = false;
        }
        self.subagent_changed(session);
        self.inner
            .compaction
            .in_progress
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&session);
        let deferred = self
            .inner
            .compaction
            .deferred
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&session)
            .unwrap_or_default();
        Box::pin(async move {
            for command in deferred {
                self.handle_actor_command(session, command).await;
            }
            self.inner.compaction.finished.notify_waiters();
        })
    }

    /// Returns once `session` holds no compaction or run-start reservation,
    /// so a submission neither fails nor waits in the one-slot deferral.
    pub(in crate::runtime) async fn wait_for_compaction(&self, session: SessionId) {
        loop {
            let finished = self.inner.compaction.finished.notified();
            tokio::pin!(finished);
            finished.as_mut().enable();
            if !self
                .inner
                .compaction
                .in_progress
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .contains(&session)
            {
                return;
            }
            finished.await;
        }
    }

    pub(in crate::runtime) async fn handle_actor_command(
        &self,
        session: SessionId,
        command: SessionCommand,
    ) {
        if matches!(&command, SessionCommand::Start { .. }) {
            {
                let mut registry = self
                    .inner
                    .sessions
                    .producers
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let state = registry.entry(session).or_default();
                if state.starting {
                    state.preempted = true;
                }
            }
        }
        if let Some(kind) = command.compaction_deferred_kind()
            && self
                .inner
                .compaction
                .in_progress
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .contains(&session)
        {
            let rejected = {
                let mut deferred = self
                    .inner
                    .compaction
                    .deferred
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let queue = deferred.entry(session).or_default();
                let same_kind = queue
                    .iter()
                    .filter(|pending| pending.compaction_deferred_kind() == Some(kind))
                    .count();
                // A resume is safe to repeat, and each client that opens the
                // session sends its own: they wait together, up to a bound,
                // rather than the second failing as if the session refused
                // it (the user hit "is already running" opening a session
                // whose run was starting, 2026-12-16).
                let room = if kind == crate::runtime::compaction::CompactionDeferredKind::Resume {
                    MAX_COMPACTION_DEFERRED_RESUMES
                } else {
                    1
                };
                let rejected = if same_kind >= room {
                    Some(command)
                } else {
                    queue.push_back(command);
                    None
                };
                debug_assert!(
                    queue.len()
                        <= MAX_COMPACTION_DEFERRED_COMMANDS - 1 + MAX_COMPACTION_DEFERRED_RESUMES
                );
                rejected
            };
            if let Some(rejected) = rejected {
                rejected.reject_duplicate_during_compaction(session);
            }
            return;
        }
        let reconcile = match &command {
            SessionCommand::Call {
                reconcile_producers,
                ..
            } => *reconcile_producers,
            SessionCommand::Append { event, .. } => matches!(
                &**event,
                Event::ModelTurnCommitted { .. }
                    | Event::RunFinished { .. }
                    | Event::GoalActivated { .. }
                    | Event::GoalChecklistRevised { .. }
                    | Event::GoalLifecycleChanged { .. }
                    | Event::ProducerMessageAccepted { .. }
                    | Event::ProducerMessageConsumed { .. }
                    | Event::ProducerMessageDiscarded { .. }
                    | Event::UserInputAdmitted { .. }
                    | Event::UserInputSubmitted { .. }
                    | Event::UserInputRecalled { .. }
            ),
            SessionCommand::Start { .. }
            | SessionCommand::Resume { .. }
            | SessionCommand::PromotePendingOrComplete { .. }
            | SessionCommand::PromotePendingInputs { .. } => true,
        };
        match command {
            SessionCommand::Call { call, .. } => call(self.clone()).await,
            SessionCommand::Append {
                _artifact_handoff,
                run,
                origin,
                event,
                acknowledged,
                reply,
            } => {
                #[cfg(test)]
                if matches!(
                    &*event,
                    Event::MessageInjected { .. }
                        | Event::UserInputTransformed { .. }
                        | Event::UserInputSubmitted { .. }
                        | Event::RunFinished {
                            outcome: cookie_agent_protocol::Open::Known(
                                cookie_agent_protocol::RunOutcome::Failed { .. }
                            )
                        }
                ) && crate::runtime::take_injected_failure(
                    &self.inner.test_hooks.run_setup_append_failures,
                ) {
                    let event_name = match &*event {
                        Event::MessageInjected { .. } => "message injected",
                        Event::UserInputTransformed { .. } => "user input transformed",
                        Event::UserInputSubmitted { .. } => "user input submitted",
                        Event::RunFinished {
                            outcome:
                                cookie_agent_protocol::Open::Known(
                                    cookie_agent_protocol::RunOutcome::Failed { .. },
                                ),
                        } => "run failed",
                        _ => unreachable!("run setup failure filter checked"),
                    };
                    let _ = reply.send(Err(EngineError::Mcp(format!(
                        "injected {event_name} append failure"
                    ))));
                    return;
                }
                let _ = reply.send(off_worker(|| {
                    if acknowledged {
                        self.append_acknowledged_direct(session, run, origin, *event)
                    } else {
                        self.append_direct(session, run, origin, *event)
                    }
                }));
            }
            SessionCommand::Start {
                params,
                queued_seq,
                origin,
                admission,
                reply,
            } => {
                if !self.reserve_compaction(session) {
                    let _ = reply.send(Err(EngineError::SessionRunning(session)));
                } else {
                    let engine = self.clone();
                    tokio::spawn(async move {
                        let child_session_id = params.session;
                        // A client's start is answered once its input is
                        // recorded; the rest of the setup reports through
                        // the run. A delegate admission waits for the whole
                        // setup, as its parent records the child's run.
                        let (admitted, mut admitted_run) = tokio::sync::oneshot::channel();
                        let start = engine.start_run_direct(
                            params,
                            origin,
                            admission,
                            false,
                            admission.is_none().then_some(admitted),
                            queued_seq,
                        );
                        tokio::pin!(start);
                        let mut reply = Some(reply);
                        let mut result = tokio::select! {
                            result = &mut start => result,
                            Ok(run_id) = &mut admitted_run => {
                                if let Some(reply) = reply.take() {
                                    let _ = reply.send(Ok(cookie_agent_protocol::RunStartResult { run_id }));
                                }
                                start.await
                            }
                        };
                        if let (Some((invocation_id, generation)), Ok(started)) =
                            (admission, result.as_ref())
                            && let Err(error) = engine.publish_admission_run(
                                invocation_id,
                                generation,
                                child_session_id,
                                started.run_id,
                            )
                        {
                            let _ = engine.cancel_run_durably(
                                started.run_id,
                                Some("delegate admission could not be published".into()),
                            );
                            result = Err(error);
                        }
                        if let Err(error) = engine.finish_compaction(session).await
                            && result.is_ok()
                        {
                            result = Err(error);
                        }
                        let Some(reply) = reply else {
                            if let Err(error) = result {
                                eprintln!(
                                    "session {session}: a run's setup failed after its input was recorded: {error}"
                                );
                            }
                            return;
                        };
                        let started = result.as_ref().ok().map(|result| result.run_id);
                        if reply.send(result).is_err()
                            && admission.is_some()
                            && let Some(run_id) = started
                        {
                            let _ = engine.cancel_run_durably(
                                run_id,
                                Some("delegate admission reply abandoned".into()),
                            );
                        }
                    });
                }
            }
            SessionCommand::Resume { reply } => {
                let result = self
                    .resolve_interrupted_direct(session)
                    .await
                    .and_then(|()| Ok(self.inner.store.get(session)?.metadata()));
                let _ = reply.send(result);
            }
            SessionCommand::PromotePendingOrComplete {
                run,
                final_text,
                complete_if_empty,
                reply,
            } => {
                let result = self.active_run_in(session, run).and_then(|_| {
                    self.promote_pending_or_complete_direct(
                        session,
                        run,
                        final_text,
                        complete_if_empty,
                    )
                });
                let _ = reply.send(result);
            }
            SessionCommand::PromotePendingInputs { run, reply } => {
                let result = self.active_run_in(session, run).and_then(|_| {
                    self.promote_producer_inputs_direct(session, run, false)?;
                    let unapplied = self
                        .inner
                        .store
                        .log(session)?
                        .state()
                        .unapplied_submissions(run)
                        .collect::<Vec<_>>();
                    for user_input_seq in unapplied {
                        self.append_direct(
                            session,
                            Some(run),
                            crate::runtime::event_origin("engine:model-loop"),
                            Event::UserInputApplied { user_input_seq },
                        )?;
                    }
                    self.claim_producer_snapshot_direct(session, run)
                });
                let _ = reply.send(result);
            }
        }
        if reconcile && let Err(error) = self.reconcile_producers_direct(session, None) {
            eprintln!("session {session} producer reconciliation failed: {error}");
        }
    }

    /// Submits the run's pending inputs, completing the run when nothing was
    /// left to promote. Returns whether the run continues. Called on the
    /// session actor.
    fn promote_pending_or_complete_direct(
        &self,
        session: SessionId,
        run: RunId,
        final_text: Option<String>,
        complete_if_empty: bool,
    ) -> Result<bool, EngineError> {
        let mut promoted = self.promote_producer_inputs_direct(session, run, false)?;
        for pending in pending_inputs(&self.inner.store.log(session)?.state(), run) {
            self.append_direct(
                session,
                Some(run),
                pending.origin,
                Event::UserInputSubmitted {
                    content: pending.content,
                    client_input_id: None,
                },
            )?;
            promoted = true;
        }
        promoted |= self.promote_producer_inputs_direct(session, run, false)?;
        if !promoted && complete_if_empty {
            // The run's task stops once it completes: its entry goes as the
            // completion is published.
            let released = self.release_active_run(session, run);
            if let Err(error) = self.append_direct(
                session,
                Some(run),
                crate::runtime::event_origin("engine:model-loop"),
                Event::run_finished(cookie_agent_protocol::RunOutcome::completed(final_text)),
            ) {
                self.restore_active_run(run, released);
                return Err(error);
            }
        }
        Ok(promoted)
    }
}

/// Where `run` starts in `events`: the index of its `RunStarted`, looked
/// for from the end, since the run asked about is nearly always the latest.
#[cfg(test)]
fn run_start_index<E: std::borrow::Borrow<StoredEvent>>(events: &[E], run: RunId) -> Option<usize> {
    events.iter().rposition(|event| {
        let event = event.borrow();
        event.run_id == Some(run) && matches!(event.payload, Event::RunStarted { .. })
    })
}

/// The inputs admitted for `run`, the log's latest, that it has yet to submit.
pub(in crate::runtime) fn pending_inputs(
    state: &crate::events::LogState,
    run: RunId,
) -> Vec<PendingInput> {
    state
        .pending_inputs(run)
        .iter()
        .filter_map(|event| match &event.payload {
            Event::UserInputAdmitted { content, .. } => Some(PendingInput {
                admission_seq: event.seq,
                origin: event
                    .origin
                    .clone()
                    .unwrap_or_else(|| crate::runtime::event_origin("user")),
                content: content.clone(),
            }),
            _ => None,
        })
        .collect()
}

/// [`pending_inputs`] by a scan: the run's own events and the runless
/// admissions queued since the run before it ended.
#[cfg(test)]
pub(in crate::runtime) fn pending_inputs_scan<E: std::borrow::Borrow<StoredEvent>>(
    events: &[E],
    run: RunId,
) -> Vec<PendingInput> {
    let mut pending = std::collections::VecDeque::new();
    let mut initial_input_submitted = false;
    let start = run_start_index(events, run);
    let run_start_seq = start.map(|start| events[start].borrow().seq);
    // The run before this one ended at `previous_terminal`; nothing before
    // it passes the filter below.
    let previous_terminal = start.and_then(|start| {
        events[..start]
            .iter()
            .rposition(|event| matches!(event.borrow().payload, Event::RunFinished { .. }))
    });
    let previous_terminal_seq =
        previous_terminal.map_or(0, |previous| events[previous].borrow().seq);
    let events = events[previous_terminal.unwrap_or(0)..]
        .iter()
        .map(std::borrow::Borrow::borrow);
    for event in events.filter(|event| {
        event.run_id == Some(run)
            || (run_start_seq.is_some_and(|run_start_seq| event.seq < run_start_seq)
                && event.seq > previous_terminal_seq
                && event.run_id.is_none()
                && matches!(
                    event.payload,
                    Event::UserInputAdmitted { .. } | Event::UserInputRecalled { .. }
                ))
    }) {
        match &event.payload {
            Event::ProducerMessageAdmitted { .. } => initial_input_submitted = true,
            Event::UserInputAdmitted { content, .. } => pending.push_back(PendingInput {
                admission_seq: event.seq,
                origin: event
                    .origin
                    .clone()
                    .unwrap_or_else(|| crate::runtime::event_origin("user")),
                content: content.clone(),
            }),
            Event::UserInputRecalled { user_input_seq, .. } => {
                if let Some(position) = pending
                    .iter()
                    .position(|pending| pending.admission_seq == *user_input_seq)
                {
                    pending.remove(position);
                }
            }
            Event::UserInputSubmitted { .. } => {
                if initial_input_submitted {
                    pending.pop_front();
                } else {
                    initial_input_submitted = true;
                }
            }
            Event::RunFinished { .. } => pending.clear(),
            _ => {}
        }
    }
    pending.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use cookie_agent_protocol::{RunId, SessionId, StoredEvent};

    use super::{Event, PendingInput, pending_inputs_scan};

    fn event(run: RunId, seq: u64, payload: Event) -> StoredEvent {
        StoredEvent {
            engine_version: None,
            origin: None,
            session_id: SessionId::new_v7(),
            run_id: Some(run),
            seq,
            timestamp: jiff::Timestamp::now(),
            payload,
        }
    }

    #[test]
    fn pending_lane_replays_fifo_promotion_targeted_recall_and_terminal_voiding() {
        let run = RunId::new_v7();
        let events = vec![
            event(
                run,
                1,
                Event::UserInputSubmitted {
                    content: "initial".into(),
                    client_input_id: None,
                },
            ),
            event(
                run,
                2,
                Event::UserInputAdmitted {
                    content: "one".into(),
                    client_input_id: None,
                },
            ),
            event(
                run,
                3,
                Event::UserInputAdmitted {
                    content: "two".into(),
                    client_input_id: None,
                },
            ),
            event(
                run,
                4,
                Event::UserInputRecalled {
                    user_input_seq: 3,
                    content: "two".into(),
                },
            ),
            event(
                run,
                5,
                Event::UserInputAdmitted {
                    content: "three".into(),
                    client_input_id: None,
                },
            ),
            event(
                run,
                6,
                Event::UserInputSubmitted {
                    content: "one".into(),
                    client_input_id: None,
                },
            ),
        ];
        assert_eq!(
            pending_inputs_scan(&events, run),
            vec![PendingInput {
                admission_seq: 5,
                origin: cookie_agent_protocol::EventOrigin::new("user").unwrap(),
                content: "three".into(),
            }]
        );
        let replayed = serde_json::from_slice::<Vec<StoredEvent>>(
            &serde_json::to_vec(&events).expect("serialize replay events"),
        )
        .expect("deserialize replay events");
        assert_eq!(
            pending_inputs_scan(&replayed, run),
            pending_inputs_scan(&events, run)
        );

        let mut terminal = replayed;
        terminal.push(event(
            run,
            7,
            Event::run_finished(cookie_agent_protocol::RunOutcome::Cancelled { reason: None }),
        ));
        assert!(pending_inputs_scan(&terminal, run).is_empty());
    }

    #[test]
    fn targeted_recall_removes_only_its_admission_sequence() {
        let run = RunId::new_v7();
        let events = vec![
            event(
                run,
                1,
                Event::UserInputSubmitted {
                    content: "initial".into(),
                    client_input_id: None,
                },
            ),
            event(
                run,
                2,
                Event::UserInputAdmitted {
                    content: "resume".into(),
                    client_input_id: None,
                },
            ),
            event(
                run,
                3,
                Event::UserInputAdmitted {
                    content: "direct steer".into(),
                    client_input_id: None,
                },
            ),
            event(
                run,
                4,
                Event::UserInputRecalled {
                    user_input_seq: 2,
                    content: "resume".into(),
                },
            ),
        ];
        assert_eq!(
            pending_inputs_scan(&events, run),
            vec![PendingInput {
                admission_seq: 3,
                origin: cookie_agent_protocol::EventOrigin::new("user").unwrap(),
                content: "direct steer".into(),
            }]
        );
    }
}

/// When an append's commit point is synced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppendSync {
    /// Before the append returns and the record publishes.
    Wait,
    /// By [`Engine::sync_appended`], which the caller runs before acting on
    /// the record; it publishes then.
    Defer,
    /// In the background: the append returns, and the record publishes,
    /// once it is written. For the user's own input only.
    Acknowledge,
}

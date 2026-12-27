use std::{collections::HashSet, sync::Arc, time::Duration};

#[cfg(test)]
use cookie_agent_protocol::EventPayload as Event;
use cookie_agent_protocol::{SessionId, SessionOrigin, SessionStatus};
use jiff::Timestamp;

use crate::runtime::helpers::root_id;
use crate::runtime::{Engine, EngineError, SessionCommand, delegation::DelegationState};

const JANITOR_INTERVAL: Duration = Duration::from_secs(60);

/// Every this many janitor passes (ten minutes), the lock and sync timing
/// of the passes between is logged in one line, when there was any
/// (`docs/site/specs/store-locks-and-durability.md`, section 5).
const TIMING_SUMMARY_PASSES: u32 = 10;

impl Engine {
    pub(in crate::runtime) fn start_subagent_janitor(&self) {
        let Some(runtime) = self.inner.runtime.clone() else {
            return;
        };
        let inner = std::sync::Arc::downgrade(&self.inner);
        let task = runtime.spawn(async move {
            let mut passes = 0_u32;
            let mut freed = crate::heap::FreedMemory::default();
            let mut memory = crate::runtime::memory_watch::MemoryWatch::default();
            loop {
                tokio::time::sleep(JANITOR_INTERVAL).await;
                passes += 1;
                if passes.is_multiple_of(TIMING_SUMMARY_PASSES)
                    && let Some(summary) = crate::timing::take_summary()
                {
                    eprintln!("cookie-agent: lock and sync timing, last 10 min: {summary}");
                }
                let Some(inner) = inner.upgrade() else {
                    break;
                };
                let engine = Engine { inner };
                // Before oomd would kill the whole unit, say so.
                memory.check(&engine.inner.status);
                if engine
                    .inner
                    .delegation
                    .admission_tasks_closing
                    .load(std::sync::atomic::Ordering::Acquire)
                {
                    break;
                }
                // Counted share link views reach the disk, and expired
                // links leave it.
                {
                    let engine = engine.clone();
                    let _ = tokio::task::spawn_blocking(move || engine.flush_shares()).await;
                }
                if let Err(error) = engine.evict_idle_subagents().await {
                    eprintln!("subagent session janitor failed: {error}");
                }
                // How long a root session tree sits unused before the janitor
                // pages it out. Viewing it again, or any command, reloads it.
                let idle_after = engine
                    .inner
                    .config
                    .load()
                    .runtime
                    .server
                    .session_idle_eviction_after;
                if let Err(error) = engine.evict_idle_roots_with(idle_after).await {
                    eprintln!("root session janitor failed: {error}");
                }
                // Finished sessions are archived after the trees in memory
                // were paged out (`docs/site/specs/large-sessions.md`
                // section 3.3).
                engine
                    .archive_idle_sessions(
                        passes.is_multiple_of(super::archive::ROOT_ARCHIVE_PASSES),
                    )
                    .await;
                // Servers of sessions paged out, or nobody wants any more,
                // stop after `[mcp] idle_stop_after`.
                engine.refresh_mcp_wanted();
                let sweeper = engine.clone();
                if let Err(error) = crate::runtime::blocking_io::run(move || {
                    sweeper.sweep_artifact_candidates(std::time::Instant::now());
                })
                .await
                {
                    eprintln!("artifact collection failed: {error}");
                }
                engine.inner.store.prune_read_only_logs();
                // Last, so what this pass paged out goes back at once.
                // What a catalog check left does not wait for the runs to end.
                let catalog_checked = engine
                    .inner
                    .catalog_refresh
                    .freed_memory
                    .swap(false, std::sync::atomic::Ordering::Relaxed);
                let wait_for_more = engine.runs_going() && !catalog_checked;
                if let Ok(released) = tokio::task::spawn_blocking(move || {
                    freed.release(wait_for_more);
                    freed
                })
                .await
                {
                    freed = released;
                }
            }
        });
        *self
            .inner
            .janitor_task
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(task);
    }

    pub(in crate::runtime) async fn evict_idle_subagents(
        &self,
    ) -> Result<Vec<SessionId>, EngineError> {
        let cap = self
            .inner
            .config
            .load()
            .runtime
            .delegation
            .max_resident_subagents;
        let idle_after = self
            .inner
            .config
            .load()
            .runtime
            .delegation
            .idle_eviction_after;
        self.evict_idle_subagents_with(cap, idle_after).await
    }

    pub(in crate::runtime) async fn evict_idle_subagents_with(
        &self,
        cap: usize,
        idle_after: Duration,
    ) -> Result<Vec<SessionId>, EngineError> {
        let delegation_admission = self.inner.delegation.admission.lock().await;
        // The cap applies to each tree on its own: one tree's activity never
        // pages out another tree's children (tree-local C10).
        let over_cap = self
            .inner
            .store
            .resident_subagent_counts()
            .into_iter()
            .filter(|(_, count)| *count > cap)
            .map(|(root, _)| root)
            .collect::<std::collections::HashSet<_>>();
        if over_cap.is_empty() {
            return Ok(Vec::new());
        }
        let now = Timestamp::now();
        let mut candidates = self
            .inner
            .store
            .all()
            .into_iter()
            .filter_map(|session| {
                let SessionOrigin::Delegated {
                    root_session_id, ..
                } = session.meta.origin
                else {
                    return None;
                };
                if !over_cap.contains(&root_session_id) {
                    return None;
                }
                let ended_at = self.subagent_eviction_ended_at(&session, now, idle_after)?;
                Some((ended_at, root_session_id, session.meta.session_id))
            })
            .collect::<Vec<_>>();
        candidates.sort_by_key(|(ended_at, _, session_id)| (*ended_at, *session_id));

        let mut evicted = Vec::new();
        let mut closing = Vec::new();
        for (_, root, session_id) in candidates {
            if self
                .inner
                .store
                .resident_subagent_counts()
                .get(&root)
                .is_none_or(|count| *count <= cap)
            {
                continue;
            }
            let _residency = self
                .lock_residency("evicting idle subagent", session_id)
                .await;
            let Some(session) = self.inner.store.get_resident(session_id) else {
                continue;
            };
            if self
                .subagent_eviction_ended_at(&session, Timestamp::now(), idle_after)
                .is_none()
            {
                continue;
            }
            #[cfg(test)]
            let hook = self
                .inner
                .test_hooks
                .janitor_before_barrier_hook
                .lock()
                .expect("janitor barrier hook lock poisoned")
                .take();
            #[cfg(test)]
            if let Some(hook) = hook {
                if let Some(reached) = hook
                    .reached
                    .lock()
                    .expect("janitor barrier reached lock poisoned")
                    .take()
                {
                    let _ = reached.send(());
                }
                hook.release.notified().await;
            }
            self.drain_actor(session_id).await?;
            let Some(session) = self.inner.store.get_resident(session_id) else {
                continue;
            };
            if self
                .subagent_eviction_ended_at(&session, Timestamp::now(), idle_after)
                .is_none()
            {
                continue;
            }
            let last_event_seq = session.meta.last_event_seq;
            self.inner
                .sessions
                .actors
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&session_id);
            if self.inner.store.evict(session_id)? {
                self.inner
                    .store
                    .notify_evicted_subscribers(session_id, last_event_seq);
                self.clear_evicted_session_caches(session_id);
                evicted.push(session_id);
                closing.extend(self.take_acp_session_to_close(session_id));
            }
        }
        drop(delegation_admission);
        self.finish_evicted_acp_sessions(closing).await;
        Ok(evicted)
    }

    /// Whether a run or a compaction is going anywhere in the daemon. Narrower
    /// than [`Self::busy_roots`], which a message no run has picked up, or a
    /// background call, keeps busy for as long as it lasts.
    fn runs_going(&self) -> bool {
        !self
            .inner
            .sessions
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_empty()
            || !self
                .inner
                .compaction
                .in_progress
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_empty()
    }

    /// The roots of the resident trees the idle janitor keeps whatever their
    /// age: a session of the tree has pending work (a run, an approval or
    /// question, a background call), or a subagent that can still wake it.
    /// A session list shows them whatever its window
    /// (`docs/site/specs/session-storage-v3.md` section 4.3).
    pub(crate) fn busy_roots(&self) -> HashSet<SessionId> {
        self.inner
            .store
            .all()
            .iter()
            .filter(|session| {
                self.session_has_pending_work(session)
                    || self.delegation_can_wake(session.meta.session_id)
            })
            .map(|session| root_id(&session.meta.origin, session.meta.session_id))
            .collect()
    }

    /// Whether the delegation that runs `session` has not finished, or owes
    /// its parent a background report.
    pub(in crate::runtime) fn delegation_can_wake(&self, session: SessionId) -> bool {
        self.inner
            .delegation
            .by_session
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&session)
            .is_some_and(|record| {
                !matches!(record.state, DelegationState::Finished(_))
                    || record.background && !record.notification_sent
            })
    }

    pub(in crate::runtime) fn subagent_eviction_ended_at(
        &self,
        session: &crate::session::SessionProjection,
        now: Timestamp,
        idle_after: Duration,
    ) -> Option<Timestamp> {
        if !matches!(session.meta.origin, SessionOrigin::Delegated { .. })
            || session.runs.is_empty()
            || self.session_has_pending_work(session)
            || self.delegation_can_wake(session.meta.session_id)
        {
            return None;
        }
        let ended_at = session.log.state().last_run_end()?;
        let idle = Duration::try_from(now.duration_since(ended_at)).ok()?;
        (idle > idle_after).then_some(ended_at)
    }

    /// Whether anything still needs `session` in memory: a live or queued
    /// run, compaction, an approval, unadmitted input, or producer work
    /// about to happen. A producer that only holds a registration does not
    /// pin it (`Engine::producers_pin_session`).
    fn session_has_pending_work(&self, session: &crate::session::SessionProjection) -> bool {
        self.session_has_work_going(session) || self.producers_pin_session(session.meta.session_id)
    }

    /// [`Self::session_has_pending_work`], leaving out producer messages.
    pub(in crate::runtime) fn session_has_work_going(
        &self,
        session: &crate::session::SessionProjection,
    ) -> bool {
        let session_id = session.meta.session_id;
        session.status == SessionStatus::Running
            || session
                .runs
                .values()
                .any(|run| matches!(run.status, SessionStatus::Running | SessionStatus::Idle))
            || self
                .inner
                .sessions
                .active
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .values()
                .any(|active| active.session == session_id)
            || self
                .inner
                .delegation
                .queue
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .contains(&session_id)
            || self
                .inner
                .compaction
                .in_progress
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .contains(&session_id)
            || self
                .inner
                .approvals
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .keys()
                .any(|(pending, _)| *pending == session_id)
            || !session.log.state().runless_pending_inputs().is_empty()
            || self.acp_background_pending(session_id)
    }

    /// Pages out root session trees nobody has used for `idle_after`: no
    /// event, no live tail, and no pending work anywhere in the tree. A tree
    /// goes whole or not at all, children first, so an evicted root never
    /// leaves resident children behind it. Its runtime-only settings (the
    /// permission mode, context calibration) survive for when it reloads.
    pub(in crate::runtime) async fn evict_idle_roots_with(
        &self,
        idle_after: Duration,
    ) -> Result<Vec<SessionId>, EngineError> {
        let delegation_admission = self.inner.delegation.admission.lock().await;
        let now = Timestamp::now();
        let resident = self.inner.store.all();
        let candidates = resident
            .iter()
            .filter(|session| self.root_tree_idle(session, &resident, now, idle_after))
            .map(|session| session.meta.session_id)
            .collect::<Vec<_>>();
        let mut evicted = Vec::new();
        let mut closing = Vec::new();
        for root in candidates {
            let _residency = self.lock_residency("evicting the idle tree of", root).await;
            let still_idle = |engine: &Self| {
                let resident = engine.inner.store.all();
                resident.iter().any(|session| {
                    session.meta.session_id == root
                        && engine.root_tree_idle(session, &resident, Timestamp::now(), idle_after)
                })
            };
            if !still_idle(self) {
                continue;
            }
            // Drain each tree member's actor so nothing it already accepted
            // is cut off, then re-check: the drained work may have used it.
            let members = self
                .inner
                .store
                .all()
                .into_iter()
                .filter(|session| root_id(&session.meta.origin, session.meta.session_id) == root)
                .map(|session| session.meta.session_id)
                .collect::<Vec<_>>();
            for member in &members {
                self.drain_actor(*member).await?;
            }
            if !still_idle(self) {
                continue;
            }
            // Children first, root last.
            let mut ordered = members.clone();
            ordered.sort_by_key(|member| *member == root);
            for member in ordered {
                let Some(session) = self.inner.store.get_resident(member) else {
                    continue;
                };
                let last_event_seq = session.meta.last_event_seq;
                self.inner
                    .sessions
                    .actors
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(&member);
                if !self.inner.store.evict(member)? {
                    // A log never persisted (an empty session) stays put.
                    continue;
                }
                self.inner
                    .store
                    .notify_evicted_subscribers(member, last_event_seq);
                if member == root {
                    self.retain_registrations_on_eviction(member);
                    self.inner
                        .deferral_views
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .remove(&member);
                } else {
                    self.clear_evicted_session_caches(member);
                }
                evicted.push(member);
                closing.extend(self.take_acp_session_to_close(member));
            }
            if members
                .iter()
                .all(|member| !self.inner.store.is_resident(*member))
            {
                self.forget_evicted_tree(root, &members);
            }
        }
        drop(delegation_admission);
        self.finish_evicted_acp_sessions(closing).await;
        Ok(evicted)
    }

    /// Closes the ACP sessions of the sessions an eviction paged out, taken
    /// as it paged them out. An evicted session's ACP session ends as a
    /// deleted one's does; its next turn resumes or loads it, or starts a
    /// new one, once this one closed.
    pub(in crate::runtime) async fn finish_evicted_acp_sessions(
        &self,
        closing: Vec<crate::runtime::acp::runner::ClosingAcpSession>,
    ) {
        #[cfg(test)]
        let hook = self
            .inner
            .test_hooks
            .acp_eviction_close_hook
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        #[cfg(test)]
        if let Some(hook) = hook {
            if let Some(reached) = hook
                .reached
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
            {
                let _ = reached.send(());
            }
            hook.release.notified().await;
        }
        for closing in closing {
            self.finish_acp_session_close(closing).await;
        }
    }

    /// Drops what the engine keeps for the sessions of a tree paged out
    /// whole. What the tree's load handed over (its delegation records and
    /// the registry built from them) goes with the tree's load, so the next
    /// use loads the tree again and hands it over anew.
    pub(in crate::runtime) fn forget_evicted_tree(&self, root: SessionId, members: &[SessionId]) {
        let members = members.iter().copied().collect::<HashSet<_>>();
        self.inner.store.unload_tree(root, || {
            self.inner.delegation_events.forget_sessions(&members);
            self.inner
                .delegation
                .by_session
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .retain(|child, record| {
                    !members.contains(child) && !members.contains(&record.parent_session_id)
                });
        });
        self.inner.memory_seen.forget_sessions(&members);
        self.forget_reviews(&members);
        self.inner
            .sessions
            .forks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|(source, _), _| !members.contains(source));
        // A steer holding its session's order keeps it.
        self.inner
            .sessions
            .steer_order
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|session, order| !members.contains(session) || Arc::strong_count(order) > 1);
    }

    /// Whether `session` is a root whose whole resident tree has been unused
    /// for `idle_after`.
    fn root_tree_idle(
        &self,
        session: &crate::session::SessionProjection,
        resident: &[Arc<crate::session::SessionProjection>],
        now: Timestamp,
        idle_after: Duration,
    ) -> bool {
        if !matches!(session.meta.origin, SessionOrigin::Root) {
            return false;
        }
        let root = session.meta.session_id;
        let unused = |member: &crate::session::SessionProjection| {
            // Cheap checks first: the pending-work check scans the log.
            // `last_activity` leaves out what counts as no activity, a
            // compaction before the prompt cache expires among it.
            member.log.last_event().is_some()
                && Duration::try_from(now.duration_since(member.meta.last_activity))
                    .is_ok_and(|idle| idle > idle_after)
                && !self.inner.store.has_live_tail(member.meta.session_id)
                && !self.session_has_work_going(member)
                && !self.producers_keep_resident(member)
        };
        unused(session)
            && resident
                .iter()
                .filter(|member| {
                    matches!(
                        member.meta.origin,
                        SessionOrigin::Delegated { root_session_id, .. } if root_session_id == root
                    )
                })
                .all(|child| {
                    unused(child)
                        && self
                            .subagent_eviction_ended_at(child, now, idle_after)
                            .is_some()
                })
    }

    /// Waits until `session`'s actor has run everything queued before now.
    pub(in crate::runtime) async fn drain_actor(
        &self,
        session: SessionId,
    ) -> Result<(), EngineError> {
        let actor = self
            .inner
            .sessions
            .actors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&session)
            .cloned();
        if let Some(actor) = actor {
            let (barrier, receiver) = SessionCommand::call(false, |_| async { Ok(()) });
            actor
                .send(barrier)
                .await
                .map_err(|_| EngineError::ActorStopped)?;
            receiver.await.map_err(|_| EngineError::ActorStopped)??;
        }
        Ok(())
    }

    pub(in crate::runtime) fn clear_evicted_session_caches(&self, session_id: SessionId) {
        self.retain_registrations_on_eviction(session_id);
        self.inner
            .compaction
            .context_token_estimators
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&session_id);
        self.inner
            .compaction
            .in_progress
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&session_id);
        self.inner
            .compaction
            .deferred
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&session_id);
        self.inner
            .deferral_views
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&session_id);
        self.inner
            .memory_seen
            .forget_sessions(&HashSet::from([session_id]));
        self.forget_reviews(&HashSet::from([session_id]));
        let mut steer_order = self
            .inner
            .sessions
            .steer_order
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if steer_order
            .get(&session_id)
            .is_some_and(|order| Arc::strong_count(order) == 1)
        {
            steer_order.remove(&session_id);
        }
    }
}

#[cfg(test)]
pub(in crate::runtime) fn has_runless_pending_inputs(
    events: &[Arc<cookie_agent_protocol::StoredEvent>],
) -> bool {
    // Back from the end to the latest run's finish: an input admitted
    // outside a run since then is pending unless a later record recalled it.
    let mut recalled = Vec::new();
    for event in events
        .iter()
        .rev()
        .take_while(|event| !matches!(event.payload, Event::RunFinished { .. }))
        .filter(|event| event.run_id.is_none())
    {
        match &event.payload {
            Event::UserInputAdmitted { .. } if !recalled.contains(&event.seq) => return true,
            Event::UserInputRecalled { user_input_seq, .. } => recalled.push(*user_input_seq),
            _ => {}
        }
    }
    false
}

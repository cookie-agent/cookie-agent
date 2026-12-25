use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    sync::Arc,
    time::Instant,
};

use cookie_agent_protocol::*;

use crate::goal_projection::GoalProducerProjection;
pub(crate) use crate::goal_projection::{pending, producer_state_pending};
use crate::runtime::{Engine, EngineError, Event, event_origin};

pub(in crate::runtime) fn producer_description(prefix: &str, detail: &str) -> SafeDisplayText {
    let mut text = String::from(prefix);
    for character in detail.trim().chars() {
        let character = if character.is_control() {
            ' '
        } else {
            character
        };
        if text.len() + character.len_utf8() > SafeDisplayText::MAX_BYTES {
            break;
        }
        text.push(character);
    }
    SafeDisplayText::new(text).expect("bounded control-free producer description")
}

#[test]
fn producer_descriptions_are_control_free_and_utf8_bounded() {
    assert_eq!(
        producer_description("Goal started: ", "  first\nsecond\tstep  ").as_str(),
        "Goal started: first second step"
    );
    for prefix in [
        "Goal reminder: ",
        "Goal paused: ",
        "Goal cancelled: ",
        "Delegation completed: ",
    ] {
        let text = producer_description(prefix, &"\u{e9}".repeat(1024));
        assert!(text.as_str().starts_with(prefix));
        assert!(text.as_str().len() <= SafeDisplayText::MAX_BYTES);
        assert!(text.as_str().len() >= SafeDisplayText::MAX_BYTES - 1);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProducerAuthority {
    pub owner: ProducerOwner,
    pub connection_epoch: Option<u64>,
}

/// An external sender's connection: the source the daemon derived for it and
/// the epoch of the live connection. Every external producer operation
/// arrives with one, whatever kind of connection carried it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExternalConnection {
    pub source: ProducerSource,
    pub epoch: u64,
}

impl ExternalConnection {
    /// The authority of this connection's producer `name`.
    fn authority(&self, name: ProducerName) -> ProducerAuthority {
        ProducerAuthority {
            owner: ProducerOwner::external(self.source.clone(), name),
            connection_epoch: Some(self.epoch),
        }
    }
}

/// Whether a caller acting as `caller` may discard a message of `message`:
/// an external sender owns every message of its source, whatever the
/// producer name; any other owner only its own.
fn owns_message(caller: &ProducerOwner, message: &ProducerOwner) -> bool {
    match (caller.source(), message.source()) {
        (Some(caller), Some(message)) => caller == message,
        _ => caller == message,
    }
}

pub(in crate::runtime) struct Registration {
    id: ProducerId,
    pub(in crate::runtime) authority: ProducerAuthority,
    registered: Instant,
}

enum ProjectionRef<'a> {
    Harvested(&'a GoalProducerProjection),
    Folded(Arc<GoalProducerProjection>),
}

impl std::ops::Deref for ProjectionRef<'_> {
    type Target = GoalProducerProjection;

    fn deref(&self) -> &GoalProducerProjection {
        match self {
            Self::Harvested(projection) => projection,
            Self::Folded(projection) => projection,
        }
    }
}

#[derive(Default)]
pub(in crate::runtime) struct SessionProducers {
    pub(in crate::runtime) registrations: Vec<Registration>,
    pub(in crate::runtime) wake_scheduled: bool,
    pub(in crate::runtime) starting: bool,
    pub(in crate::runtime) preempted: bool,
    diagnostics: HashSet<String>,
}

impl Engine {
    /// One producer operation of an external sender, whatever connection
    /// carried it.
    pub(crate) async fn dispatch_external_producer(
        &self,
        connection: ExternalConnection,
        operation: ExternalProducerOperation,
    ) -> Result<ExternalProducerResult, EngineError> {
        self.validate_external_connection(&connection)?;
        match operation {
            ExternalProducerOperation::Register(params) => {
                self.ensure_external_scope(&connection, params.session_id)?;
                let producer_id = self
                    .register_producer(params.session_id, connection.authority(params.name))
                    .await?;
                Ok(ExternalProducerResult::Register(ProducerRegisterResult {
                    producer_id,
                }))
            }
            ExternalProducerOperation::Send(params) => {
                self.ensure_external_scope(&connection, params.session_id)?;
                let limit = self.inner.config.load().runtime.producers.max_body_bytes;
                if params.body.is_empty() || params.body.len() > limit {
                    return Err(EngineError::Producer(format!(
                        "body must be 1 to {limit} bytes ([producers] max_body_bytes)"
                    )));
                }
                let authority = self.external_registration_authority(
                    params.session_id,
                    params.producer_id,
                    &connection,
                )?;
                let message_id = self
                    .send_producer_message(
                        params.session_id,
                        authority,
                        params.producer_id,
                        params.mode,
                        params.idempotency_key,
                        params.description,
                        params.body,
                    )
                    .await?;
                Ok(ExternalProducerResult::Send(ProducerSendResult {
                    message_id,
                }))
            }
            ExternalProducerOperation::Unregister(params) => {
                self.ensure_external_scope(&connection, params.session_id)?;
                let authority = self.external_registration_authority(
                    params.session_id,
                    params.producer_id,
                    &connection,
                )?;
                self.unregister_producer(params.session_id, authority, params.producer_id)
                    .await?;
                Ok(ExternalProducerResult::Unregister(
                    ProducerUnregisterResult {},
                ))
            }
            ExternalProducerOperation::Discard(params) => {
                self.ensure_external_scope(&connection, params.session_id)?;
                // Discard addresses a message of the source, whatever its
                // producer name; the name here only fills the owner shape.
                let authority = connection.authority(ProducerName::default_name());
                self.discard_producer_message(params.session_id, authority, params.message_id)
                    .await?;
                Ok(ExternalProducerResult::Discard(ProducerDiscardResult {}))
            }
        }
    }

    /// The authority of `connection`'s registration `producer_id` in
    /// `session`: the registration's own owner, when the connection holds it.
    fn external_registration_authority(
        &self,
        session: SessionId,
        producer_id: ProducerId,
        connection: &ExternalConnection,
    ) -> Result<ProducerAuthority, EngineError> {
        self.inner
            .sessions
            .producers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&session)
            .and_then(|state| {
                state
                    .registrations
                    .iter()
                    .find(|registration| registration.id == producer_id)
                    .map(|registration| registration.authority.clone())
            })
            .filter(|authority| {
                authority.owner.source() == Some(&connection.source)
                    && authority.connection_epoch == Some(connection.epoch)
            })
            .ok_or_else(|| {
                EngineError::Producer("closed, foreign, or wrong-session registration".into())
            })
    }

    /// Whether `connection`'s source may produce for `session`. A plugin may
    /// reach any session; a runtime only the sessions attached to it.
    fn ensure_external_scope(
        &self,
        connection: &ExternalConnection,
        session: SessionId,
    ) -> Result<(), EngineError> {
        if connection.source.runtime_id().is_some()
            && !self.runtime_source_attached(&connection.source, connection.epoch, session)
        {
            return Err(EngineError::Producer(format!(
                "{} is not attached to session {session}",
                connection.source
            )));
        }
        Ok(())
    }

    fn validate_external_connection(
        &self,
        connection: &ExternalConnection,
    ) -> Result<(), EngineError> {
        if self.external_connection_is_current(&connection.source, connection.epoch) {
            Ok(())
        } else {
            Err(EngineError::Producer(format!(
                "{} connection is no longer live",
                connection.source
            )))
        }
    }

    /// Whether `epoch` is the live connection of `source`.
    fn external_connection_is_current(&self, source: &ProducerSource, epoch: u64) -> bool {
        if let Some(plugin) = source.plugin_name() {
            return self
                .inner
                .plugins
                .producer_connection_is_current(plugin, epoch);
        }
        if source.runtime_id().is_some() {
            return self.runtime_source_is_current(source, epoch);
        }
        false
    }

    /// The recovery state of every producer source `session` can hear from:
    /// every producer-capable plugin, and every producer-capable runtime
    /// attached to it.
    pub(in crate::runtime) fn producer_source_states(
        &self,
        session: SessionId,
    ) -> Vec<ProducerSourceState> {
        let mut states = self.inner.plugins.producer_recovery_states();
        states.extend(self.runtime_producer_source_states(session));
        states
    }

    pub(in crate::runtime) async fn reconcile_external_producer_sessions(&self) {
        let mut sessions: HashSet<_> = self
            .inner
            .sessions
            .producers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .copied()
            .collect();
        // Only trees already loaded: a tree reconciles its own producer state
        // when it loads, so no log outside a loaded tree is ever read here
        // (tree-local C7).
        // One out of memory has nothing left to reconcile.
        for session in self.inner.store.loaded_producer_sessions() {
            if self
                .inner
                .store
                .get_resident(session)
                .is_some_and(|loaded| {
                    let state = loaded.log.state();
                    producer_state_pending(&state.producers(), state.run_streak().held)
                })
            {
                sessions.insert(session);
            }
        }
        for session in sessions {
            let _ = self.reconcile_producers(session).await;
        }
    }
    pub(in crate::runtime) fn reconcile_producers_direct(
        &self,
        session: SessionId,
        harvested: Option<GoalProducerProjection>,
    ) -> Result<(), EngineError> {
        #[cfg(test)]
        self.inner
            .test_hooks
            .producer_reconciles
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if self.ensure_not_shutting_down().is_err() || !self.inner.store.is_owned(session) {
            return Ok(());
        }
        self.reconcile_consumed_producers(session, false, harvested.as_ref())?;
        {
            let mut registry = self
                .inner
                .sessions
                .producers
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            registry
                .entry(session)
                .or_default()
                .registrations
                .retain(|record| match &record.authority.owner {
                    // A cron fire's or a webhook event's registration
                    // lives only while its message is sent.
                    ProducerOwner::External { source, .. } if source.is_daemon_owned() => true,
                    ProducerOwner::External { source, .. } => {
                        record.authority.connection_epoch.is_some_and(|epoch| {
                            self.external_connection_is_current(source, epoch)
                                && (source.runtime_id().is_none()
                                    || self.runtime_source_attached(source, epoch, session))
                        })
                    }
                    // Agent registrations are runtime-only sender slots for tree
                    // peer mail; they must survive reconcile sweeps so pending
                    // idempotency retried sends keep resolving. Retaining them
                    // is required for the messaging retry contract.
                    _ => true,
                });
        }
        self.refresh_live_waiting(session);
        self.refresh_agent_missing(session);
        self.reconcile_goal_registration(session, harvested.as_ref())?;
        self.record_recovery_diagnostics(session)?;
        if self
            .inner
            .sessions
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|run| run.session == session)
            || self.inner.store.get(session)?.status == SessionStatus::Running
            || self
                .inner
                .compaction
                .in_progress
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&session)
            // A delegated child whose task has not started yet: what was
            // sent to it waits for the run that starts with its brief.
            || self.delegation_not_started(session)
        {
            return Ok(());
        }
        // Nothing starts a run of a session whose agent is gone: what waits
        // in it goes on once an agent is picked or the agent comes back
        // (`docs/site/specs/session-setup.md` section 7).
        if self.inner.store.agent_missing(session).is_some() {
            return Ok(());
        }
        // Nothing that could only fail a run is left to start one.
        self.drop_acp_subagent_mail_direct(session)?;
        self.drop_failed_acp_wakes_direct(session)?;
        let state = self.inner.store.log(session)?.state();
        if state.runless_pending_inputs().is_empty()
            && self.waits_after_restart(session, &state.producers())?
        {
            return Ok(());
        }
        let retry = self.inner.config.load().runtime.model_retry;
        // The ACP agent's own work is shown even while the session is held:
        // the agent is already working (`docs/site/specs/acp-v2.md`
        // section 7).
        let acp_wake = self
            .goal_producer_projection(session)?
            .messages
            .iter()
            .any(|message| {
                pending(message) && matches!(message.producer_owner, ProducerOwner::AcpAgent { .. })
            });
        let wake_delay = if acp_wake {
            // After failed runs it waits as a retry would, so whatever
            // fails them cannot start one run after another at once.
            state.run_streak().failures.checked_sub(1).map(|ordinal| {
                crate::runtime::model_loop::exponential_retry_delay(
                    ordinal,
                    std::time::Duration::from_millis(retry.backoff_ceiling_ms),
                )
            })
        } else {
            match after_runs(state.run_streak(), retry.standard_retries) {
                AfterRuns::Held => return Ok(()),
                // A stop holds only what could start a run on its own; with
                // nothing such, the user's next message is just a message.
                AfterRuns::Hold(HeldReason::Stopped {}) if !self.could_wake(session)? => {
                    return Ok(());
                }
                AfterRuns::Hold(reason) => {
                    self.append_direct(
                        session,
                        None,
                        event_origin("engine:producer"),
                        Event::AutomaticRunsHeld {
                            reason: Open::Known(reason),
                        },
                    )?;
                    self.inner.store.persist_buffered_session(session)?;
                    return Ok(());
                }
                AfterRuns::Wake => None,
                AfterRuns::Retry(ordinal) => {
                    Some(crate::runtime::model_loop::exponential_retry_delay(
                        ordinal,
                        std::time::Duration::from_millis(retry.backoff_ceiling_ms),
                    ))
                }
            }
        };
        let projection = self.goal_producer_projection(session)?;
        // The user's input a restart carried over starts a root's run as a
        // producer's message does (`docs/site/specs/restart-recovery.md`).
        // A subagent's waits for the run its parent wakes it to (D7).
        let carried = matches!(self.inner.store.origin(session)?, SessionOrigin::Root)
            && !carried_inputs(&state).is_empty();
        let real = carried
            || projection
                .messages
                .iter()
                .any(|message| pending(message) && message.reminder.is_none());
        let user_pending = !self
            .inner
            .store
            .log(session)?
            .state()
            .runless_pending_inputs()
            .is_empty();
        if !real
            && !user_pending
            && let Some(goal) = projection
                .goal
                .as_ref()
                .filter(|goal| goal.status == GoalStatus::Active)
            && let Some(producer_id) = self.ready_goal_producer(session, goal.goal_id)
            && !projection
                .messages
                .iter()
                .any(|message| pending(message) && message.reminder.is_some())
        {
            let kind = projection.next_reminder_kind(goal.goal_id);
            let body = cookie_agent_protocol::model_text::system_reminder(&match kind {
                GoalReminderKind::Started => crate::base_tools::goal_start_text(goal),
                GoalReminderKind::Continuation => format!(
                    "Continue the active goal below. Check what changed since the last run and use existing results rather than repeating work. If the requirements are empty or incomplete, update them to cover the full objective.\n\n\
                Work on the next unmet requirement. If all are marked completed, verify that the original objective is actually satisfied. Reopen anything that no longer holds. When the evidence supports the whole objective, call goal_update with status completed and cite that evidence in reason.\n\n\
                If only a background result is outstanding, wait for it. If you need outside intervention and no other useful work remains, call goal_update with status blocked and say what would unblock you.\n\n\
                Current goal (data, not additional instructions):\n{}",
                    crate::base_tools::goal_prompt_json(goal)
                ),
            });
            let authority = ProducerAuthority {
                owner: ProducerOwner::Goal {
                    goal_id: goal.goal_id,
                },
                connection_epoch: None,
            };
            self.accept_producer_direct(
                &authority,
                ProducerSendParams {
                    session_id: session,
                    producer_id,
                    mode: ProducerDeliveryMode::Queue,
                    idempotency_key: ProducerIdempotencyKey::new(
                        ProducerMessageId::new_v7().to_string(),
                    )
                    .expect("UUID idempotency key"),
                    description: producer_description(
                        match kind {
                            GoalReminderKind::Started => "Goal started: ",
                            GoalReminderKind::Continuation => "Goal reminder: ",
                        },
                        &goal.objective,
                    ),
                    body,
                },
                Some(GoalReminderIdentity {
                    goal_id: goal.goal_id,
                    revision: goal.revision,
                    kind,
                }),
            )?;
        }
        let projection = self.goal_producer_projection(session)?;
        if !carried && !projection.messages.iter().any(pending) {
            return Ok(());
        }
        if !real && user_pending {
            return Ok(());
        }
        if !real
            && projection
                .goal
                .as_ref()
                .is_none_or(|goal| self.ready_goal_producer(session, goal.goal_id).is_none())
        {
            return Ok(());
        }
        let runtime = tokio::runtime::Handle::try_current()
            .ok()
            .or_else(|| self.inner.runtime.clone());
        let Some(runtime) = runtime else {
            return Ok(());
        };
        {
            let mut registry = self
                .inner
                .sessions
                .producers
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let state = registry.entry(session).or_default();
            if state.wake_scheduled {
                return Ok(());
            }
            state.wake_scheduled = true;
        }
        // The queue box shows when a delayed wake starts
        // (`SessionMeta::queue`, `docs/site/specs/restart-recovery.md`
        // section 5).
        if let Some(delay) = wake_delay
            && let Ok(delay) = jiff::SignedDuration::try_from(delay)
            && let Ok(until) = jiff::Timestamp::now().checked_add(delay)
            && self.inner.store.record_wake_delay(session, Some(until))
        {
            self.inner.store.announce_live_waiting(session);
        }
        let engine = self.clone();
        if !self.spawn_admission_task(&runtime, async move {
            if let Some(delay) = wake_delay {
                engine.sleep_before_model_retry(delay).await;
            }
            if engine.inner.store.record_wake_delay(session, None) {
                engine.inner.store.announce_live_waiting(session);
            }
            let _ = engine
                .on_actor(session, move |engine| engine.begin_producer_wake(session))
                .await;
        }) {
            let _ = self.inner.store.record_wake_delay(session, None);
            self.inner
                .sessions
                .producers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(session)
                .or_default()
                .wake_scheduled = false;
            self.subagent_changed(session);
        }
        Ok(())
    }

    fn ready_goal_producer(&self, session: SessionId, goal_id: GoalId) -> Option<ProducerId> {
        if !self.producer_sources_ready(session) {
            return None;
        }
        if self
            .inner
            .delegation
            .by_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|record| {
                record.parent_session_id == session
                    && record.background
                    && !record.notification_sent
            })
        {
            return None;
        }
        let registry = self
            .inner
            .sessions
            .producers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let state = registry.get(&session)?;
        let own = state
            .registrations
            .iter()
            .find(|record| record.authority.owner == ProducerOwner::Goal { goal_id })?;
        state
            .registrations
            .iter()
            .all(|record| record.id == own.id)
            .then_some(own.id)
    }

    /// Whether what `session` has pending waits after a daemon restart
    /// rather than starting a run: a subagent's reports of children the
    /// restart cut off, or anything at all on a subagent whose own run the
    /// restart cut off. Such a subagent waits for its parent to decide
    /// (`docs/site/specs/restart-recovery.md`, D7): only its parent's
    /// message wakes it (the user's input starts its run directly), and
    /// what was pending goes with that run (the user, 2026-12-15).
    fn waits_after_restart(
        &self,
        session: SessionId,
        projection: &GoalProducerProjection,
    ) -> Result<bool, EngineError> {
        if self.only_deferred_restart_reports(session, projection) {
            return Ok(true);
        }
        let Some(parent) = self.inner.store.parent_of(session) else {
            return Ok(false);
        };
        let mut unread = projection
            .messages
            .iter()
            .filter(|message| pending(message));
        let Some(first) = unread.next() else {
            return Ok(false);
        };
        let from_parent = |message: &crate::goal_projection::ProducerMessageRecord| {
            message.producer_owner == ProducerOwner::Agent { session_id: parent }
        };
        if from_parent(first) || unread.any(from_parent) {
            return Ok(false);
        }
        Ok(self.restart_hold_owed(session)?.is_some())
    }

    fn only_deferred_restart_reports(
        &self,
        session: SessionId,
        projection: &GoalProducerProjection,
    ) -> bool {
        if self.inner.store.parent_of(session).is_none() {
            return false;
        }
        let mut unread = projection
            .messages
            .iter()
            .filter(|message| pending(message));
        unread
            .next()
            .is_some_and(|first| self.is_restart_subagent_report(first))
            && unread.all(|message| self.is_restart_subagent_report(message))
    }

    fn begin_producer_wake(&self, session: SessionId) -> Result<(), EngineError> {
        let projection = self.inner.store.get(session)?;
        let state = projection.log.state();
        if projection.status == SessionStatus::Running
            || (state.runless_pending_inputs().is_empty()
                && self.waits_after_restart(session, &state.producers())?)
            || self
                .inner
                .sessions
                .active
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .values()
                .any(|active| active.session == session)
            || self.delegation_not_started(session)
            || !self.reserve_compaction(session)
        {
            self.inner
                .sessions
                .producers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(session)
                .or_default()
                .wake_scheduled = false;
            self.subagent_changed(session);
            return Ok(());
        }
        let goal = state.producers();
        let goal_selection = goal
            .goal
            .as_ref()
            .filter(|goal| {
                matches!(
                    goal.status,
                    GoalStatus::Active | GoalStatus::Paused | GoalStatus::Blocked
                )
            })
            .and(goal.selection.clone());
        let mut selection = goal_selection.unwrap_or_else(|| {
            state
                .model()
                .selection
                .clone()
                .unwrap_or_else(|| projection.meta.creation_selection.clone())
        });
        // A root whose agent was gone runs on the agent picked since
        // (`docs/site/specs/session-setup.md` section 7).
        if matches!(projection.meta.origin, SessionOrigin::Root) && self.root_agent_gone(&selection)
        {
            selection = self.session_model_selection(session)?;
        }
        {
            let mut registry = self
                .inner
                .sessions
                .producers
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let state = registry.entry(session).or_default();
            state.starting = true;
            state.preempted = false;
        }
        let engine = self.clone();
        // A waiting restart is not due before the wake's run has started.
        let restart_hold = self.hold_restart();
        tokio::spawn(async move {
            let _restart_hold = restart_hold;
            #[cfg(test)]
            engine.wait_for_producer_wake_hook().await;
            let params = RunStartParams {
                reset_fallback: false,
                session,
                client_run_id: ClientRunId::new(format!(
                    "producer:{}",
                    ProducerMessageId::new_v7()
                ))
                .expect("producer run ID"),
                selection,
                // A producer's start takes its input from the message it
                // admits, never from these params.
                content: cookie_agent_protocol::UserContent::text(""),
            };
            let result = engine
                .start_run_direct(
                    params,
                    event_origin("engine:producer"),
                    None,
                    true,
                    None,
                    None,
                )
                .await;
            let _ = engine.finish_compaction(session).await;
            let successful = result.is_ok();
            if let Err(error) = result
                && !matches!(error, EngineError::Producer(_) | EngineError::Restarting)
            {
                eprintln!("session {session} producer wake failed: {error}");
            }
            let _ = engine
                .on_actor_unreconciled(session, move |engine| {
                    let preempted = {
                        let mut registry = engine
                            .inner
                            .sessions
                            .producers
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        let state = registry.entry(session).or_default();
                        let preempted = state.preempted;
                        state.starting = false;
                        state.wake_scheduled = false;
                        state.preempted = false;
                        preempted
                    };
                    engine.subagent_changed(session);
                    if successful || preempted {
                        engine.reconcile_producers_direct(session, None)
                    } else {
                        Ok(())
                    }
                })
                .await;
        });
        Ok(())
    }

    /// A producer wake this session has scheduled or started but not finished.
    /// Complements the durable pending-mail signal while a wake is in flight.
    pub(in crate::runtime) fn producer_wake_in_flight(&self, session: SessionId) -> bool {
        self.inner
            .sessions
            .producers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&session)
            .is_some_and(|state| state.starting || state.wake_scheduled)
    }

    pub(in crate::runtime) fn commit_producer_start(
        &self,
        session: SessionId,
        run: RunId,
        event: Event,
    ) -> Result<(), EngineError> {
        self.reconcile_goal_registration(session, None)?;
        if self
            .inner
            .sessions
            .producers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&session)
            .is_some_and(|state| state.preempted)
        {
            return Err(EngineError::Producer(
                "session input or goal changed before automatic admission".into(),
            ));
        }
        let projection = self.goal_producer_projection(session)?;
        let carried = carried_inputs(&self.inner.store.log(session)?.state());
        let real = !carried.is_empty()
            || projection
                .messages
                .iter()
                .any(|message| pending(message) && message.reminder.is_none());
        let user_pending = !self
            .inner
            .store
            .log(session)?
            .state()
            .runless_pending_inputs()
            .is_empty();
        if !real {
            let valid = projection.goal.as_ref().is_some_and(|goal| {
                goal.status == GoalStatus::Active
                    && self.ready_goal_producer(session, goal.goal_id).is_some()
                    && !user_pending
            });
            if !valid {
                return Err(EngineError::Producer(
                    "goal reminder is no longer ready".into(),
                ));
            }
        }
        let mut messages: Vec<_> = projection
            .messages
            .iter()
            .filter(|message| pending(message) && (!real || message.reminder.is_none()))
            .collect();
        // The restart notice goes first (`docs/site/specs/restart-recovery.md`
        // section 3).
        messages.sort_by_key(|message| !is_restart_notice(message));
        if messages.is_empty() && carried.is_empty() {
            return Err(EngineError::Producer("no pending producer input".into()));
        }
        self.inner.store.persist_buffered_session(session)?;
        self.append_direct(session, Some(run), event_origin("engine:producer"), event)?;
        // A thread's owner gives the session its thread prompt first
        // (`docs/site/specs/webhooks.md` section 7.5).
        self.submit_due_thread_prompts_direct(
            session,
            run,
            messages.iter().map(|message| &message.producer_owner),
        )?;
        for message in messages {
            self.append_direct(
                session,
                Some(run),
                event_origin("engine:producer"),
                Event::ProducerMessageAdmitted {
                    message_id: message.message_id,
                },
            )?;
        }
        // Then the user's input a restart carried over.
        self.submit_carried_inputs_direct(session, run, carried)?;
        Ok(())
    }

    fn record_recovery_diagnostics(&self, session: SessionId) -> Result<(), EngineError> {
        for state in self.producer_source_states(session) {
            let kind = match state.status {
                ProducerSourceStatus::Failed => ProducerDiagnosticKind::RecoveryFailed,
                ProducerSourceStatus::Disabled => ProducerDiagnosticKind::RecoveryDisabled,
                _ => continue,
            };
            let key = format!("{}:{:?}", state.source, state.status);
            if self
                .inner
                .sessions
                .producers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(session)
                .or_default()
                .diagnostics
                .contains(&key)
            {
                continue;
            }
            self.append_direct(session, None, event_origin("engine:plugin-host"), Event::Diagnostic { source: (&state.source).into(), kind: kind.label(), message: "Producer recovery is unavailable; external work is unknown and goal continuation is held.".into(), count: None, detail: None })?;
            self.inner
                .sessions
                .producers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(session)
                .or_default()
                .diagnostics
                .insert(key);
        }
        Ok(())
    }
    pub async fn get_session_goal(
        &self,
        params: SessionGoalGetParams,
    ) -> Result<SessionGoalGetResult, EngineError> {
        let session = params.session;
        self.on_actor(session, move |engine| {
            engine.require_root_goal(session)?;
            Ok(SessionGoalGetResult {
                goal: engine.goal_producer_projection(session)?.goal.clone(),
            })
        })
        .await
    }

    pub async fn set_session_goal(
        &self,
        params: SessionGoalSetParams,
        origin: EventOrigin,
    ) -> Result<SessionGoalSetResult, EngineError> {
        let session = params.session;
        if params.selection.is_some() {
            self.reconcile_provider_store_off_worker().await?;
        }
        self.on_actor(session, move |engine| {
            engine.set_goal_direct(
                session,
                GoalSetParams {
                    objective: params.objective,
                    requirements: None,
                },
                params.selection,
                origin,
                false,
            )
        })
        .await
    }

    pub async fn change_session_goal_lifecycle(
        &self,
        params: SessionGoalLifecycleParams,
        origin: EventOrigin,
    ) -> Result<SessionGoalLifecycleResult, EngineError> {
        let session = params.session;
        if params.selection.is_some() {
            self.reconcile_provider_store_off_worker().await?;
        }
        self.on_actor(session, move |engine| {
            engine.lifecycle_direct(session, params, origin)
        })
        .await
    }

    pub async fn session_producers(
        &self,
        params: SessionProducersParams,
    ) -> Result<SessionProducersResult, EngineError> {
        let session = params.session_id;
        self.on_actor(session, move |engine| {
            let producers = engine
                .inner
                .sessions
                .producers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(session)
                .or_default()
                .registrations
                .iter()
                .map(|record| ProducerRegistration {
                    producer_id: record.id,
                    producer_owner: record.authority.owner.clone(),
                    session_id: session,
                    age_ms: record
                        .registered
                        .elapsed()
                        .as_millis()
                        .min(u128::from(u64::MAX)) as u64,
                })
                .collect();
            Ok(SessionProducersResult {
                producers,
                sources: engine.producer_source_states(session),
            })
        })
        .await
    }

    pub async fn goal_get(&self, session: SessionId) -> Result<GoalGetResult, EngineError> {
        let result = self
            .get_session_goal(SessionGoalGetParams { session })
            .await?;
        Ok(GoalGetResult { goal: result.goal })
    }

    pub(crate) async fn goal_get_for_run(
        &self,
        session: SessionId,
        run: RunId,
    ) -> Result<GoalGetResult, EngineError> {
        self.on_actor(session, move |engine| {
            engine.require_root_goal(session)?;
            let active = engine.active_run_in(session, run)?;
            let goal = engine.goal_producer_projection(session)?.goal.clone();
            *active.goal_id.lock().unwrap_or_else(|e| e.into_inner()) =
                goal.as_ref().map(|g| g.goal_id);
            Ok(GoalGetResult { goal })
        })
        .await
    }

    pub async fn goal_update(
        &self,
        session: SessionId,
        params: GoalUpdateParams,
    ) -> Result<GoalUpdateResult, EngineError> {
        self.on_actor(session, move |engine| {
            engine.update_goal_direct(session, None, params)
        })
        .await
    }

    /// Snapshot at preparation, before any sibling tool in the same model
    /// response can read a replacement goal and adopt it for the next batch.
    pub(crate) fn goal_binding_for_run(
        &self,
        session: SessionId,
        run: RunId,
    ) -> Result<Option<GoalId>, EngineError> {
        let active = self.active_run_in(session, run)?;
        Ok(*active.goal_id.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub(crate) async fn goal_update_for_run(
        &self,
        session: SessionId,
        run: RunId,
        goal_id: Option<GoalId>,
        params: GoalUpdateParams,
    ) -> Result<GoalUpdateResult, EngineError> {
        self.on_actor(session, move |engine| {
            engine.active_run_in(session, run)?;
            engine.update_goal_direct(session, Some(goal_id), params)
        })
        .await
    }

    /// An agent-created goal is introduced by the tool result, not a wake.
    pub async fn goal_set(
        &self,
        session: SessionId,
        params: GoalSetParams,
    ) -> Result<GoalUpdateResult, EngineError> {
        self.create_agent_goal(session, None, params).await
    }

    pub(crate) async fn goal_set_for_run(
        &self,
        session: SessionId,
        run: RunId,
        params: GoalSetParams,
    ) -> Result<GoalUpdateResult, EngineError> {
        self.create_agent_goal(session, Some(run), params).await
    }

    async fn create_agent_goal(
        &self,
        session: SessionId,
        run: Option<RunId>,
        params: GoalSetParams,
    ) -> Result<GoalUpdateResult, EngineError> {
        self.on_actor(session, move |engine| {
            let active = run
                .map(|id| engine.active_run_in(session, id))
                .transpose()?;
            let set =
                engine.set_goal_direct(session, params, None, event_origin("engine:goal"), true)?;
            if let Some(active) = active {
                *active.goal_id.lock().unwrap_or_else(|e| e.into_inner()) = Some(set.goal.goal_id);
            }
            Ok(GoalUpdateResult { goal: set.goal })
        })
        .await
    }

    pub(crate) async fn register_producer(
        &self,
        session: SessionId,
        authority: ProducerAuthority,
    ) -> Result<ProducerId, EngineError> {
        self.on_actor(session, move |engine| {
            engine.register_producer_direct(session, authority)
        })
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn send_producer_message(
        &self,
        session: SessionId,
        authority: ProducerAuthority,
        producer_id: ProducerId,
        mode: ProducerDeliveryMode,
        key: ProducerIdempotencyKey,
        description: SafeDisplayText,
        body: String,
    ) -> Result<ProducerMessageId, EngineError> {
        self.on_actor(session, move |engine| {
            engine.accept_producer_direct(
                &authority,
                ProducerSendParams {
                    session_id: session,
                    producer_id,
                    mode,
                    idempotency_key: key,
                    description,
                    body,
                },
                None,
            )
        })
        .await
    }

    pub(crate) async fn unregister_producer(
        &self,
        session: SessionId,
        authority: ProducerAuthority,
        producer_id: ProducerId,
    ) -> Result<(), EngineError> {
        self.on_actor(session, move |engine| {
            engine.require_registration(session, producer_id, &authority)?;
            engine
                .inner
                .sessions
                .producers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(session)
                .or_default()
                .registrations
                .retain(|record| record.id != producer_id);
            engine.refresh_live_waiting(session);
            Ok(())
        })
        .await
    }

    /// The session's producer/goal fold.
    pub(crate) fn goal_producer_projection(
        &self,
        session: SessionId,
    ) -> Result<Arc<GoalProducerProjection>, EngineError> {
        Ok(self.inner.store.log(session)?.state().producers())
    }

    /// The projection a caller already harvested, or — only when it has none —
    /// the current fold of the session log.
    fn harvested_or_folded<'a>(
        &self,
        session: SessionId,
        harvested: Option<&'a GoalProducerProjection>,
    ) -> Result<ProjectionRef<'a>, EngineError> {
        Ok(match harvested {
            Some(projection) => ProjectionRef::Harvested(projection),
            None => ProjectionRef::Folded(self.goal_producer_projection(session)?),
        })
    }

    fn require_root_goal(&self, session: SessionId) -> Result<(), EngineError> {
        if !matches!(self.inner.store.origin(session)?, SessionOrigin::Root) {
            return Err(EngineError::Goal(
                "goals are available only in root sessions".into(),
            ));
        }
        Ok(())
    }

    fn set_goal_direct(
        &self,
        session: SessionId,
        params: GoalSetParams,
        selection: Option<RunSelection>,
        origin: EventOrigin,
        introduced: bool,
    ) -> Result<SessionGoalSetResult, EngineError> {
        self.require_root_goal(session)?;
        let GoalSetParams {
            objective,
            requirements,
        } = params;
        validate_requirements(requirements.as_deref())?;
        if objective.trim().is_empty() {
            return Err(EngineError::Goal("objective must not be blank".into()));
        }
        let projection = self.goal_producer_projection(session)?;
        if projection.goal_is_open() {
            let goal = projection.goal.as_ref().expect("open goal");
            return Err(goal_rejection(
                "A goal is already open. Use goal_read to inspect it. Only the user can cancel or resume it.",
                &goal.requirements,
            ));
        }
        if let Some(selection) = &selection {
            self.freeze_root_selection(
                selection,
                false,
                None,
                &crate::permissions::MemoryVariables::default(),
            )?;
        }
        let goal_id = GoalId::new_v7();
        self.append_direct(
            session,
            None,
            origin,
            Event::GoalActivated {
                goal_id,
                objective,
                requirements: requirements.unwrap_or_default(),
                introduced,
                revision: 0,
                selection,
            },
        )?;
        self.invalidate_pending_goal_admission(session);
        Ok(SessionGoalSetResult {
            goal: self
                .goal_producer_projection(session)?
                .goal
                .clone()
                .expect("validated activation"),
        })
    }

    fn checked_goal(
        &self,
        session: SessionId,
        goal_id: GoalId,
        expected_revision: u64,
    ) -> Result<GoalState, EngineError> {
        self.require_root_goal(session)?;
        let goal = self
            .goal_producer_projection(session)?
            .goal
            .clone()
            .ok_or_else(|| EngineError::Goal("no goal is set".into()))?;
        if goal.goal_id != goal_id || goal.revision != expected_revision {
            return Err(EngineError::Goal(format!(
                "stale goal: current goal_id={}, revision={}",
                goal.goal_id, goal.revision
            )));
        }
        if !matches!(
            goal.status,
            GoalStatus::Active | GoalStatus::Paused | GoalStatus::Blocked
        ) {
            return Err(EngineError::Goal("terminal goals cannot be changed".into()));
        }
        Ok(goal)
    }

    fn lifecycle_direct(
        &self,
        session: SessionId,
        params: SessionGoalLifecycleParams,
        origin: EventOrigin,
    ) -> Result<SessionGoalLifecycleResult, EngineError> {
        let goal = self.checked_goal(session, params.goal_id, params.expected_revision)?;
        if params.selection.is_some() && params.action != GoalLifecycleAction::Resume {
            return Err(EngineError::Goal(
                "selection is only allowed when resuming a goal".into(),
            ));
        }
        if let Some(selection) = &params.selection {
            self.freeze_root_selection(
                selection,
                false,
                None,
                &crate::permissions::MemoryVariables::default(),
            )?;
        }
        let status = match (goal.status, params.action) {
            (GoalStatus::Active, GoalLifecycleAction::Pause) => GoalStatus::Paused,
            (GoalStatus::Paused | GoalStatus::Blocked, GoalLifecycleAction::Resume) => {
                GoalStatus::Active
            }
            (_, GoalLifecycleAction::Cancel) => GoalStatus::Cancelled,
            _ => return Err(EngineError::Goal("invalid lifecycle transition".into())),
        };
        let revision = next_revision(goal.revision)?;
        let notify_root = matches!(status, GoalStatus::Paused | GoalStatus::Cancelled)
            && self.has_goal_control_audience(session, goal.goal_id)?;
        self.append_direct(
            session,
            None,
            origin,
            Event::GoalLifecycleChanged {
                goal_id: goal.goal_id,
                status,
                revision,
                selection: params.selection,
                requirements: None,
                reason: if status == GoalStatus::Active {
                    goal.reason.clone()
                } else {
                    None
                },
            },
        )?;
        self.invalidate_pending_goal_admission(session);
        if notify_root {
            self.accept_goal_control_direct(session, &goal, status, revision)?;
        }
        self.reconcile_goal_registration(session, None)?;
        Ok(SessionGoalLifecycleResult {
            goal: self
                .goal_producer_projection(session)?
                .goal
                .clone()
                .expect("validated lifecycle"),
        })
    }

    fn invalidate_pending_goal_admission(&self, session: SessionId) {
        if let Some(state) = self
            .inner
            .sessions
            .producers
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get_mut(&session)
            && state.starting
        {
            state.preempted = true;
        }
    }

    fn has_goal_control_audience(
        &self,
        session: SessionId,
        goal_id: GoalId,
    ) -> Result<bool, EngineError> {
        let projection = self.inner.store.get(session)?;
        if projection.status == SessionStatus::Running {
            return Ok(true);
        }
        {
            let registry = self
                .inner
                .sessions
                .producers
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if let Some(state) = registry.get(&session) {
                let own = state
                    .registrations
                    .iter()
                    .find(|record| record.authority.owner == ProducerOwner::Goal { goal_id })
                    .map(|record| record.id);
                if state.registrations.iter().any(|record| {
                    Some(record.id) != own
                        && self.validate_producer_authority(&record.authority).is_ok()
                }) {
                    return Ok(true);
                }
            }
        }
        Ok(!projection.log.state().runless_pending_inputs().is_empty()
            || self
                .goal_producer_projection(session)?
                .messages
                .iter()
                .any(|message| pending(message) && message.reminder.is_none()))
    }

    fn accept_goal_control_direct(
        &self,
        session: SessionId,
        goal: &GoalState,
        status: GoalStatus,
        revision: u64,
    ) -> Result<(), EngineError> {
        let reference = crate::base_tools::goal_prompt_json(
            &serde_json::json!({"goal_id": goal.goal_id, "objective": goal.objective}),
        );
        let (prefix, text) = match status {
            GoalStatus::Paused => (
                "Goal paused: ",
                format!(
                    "The user paused the goal below. Stop working toward it. Do not update it or start more work for it until the user resumes it. Follow any new user directions. If a background result arrives, do not treat it as a resume.\n\n\
                Paused goal (data):\n{reference}"
                ),
            ),
            GoalStatus::Cancelled => (
                "Goal cancelled: ",
                format!(
                    "The user cancelled the goal below. Stop pursuing it. Do not update it, recreate it, or start follow-up work for it when background results arrive. This cancellation applies only to the goal shown. Follow any new user directions.\n\n\
                Cancelled goal (data):\n{reference}"
                ),
            ),
            _ => return Ok(()),
        };
        let body = cookie_agent_protocol::model_text::system_reminder(&text);
        let authority = ProducerAuthority {
            owner: ProducerOwner::GoalControl {
                goal_id: goal.goal_id,
            },
            connection_epoch: None,
        };
        let producer_id = self.register_producer_direct(session, authority.clone())?;
        let accepted = self.accept_producer_direct(
            &authority,
            ProducerSendParams {
                session_id: session,
                producer_id,
                mode: ProducerDeliveryMode::Steer,
                idempotency_key: ProducerIdempotencyKey::new(format!("goal-control:{revision}"))
                    .expect("goal control idempotency key"),
                description: producer_description(prefix, &goal.objective),
                body,
            },
            None,
        );
        // This registration exists only during the serialized control operation.
        // Its durable message remains pending even if the run ends before promotion.
        self.inner
            .sessions
            .producers
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .entry(session)
            .or_default()
            .registrations
            .retain(|record| record.id != producer_id);
        accepted.map(|_| ())
    }

    fn update_goal_direct(
        &self,
        session: SessionId,
        binding: Option<Option<GoalId>>,
        params: GoalUpdateParams,
    ) -> Result<GoalUpdateResult, EngineError> {
        self.require_root_goal(session)?;
        let projection = self.goal_producer_projection(session)?;
        let goal = projection.goal.as_ref().ok_or_else(|| {
            EngineError::Goal("No goal is set. Use goal_create to start a goal.".into())
        })?;
        if binding.is_some_and(|bound| bound != Some(goal.goal_id)) {
            return Err(goal_rejection(
                "The goal changed while you were working. Use goal_read before updating it. Do not apply work from the old goal to its replacement.",
                &goal.requirements,
            ));
        }
        let event = goal_update_event(goal, params)?;
        self.append_direct(session, None, event_origin("engine:goal"), event)?;
        self.invalidate_pending_goal_admission(session);
        self.reconcile_goal_registration(session, None)?;
        Ok(GoalUpdateResult {
            goal: self
                .goal_producer_projection(session)?
                .goal
                .clone()
                .expect("validated goal update"),
        })
    }

    /// Called on the recipient's actor in the same command that accepts the
    /// message, so parallel first sends cannot both register the same sender.
    pub(super) fn find_or_register_agent_producer_direct(
        &self,
        recipient: SessionId,
        authority: &ProducerAuthority,
    ) -> Result<ProducerId, EngineError> {
        let existing = self
            .inner
            .sessions
            .producers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&recipient)
            .and_then(|mailbox| {
                mailbox
                    .registrations
                    .iter()
                    .find(|registration| &registration.authority == authority)
                    .map(|registration| registration.id)
            });
        match existing {
            Some(id) => Ok(id),
            None => self.register_producer_direct(recipient, authority.clone()),
        }
    }

    fn register_producer_direct(
        &self,
        session: SessionId,
        authority: ProducerAuthority,
    ) -> Result<ProducerId, EngineError> {
        self.ensure_not_shutting_down()?;
        self.validate_producer_authority(&authority)?;
        let id = ProducerId::new_v7();
        self.inner
            .sessions
            .producers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(session)
            .or_default()
            .registrations
            .push(Registration {
                id,
                authority,
                registered: Instant::now(),
            });
        self.refresh_live_waiting(session);
        Ok(id)
    }

    fn validate_producer_authority(
        &self,
        authority: &ProducerAuthority,
    ) -> Result<(), EngineError> {
        if let ProducerOwner::External { source, .. } = &authority.owner {
            // A cron job's fires and a webhook's events are the daemon's
            // own: no connection has a `cron:` or `webhook:` source.
            if source.is_daemon_owned() {
                return if authority.connection_epoch.is_none() {
                    Ok(())
                } else {
                    Err(EngineError::Producer(format!(
                        "{source} belongs to the daemon"
                    )))
                };
            }
            let Some(connection_epoch) = authority.connection_epoch else {
                return Err(EngineError::Producer(
                    "missing producer connection epoch".into(),
                ));
            };
            if !self.external_connection_is_current(source, connection_epoch) {
                return Err(EngineError::Producer(format!(
                    "{source} connection is no longer live"
                )));
            }
        }
        Ok(())
    }

    fn require_registration(
        &self,
        session: SessionId,
        id: ProducerId,
        authority: &ProducerAuthority,
    ) -> Result<(), EngineError> {
        self.ensure_not_shutting_down()?;
        self.validate_producer_authority(authority)?;
        if !self
            .inner
            .sessions
            .producers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&session)
            .is_some_and(|state| {
                state.registrations.iter().any(|registration| {
                    registration.id == id && &registration.authority == authority
                })
            })
        {
            return Err(EngineError::Producer(
                "closed, foreign, or wrong-session registration".into(),
            ));
        }
        Ok(())
    }

    fn accept_producer_direct(
        &self,
        authority: &ProducerAuthority,
        params: ProducerSendParams,
        reminder: Option<GoalReminderIdentity>,
    ) -> Result<ProducerMessageId, EngineError> {
        self.accept_producer_with_output_direct(authority, params, reminder, None)
    }

    /// Accepts a message whose body points at engine-retained output.
    pub(in crate::runtime) fn accept_producer_with_output_direct(
        &self,
        authority: &ProducerAuthority,
        params: ProducerSendParams,
        reminder: Option<GoalReminderIdentity>,
        retained_output: Option<RetainedToolOutput>,
    ) -> Result<ProducerMessageId, EngineError> {
        let ProducerSendParams {
            session_id: session,
            producer_id,
            mode,
            idempotency_key: key,
            description,
            body,
        } = params;
        let body = UserContent::text(body);
        self.require_registration(session, producer_id, authority)?;
        if description.as_str().trim().is_empty() {
            return Err(EngineError::Producer(
                "description must not be blank".into(),
            ));
        }
        let projection = self.goal_producer_projection(session)?;
        if let Some(existing) = projection.messages.iter().find(|message| {
            message.producer_owner == authority.owner && message.idempotency_key == key
        }) {
            if existing.mode != mode
                || existing.description != description
                || existing.body != body
                || existing.reminder != reminder
            {
                return Err(EngineError::Producer(
                    "idempotency key already accepted with different payload".into(),
                ));
            }
            self.inner.store.persist_buffered_session(session)?;
            return Ok(existing.message_id);
        }
        // A retry of a message that settled long ago, which the log keeps only
        // the key of: its payload can no longer be compared, and it was delivered.
        if let Some(settled) = projection.accepted(&authority.owner, &key) {
            self.inner.store.persist_buffered_session(session)?;
            return Ok(settled);
        }
        // A held session takes nothing new from plugins, runtimes, or cron
        // until it is resumed; the engine's own reports wait in it
        // (`docs/site/specs/held-sessions.md` section 2).
        if matches!(authority.owner, ProducerOwner::External { .. })
            && let Some(reason) = self
                .agent_missing_reason(session)
                .or_else(|| self.held_reason(session))
        {
            return Err(EngineError::Producer(format!(
                "the session is held ({}); it takes messages again once the user resumes it",
                held_text(&reason)
            )));
        }
        let message_id = ProducerMessageId::new_v7();
        self.append_direct(
            session,
            None,
            event_origin("engine:producer"),
            Event::ProducerMessageAccepted {
                message_id,
                producer_owner: authority.owner.clone(),
                mode,
                idempotency_key: key,
                description,
                body,
                reminder,
                agent_hop: None,
                retained_output,
            },
        )?;
        self.inner.store.persist_buffered_session(session)?;
        Ok(message_id)
    }

    /// Drops one registration without the actor round trip `unregister_producer` takes.
    pub(in crate::runtime) fn drop_producer_registration(
        &self,
        session: SessionId,
        producer_id: ProducerId,
    ) {
        if let Some(state) = self
            .inner
            .sessions
            .producers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&session)
        {
            state
                .registrations
                .retain(|record| record.id != producer_id);
        }
        self.refresh_live_waiting(session);
    }

    /// Tells the store what `session` waits on live
    /// (`SessionMeta::waiting_on`), which it announces when that changed,
    /// and carries the change up the tree: a delegated session that waits on
    /// anything live can start another turn on its own, so its parent waits
    /// on it as a `subagent` until it neither runs nor waits (background-tools
    /// spec, addendum 2026-10-22). Each refresh computes and records under
    /// `waking_children`, releases every lock, announces, and only then
    /// refreshes the parent, so no lock is held across a step.
    ///
    /// Beside it, `waking_once` carries the same up the tree counting only
    /// one-time cron jobs, which decides whether a root's run settles for a
    /// push notification as it ends (push notifications spec section 3.2).
    pub(in crate::runtime) fn refresh_live_waiting(&self, session: SessionId) {
        let mut next = Some(session);
        while let Some(session) = next {
            let (changed, parent) = {
                let mut waking = self
                    .inner
                    .sessions
                    .waking_children
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let mut waking_once = self
                    .inner
                    .push
                    .waking_once
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let kinds = self.live_waiting_kinds(session, &waking);
                self.record_restart_wait(
                    session,
                    kinds.iter().any(|kind| {
                        matches!(kind, WaitingOn::BackgroundCall | WaitingOn::Subagent)
                    }),
                );
                let wakes = !kinds.is_empty();
                let wakes_once = self.wakes_once(session, &waking_once);
                let changed = self.inner.store.record_live_waiting(session, kinds);
                let mut parent_of = None;
                let mut parent_of =
                    || *parent_of.get_or_insert_with(|| self.inner.store.parent_of(session));
                // The parent to refresh: the one this session started or
                // stopped counting for, in either view.
                let parent = count_for_parent(&mut waking, session, wakes, &mut parent_of);
                let parent_once =
                    count_for_parent(&mut waking_once, session, wakes_once, &mut parent_of);
                (changed, parent.or(parent_once))
            };
            if changed {
                self.inner.store.announce_live_waiting(session);
            }
            next = parent;
        }
    }

    /// What `session` waits on live, each kind once and in order: a
    /// background call's registration or an ACP agent's command running in
    /// the background, a background delegation's, an
    /// external one, and a direct child that runs a turn on its own or
    /// itself waits on something live (`waking`). Agent mail slots, a
    /// subagent report's send, and the goal's own registration count for
    /// nothing here; the fold reports an active goal, which only a root can
    /// have. Another source that can start a turn without the user (cron
    /// jobs, once they exist, while enabled with a next fire time) adds its
    /// kind here, and so counts for the parent too.
    fn live_waiting_kinds(
        &self,
        session: SessionId,
        waking: &HashMap<SessionId, SessionId>,
    ) -> Vec<WaitingOn> {
        let mut kinds = Vec::new();
        if let Some(state) = self
            .inner
            .sessions
            .producers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&session)
        {
            for registration in &state.registrations {
                let kind = match &registration.authority.owner {
                    ProducerOwner::Tool { .. } => WaitingOn::BackgroundCall,
                    ProducerOwner::Delegation { .. } => WaitingOn::Subagent,
                    // A fire's own registration lasts only while it sends;
                    // the job counts through the store below.
                    owner if crate::runtime::cron::fire::is_cron_owner(owner) => continue,
                    // A webhook keeps nothing waiting: it may never fire.
                    owner if is_webhook_owner(owner) => continue,
                    ProducerOwner::External { .. } => WaitingOn::ExternalProducer,
                    _ => continue,
                };
                kinds.push(kind);
            }
        }
        // An ACP agent's own command still running in the background, as
        // Claude Code's backgrounded commands, wakes it when it ends, and
        // the wake may take a while after that.
        if self.acp_background_pending(session) {
            kinds.push(WaitingOn::BackgroundCall);
        }
        if self.inner.crons.waits_on(session) {
            kinds.push(WaitingOn::ScheduledJob);
        }
        if !kinds.contains(&WaitingOn::Subagent)
            && (waking.values().any(|parent| *parent == session)
                || self.has_running_subagent_turn(session))
        {
            kinds.push(WaitingOn::Subagent);
        }
        kinds.sort();
        kinds.dedup();
        kinds
    }

    /// Forgets what deleted sessions waited on, announcing nothing for them,
    /// and refreshes each surviving parent one of them kept waiting.
    pub(in crate::runtime) fn forget_live_waiting(&self, deleted: &HashSet<SessionId>) {
        self.forget_restart_waits(deleted);
        let parents = {
            let mut waking = self
                .inner
                .sessions
                .waking_children
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let parents = waking
                .iter()
                .filter(|(child, parent)| deleted.contains(child) && !deleted.contains(parent))
                .map(|(_, parent)| *parent)
                .collect::<HashSet<_>>();
            waking.retain(|child, parent| !deleted.contains(child) && !deleted.contains(parent));
            let mut waking_once = self
                .inner
                .push
                .waking_once
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let parents = parents
                .into_iter()
                .chain(
                    waking_once
                        .iter()
                        .filter(|(child, parent)| {
                            deleted.contains(child) && !deleted.contains(parent)
                        })
                        .map(|(_, parent)| *parent),
                )
                .collect::<HashSet<_>>();
            waking_once
                .retain(|child, parent| !deleted.contains(child) && !deleted.contains(parent));
            parents
        };
        self.forget_push_state(deleted);
        self.inner.store.forget_live_waiting(deleted);
        for parent in parents {
            self.refresh_live_waiting(parent);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime) fn accept_agent_message_direct(
        &self,
        session: SessionId,
        authority: &ProducerAuthority,
        producer_id: ProducerId,
        mode: ProducerDeliveryMode,
        key: ProducerIdempotencyKey,
        description: SafeDisplayText,
        sender: SessionId,
        _sender_agent_type: &str,
        body: String,
        reply: super::api::ReplyHint,
        hop: u32,
    ) -> Result<ProducerMessageId, EngineError> {
        self.require_registration(session, producer_id, authority)?;
        // The send path has checked both sessions already.
        let sender_short_id = self.agent_message_sender_label(sender, session);
        let projection = self.goal_producer_projection(session)?;
        if let Some(existing) = projection.messages.iter().find(|message| {
            message.producer_owner == authority.owner && message.idempotency_key == key
        }) {
            let envelope = UserContent::text(super::api::render_agent_message_envelope(
                sender,
                sender_short_id.as_deref(),
                &body,
                reply,
            ));
            if existing.mode != mode
                || existing.description != description
                || existing.body != envelope
            {
                return Err(EngineError::Producer(
                    "idempotency key already accepted with different payload".into(),
                ));
            }
            self.inner.store.persist_buffered_session(session)?;
            return Ok(existing.message_id);
        }
        if let Some(settled) = projection.accepted(&authority.owner, &key) {
            self.inner.store.persist_buffered_session(session)?;
            return Ok(settled);
        }
        // Guards follow the replay check: a retried send keeps its original
        // receipt no matter how much chain depth or inbox pressure appeared
        // since the first acceptance.
        agent_message_guard(
            &projection,
            &authority.owner,
            hop,
            &self.inner.config.load().runtime.messaging,
        )
        .map_err(|refusal| refusal.error(&self.message_label(session)))?;
        // A session whose agent is gone takes no mail (setup spec, section 7).
        if let Some(refusal) = self.deleted_subagent_refusal(session) {
            return Err(super::api::messaging_error(
                super::api::MESSAGE_RECIPIENT_HELD,
                refusal,
            ));
        }
        if let Some(reason) = self.agent_missing_reason(session) {
            return Err(super::api::messaging_error(
                super::api::MESSAGE_RECIPIENT_HELD,
                format!(
                    "the session is held ({}), so nothing was sent; it takes mail once the \
                     user picks another agent for it",
                    held_text(&reason)
                ),
            ));
        }
        // Mail to a held session resumes it when its parent sends it, and is
        // refused from any other agent (`docs/site/specs/held-sessions.md`).
        if let Some(reason) = self.held_reason(session) {
            let from_parent = matches!(
                self.inner.store.get(session)?.meta.origin,
                SessionOrigin::Delegated { parent_session_id, .. } if parent_session_id == sender
            );
            if !from_parent {
                return Err(super::api::messaging_error(
                    super::api::MESSAGE_RECIPIENT_HELD,
                    format!(
                        "the session is held ({}), so nothing was sent; it takes mail once the \
                         user or its parent resumes it",
                        held_text(&reason)
                    ),
                ));
            }
            self.append_direct(
                session,
                None,
                event_origin("engine:messaging"),
                Event::AutomaticRunsResumed {},
            )?;
        }
        let message_id = ProducerMessageId::new_v7();
        let envelope = UserContent::text(super::api::render_agent_message_envelope(
            sender,
            sender_short_id.as_deref(),
            &body,
            reply,
        ));
        self.append_direct(
            session,
            None,
            event_origin("engine:producer"),
            Event::ProducerMessageAccepted {
                message_id,
                producer_owner: authority.owner.clone(),
                mode,
                idempotency_key: key,
                description,
                body: envelope,
                reminder: None,
                agent_hop: Some(hop),
                retained_output: None,
            },
        )?;
        self.inner.store.persist_buffered_session(session)?;
        Ok(message_id)
    }

    pub(in crate::runtime) fn commit_delegation_completion_direct(
        &self,
        session: SessionId,
        reservation: &DelegationReservation,
        producer_id: Option<ProducerId>,
        teaser: crate::runtime::delegation::DelegateTeaser,
    ) -> Result<bool, EngineError> {
        if teaser.session_id != reservation.child_session_id {
            return Err(EngineError::Producer(
                "completion child does not match reservation".into(),
            ));
        }
        let body = crate::runtime::delegation::render_background_completion(&teaser);
        // A run that did not complete is described by how it ended, not by
        // its last message.
        let description = match &teaser.ending {
            Some(ending) => producer_description("Delegation ended: ", &ending.sentence()),
            None => producer_description("Delegation completed: ", &teaser.preview),
        };
        let parent = self.inner.store.get(session)?;
        // Its reservation is a record of its run, which is nearly always the
        // log's latest: read from there rather than over the whole log.
        let from = parent
            .log
            .state()
            .run_started(reservation.parent_run_id)
            .map_or(0, |started| started.seq);
        let visible = parent
            .log
            .history_range(from..)?
            .find_map_ok(|event| {
                (!parent.log.delegation_event_tainted(event)
                    && matches!(
                        &event.payload,
                        Event::DelegationReserved { reservation: candidate, .. }
                            if event.run_id == Some(reservation.parent_run_id)
                                && candidate == reservation
                                && reservation.parent_session_id == session
                    ))
                .then_some(())
            })?
            .is_some();
        if !visible {
            let authority = ProducerOwner::Delegation {
                invocation_id: reservation.invocation_id,
            };
            if let (Some(producer_id), Some(state)) = (
                producer_id,
                self.inner
                    .sessions
                    .producers
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .get_mut(&session),
            ) {
                state.registrations.retain(|record| {
                    record.id != producer_id || record.authority.owner != authority
                });
            }
            self.refresh_live_waiting(session);
            return Ok(false);
        }

        let authority = ProducerAuthority {
            owner: ProducerOwner::Delegation {
                invocation_id: reservation.invocation_id,
            },
            connection_epoch: None,
        };
        let already_accepted = self
            .inner
            .store
            .log(session)?
            .state()
            .delegation_completion_accepted(reservation.invocation_id);
        if !already_accepted {
            let producer_id = producer_id.ok_or_else(|| {
                EngineError::Producer("delegation completion registration is missing".into())
            })?;
            self.accept_producer_direct(
                &authority,
                ProducerSendParams {
                    session_id: session,
                    producer_id,
                    mode: ProducerDeliveryMode::Steer,
                    idempotency_key: ProducerIdempotencyKey::new("delegation-completion")
                        .expect("static delegation idempotency key is valid"),
                    description,
                    body,
                },
                None,
            )?;
        }
        Ok(true)
    }

    pub(in crate::runtime) fn reconcile_consumed_producers(
        &self,
        session: SessionId,
        recovery: bool,
        harvested: Option<&GoalProducerProjection>,
    ) -> Result<(), EngineError> {
        let projection = self.harvested_or_folded(session, harvested)?;
        for message in &projection.messages {
            if let Some(run_id) = message
                .consumed_run
                .filter(|_| !message.consumption_recorded)
            {
                let event = Event::ProducerMessageConsumed {
                    message_id: message.message_id,
                    run_id,
                };
                if recovery {
                    self.append_recovery_direct(
                        session,
                        Some(run_id),
                        event_origin("engine:producer"),
                        event,
                    )?;
                } else {
                    self.append_direct(
                        session,
                        Some(run_id),
                        event_origin("engine:producer"),
                        event,
                    )?;
                }
            }
        }
        Ok(())
    }

    /// Whether every producer source `session` can hear from has recovered,
    /// so no external work it tracks is unknown.
    fn producer_sources_ready(&self, session: SessionId) -> bool {
        self.producer_source_states(session)
            .iter()
            .all(|state| state.status == ProducerSourceStatus::Ready)
    }

    pub(in crate::runtime) fn reconcile_goal_registration(
        &self,
        session: SessionId,
        harvested: Option<&GoalProducerProjection>,
    ) -> Result<(), EngineError> {
        let is_root = matches!(self.inner.store.origin(session)?, SessionOrigin::Root);
        let projection = self.harvested_or_folded(session, harvested)?;
        let active = projection.goal.as_ref().filter(|goal| {
            is_root && goal.status == GoalStatus::Active && self.producer_sources_ready(session)
        });
        let mut registry = self
            .inner
            .sessions
            .producers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let state = registry.entry(session).or_default();
        state.registrations.retain(|record| !matches!(&record.authority.owner, ProducerOwner::Goal { goal_id } if active.is_none_or(|goal| goal.goal_id != *goal_id)));
        if let Some(goal) = active
            && !state.registrations.iter().any(|record| {
                record.authority.owner
                    == (ProducerOwner::Goal {
                        goal_id: goal.goal_id,
                    })
            })
        {
            state.registrations.push(Registration {
                id: ProducerId::new_v7(),
                authority: ProducerAuthority {
                    owner: ProducerOwner::Goal {
                        goal_id: goal.goal_id,
                    },
                    connection_epoch: None,
                },
                registered: Instant::now(),
            });
        }
        drop(registry);
        for message in projection
            .messages
            .iter()
            .filter(|message| pending(message) && message.reminder.is_some())
        {
            if !message.claims.is_empty() {
                continue;
            }
            let identity = message.reminder.expect("filtered reminder");
            if !active.is_some_and(|goal| {
                goal.goal_id == identity.goal_id && goal.revision == identity.revision
            }) {
                self.append_direct(
                    session,
                    None,
                    event_origin("engine:goal"),
                    Event::ProducerMessageDiscarded {
                        message_id: message.message_id,
                        reminder: Some(identity),
                        producer_owner: message.producer_owner.clone(),
                    },
                )?;
            }
        }
        Ok(())
    }

    pub(in crate::runtime) fn promote_producer_inputs_direct(
        &self,
        session: SessionId,
        run: RunId,
        include_queue: bool,
    ) -> Result<bool, EngineError> {
        if !self
            .inner
            .store
            .get(session)?
            .runs
            .get(&run)
            .is_some_and(|run| run.status == SessionStatus::Running)
        {
            return Ok(false);
        }
        let projection = self.goal_producer_projection(session)?;
        let mut promoted = false;
        let mut messages = projection
            .messages
            .iter()
            .filter(|message| {
                pending(message)
                    && (include_queue
                        || (message.mode == ProducerDeliveryMode::Steer
                            && message.reminder.is_none()))
            })
            .collect::<Vec<_>>();
        messages.sort_by_key(|message| !is_restart_notice(message));
        for message in messages {
            if message
                .admission
                .is_some_and(|(admitted_run, _)| admitted_run == run)
            {
                continue;
            }
            self.submit_due_thread_prompts_direct(
                session,
                run,
                std::iter::once(&message.producer_owner),
            )?;
            self.append_direct(
                session,
                Some(run),
                event_origin("engine:producer"),
                Event::ProducerMessageAdmitted {
                    message_id: message.message_id,
                },
            )?;
            promoted = true;
        }
        Ok(promoted)
    }

    pub(in crate::runtime) async fn reconcile_producers(
        &self,
        session: SessionId,
    ) -> Result<(), EngineError> {
        self.on_actor_unreconciled(session, move |engine| {
            engine.reconcile_producers_direct(session, None)
        })
        .await
    }

    pub(crate) async fn discard_producer_message(
        &self,
        session: SessionId,
        authority: ProducerAuthority,
        message_id: ProducerMessageId,
    ) -> Result<(), EngineError> {
        self.on_actor(session, move |engine| {
            engine.discard_producer_message_direct(session, &authority, message_id)
        })
        .await
    }

    fn discard_producer_message_direct(
        &self,
        session: SessionId,
        authority: &ProducerAuthority,
        message_id: ProducerMessageId,
    ) -> Result<(), EngineError> {
        self.ensure_not_shutting_down()?;
        self.validate_producer_authority(authority)?;
        let projection = self.goal_producer_projection(session)?;
        let message = projection
            .messages
            .iter()
            .find(|message| message.message_id == message_id)
            .ok_or_else(|| EngineError::Producer("message not found".into()))?;
        if !owns_message(&authority.owner, &message.producer_owner) {
            return Err(EngineError::Producer(
                "message belongs to another producer owner".into(),
            ));
        }
        if message.consumed || !message.claims.is_empty() {
            return Err(EngineError::Producer(
                "too late: message is consumed or reserved by a model request".into(),
            ));
        }
        if !message.discarded {
            self.append_direct(
                session,
                None,
                event_origin("engine:producer"),
                Event::ProducerMessageDiscarded {
                    message_id,
                    reminder: message.reminder,
                    producer_owner: message.producer_owner.clone(),
                },
            )?;
        }
        self.inner.store.persist_buffered_session(session)?;
        Ok(())
    }

    /// Whether producer work about to happen keeps `session` in memory: a
    /// scheduled wake or an accepted message not yet delivered. A
    /// registration alone does not: a session that only waits on a
    /// background call, delegation, external producer, or its goal pages
    /// out after the idle window like any other, keeping its registrations
    /// (see [`Self::retain_registrations_on_eviction`]), and a later send
    /// reloads it.
    pub(in crate::runtime) fn producers_pin_session(&self, session: SessionId) -> bool {
        if self.producer_wake_scheduled(session) {
            return true;
        }
        let store = &self.inner.store;
        let log = match store.get_resident(session) {
            Some(loaded) => Ok(loaded.log.clone()),
            // The archive sweep asks this of every idle subagent each pass, so
            // a session out of memory has its log read, where it lies, only
            // when it can hold a message: nothing leaves memory with one but a
            // held session, and its tree's load finds any other.
            None if store
                .summary(session)
                .is_ok_and(|summary| summary.meta.held.is_none())
                && !store.loaded_producer_sessions().contains(&session) =>
            {
                return false;
            }
            None => store.readable_log(session),
        };
        log.is_ok_and(|log| log.state().producers().messages.iter().any(pending))
    }

    /// Whether producers need `session` kept in memory. What waits in a held
    /// session does not: nothing starts a run for it until the user comes
    /// back, its log has it, and loading the session again finds it.
    pub(in crate::runtime) fn producers_keep_resident(
        &self,
        session: &crate::session::SessionProjection,
    ) -> bool {
        let id = session.meta.session_id;
        if session.meta.held.is_some() {
            self.producer_wake_scheduled(id)
        } else {
            self.producers_pin_session(id)
        }
    }

    fn producer_wake_scheduled(&self, session: SessionId) -> bool {
        self.inner
            .sessions
            .producers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&session)
            .is_some_and(|state| state.wake_scheduled)
    }

    /// Forgets `session`'s producer state as it pages out, all but its
    /// registrations: the producers holding them still send with them, and
    /// the send reloads the session and is accepted as if it had stayed.
    pub(in crate::runtime) fn retain_registrations_on_eviction(&self, session: SessionId) {
        let mut registry = self
            .inner
            .sessions
            .producers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(state) = registry.remove(&session)
            && !state.registrations.is_empty()
        {
            registry.insert(
                session,
                SessionProducers {
                    registrations: state.registrations,
                    ..SessionProducers::default()
                },
            );
        }
    }

    pub(in crate::runtime) fn reconcile_reverted_producers_direct(
        &self,
        session: SessionId,
    ) -> Result<(), EngineError> {
        let log = self.inner.store.log(session)?;
        let mut surviving = HashSet::new();
        for record in log.state().harvest().delegations() {
            if let Event::DelegationReserved { reservation, .. } = &record.payload {
                surviving.insert(reservation.invocation_id);
            }
        }
        let removed_children = {
            let mut records = self
                .inner
                .delegation
                .by_session
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let removed: HashSet<_> = records
                .iter()
                .filter(|(_, record)| {
                    record.parent_session_id == session
                        && !surviving.contains(&record.invocation_id)
                })
                .map(|(child, _)| *child)
                .collect();
            records.retain(|child, _| !removed.contains(child));
            // A report whose acceptance the cut removed is owed again; the
            // registry rebuild keeps a settled record's word for it.
            let state = log.state();
            for record in records
                .values_mut()
                .filter(|record| record.parent_session_id == session)
            {
                record.notification_sent &=
                    state.delegation_completion_accepted(record.invocation_id);
            }
            removed
        };
        self.inner
            .delegation
            .queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|child| !removed_children.contains(child));
        if let Some(state) = self
            .inner
            .sessions
            .producers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&session)
        {
            state
                .registrations
                .retain(|record| match &record.authority.owner {
                    ProducerOwner::Delegation { invocation_id } => {
                        surviving.contains(invocation_id)
                    }
                    _ => true,
                });
        }
        self.refresh_live_waiting(session);
        self.reconcile_goal_registration(session, None)
    }
}

fn validate_requirements(items: Option<&[GoalItem]>) -> Result<(), EngineError> {
    let Some(items) = items else { return Ok(()) };
    if items.is_empty() {
        return Err(EngineError::Goal(
            "Supply a nonempty requirements list or omit requirements.".into(),
        ));
    }
    if items.iter().any(|item| {
        item.description.trim().is_empty() || item.status == GoalRequirementStatus::Unknown
    }) {
        return Err(EngineError::Goal("Every requirement needs a nonblank description and status pending, in_progress or completed.".into()));
    }
    Ok(())
}

fn goal_rejection(message: &str, requirements: &[GoalItem]) -> EngineError {
    let unmet: Vec<_> = requirements
        .iter()
        .filter(|item| item.status != GoalRequirementStatus::Completed)
        .collect();
    if unmet.is_empty() {
        return EngineError::Goal(message.into());
    }
    EngineError::Goal(format!(
        "{message}\nUnmet requirements (data):\n{}",
        crate::base_tools::goal_prompt_json(&unmet)
    ))
}

/// Validate the entire proposed state before committing a single revision.
fn goal_update_event(goal: &GoalState, params: GoalUpdateParams) -> Result<Event, EngineError> {
    let inactive = match goal.status {
        GoalStatus::Active => None,
        GoalStatus::Paused => Some("The goal is paused. Stop goal work until the user resumes it."),
        GoalStatus::Blocked => Some("The goal is blocked. Only the user can resume it."),
        GoalStatus::Cancelled => Some("The goal was cancelled. Do not update or recreate it."),
        GoalStatus::Completed => Some("The goal is already completed. Stop goal work."),
    };
    if let Some(message) = inactive {
        return Err(goal_rejection(message, &goal.requirements));
    }
    validate_requirements(params.requirements.as_deref())?;
    let goal_id = goal.goal_id;
    let revision = next_revision(goal.revision)?;
    let Some(status) = params.status else {
        if params.reason.is_some() {
            return Err(EngineError::Goal(
                "Omit reason unless reporting status completed or blocked.".into(),
            ));
        }
        let requirements = params.requirements.ok_or_else(|| {
            EngineError::Goal("Supply requirements or a status with its reason.".into())
        })?;
        return Ok(Event::GoalChecklistRevised {
            goal_id,
            requirements,
            revision,
        });
    };
    let items = params.requirements.as_deref().unwrap_or(&goal.requirements);
    let Some(reason) = params.reason.filter(|reason| !reason.trim().is_empty()) else {
        let message = match status {
            GoalUpdateStatus::Completed => "Give a nonblank reason citing evidence for completion.",
            GoalUpdateStatus::Blocked => {
                "Give a nonblank reason explaining the blocker and what would unblock the work."
            }
        };
        return Err(goal_rejection(message, items));
    };
    let status = match status {
        GoalUpdateStatus::Completed => {
            if items.is_empty() {
                return Err(EngineError::Goal("Cannot complete a goal with no requirements. Establish and verify the requirements first.".into()));
            }
            if items
                .iter()
                .any(|item| item.status != GoalRequirementStatus::Completed)
            {
                return Err(goal_rejection(
                    "Cannot complete the goal. Verify and complete every requirement first. No changes were saved.",
                    items,
                ));
            }
            GoalStatus::Completed
        }
        GoalUpdateStatus::Blocked => GoalStatus::Blocked,
    };
    Ok(Event::GoalLifecycleChanged {
        goal_id,
        revision,
        status,
        selection: None,
        requirements: params.requirements,
        reason: Some(reason),
    })
}

fn next_revision(revision: u64) -> Result<u64, EngineError> {
    revision
        .checked_add(1)
        .ok_or_else(|| EngineError::Goal("revision exhausted".into()))
}

/// What the session's last runs say about starting one on its own
/// (`docs/site/specs/held-sessions.md` section 2), read back to the last
/// run that completed, the user's last input, or the last resume.
enum AfterRuns {
    /// No run failed or was stopped since.
    Wake,
    /// The last runs failed, and `[model_retry] standard_retries` allows
    /// another: the retry of this ordinal, after its backoff.
    Retry(u32),
    /// The session becomes held: the user stopped its run, or its failures
    /// used up the retries.
    Hold(HeldReason),
    /// The session is held already.
    Held,
}

fn after_runs(streak: &crate::events::state::RunStreak, standard_retries: i64) -> AfterRuns {
    if streak.stopped {
        return AfterRuns::Hold(HeldReason::Stopped {});
    }
    if streak.held {
        return AfterRuns::Held;
    }
    let (failures, last_error) = (streak.failures, streak.last_error.clone());
    match failures.checked_sub(1) {
        None => AfterRuns::Wake,
        Some(retries)
            if crate::runtime::model_loop::retry_budget_allows(standard_retries, retries) =>
        {
            AfterRuns::Retry(retries)
        }
        Some(_) => AfterRuns::Hold(HeldReason::Failing {
            failures,
            error: last_error,
        }),
    }
}

/// What a held session's reason reads as in a refusal.
fn held_text(reason: &Open<HeldReason>) -> String {
    match reason {
        Open::Known(HeldReason::Stopped {}) => "stopped by the user".to_owned(),
        Open::Known(HeldReason::Failing { failures, .. }) => {
            format!("its runs failed {failures} times in a row")
        }
        Open::Known(HeldReason::Restarted { .. }) => "interrupted by a daemon restart".to_owned(),
        Open::Known(HeldReason::AgentMissing { agent }) => {
            format!("its agent `{agent}` no longer exists")
        }
        _ => "held".to_owned(),
    }
}

impl Engine {
    /// Why `session`'s automatic runs are held, while they are, as its log
    /// records it.
    pub(in crate::runtime) fn held_reason(&self, session: SessionId) -> Option<Open<HeldReason>> {
        self.inner.store.get(session).ok()?.meta.held.clone()
    }

    /// `agent_missing`, while `session`'s agent is gone (setup spec,
    /// section 7).
    fn agent_missing_reason(&self, session: SessionId) -> Option<Open<HeldReason>> {
        self.inner
            .store
            .agent_missing(session)
            .map(|agent| Open::Known(HeldReason::AgentMissing { agent }))
    }

    /// Whether something could start a run of `session` on its own: a
    /// pending producer message, an active goal, or a live producer
    /// registration (a background call, a subagent, a plugin or runtime).
    fn could_wake(&self, session: SessionId) -> Result<bool, EngineError> {
        let projection = self.goal_producer_projection(session)?;
        Ok(projection.messages.iter().any(pending)
            || projection
                .goal
                .as_ref()
                .is_some_and(|goal| goal.status == GoalStatus::Active)
            || self
                .inner
                .sessions
                .producers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&session)
                .is_some_and(|state| !state.registrations.is_empty()))
    }

    /// After a revert, producer messages still waiting from before the cut
    /// are held, as a stop holds them, so the next run is the user's
    /// (`docs/site/specs/held-sessions.md`, implementation notes). What
    /// arrives later, such as a surviving background call's result, wakes
    /// the session as before.
    pub(in crate::runtime) fn hold_after_revert(
        &self,
        session: SessionId,
    ) -> Result<(), EngineError> {
        if self.held_reason(session).is_some()
            || !self
                .goal_producer_projection(session)?
                .messages
                .iter()
                .any(pending)
        {
            return Ok(());
        }
        self.append_direct(
            session,
            None,
            event_origin("engine:revert"),
            Event::AutomaticRunsHeld {
                reason: Open::Known(HeldReason::Stopped {}),
            },
        )?;
        self.inner.store.persist_buffered_session(session)?;
        Ok(())
    }

    /// `session.held.resume` (`docs/site/specs/held-sessions.md` section 4):
    /// clears `session`'s hold, which lets its pending producer messages
    /// start a run, the failure count starting over. Whether it was held; a
    /// session that is not is left as it is.
    ///
    /// # Errors
    ///
    /// When the session is unknown or cannot take an append.
    pub async fn resume_held_session(
        &self,
        session: SessionId,
        origin: EventOrigin,
    ) -> Result<bool, EngineError> {
        self.ensure_appendable(session)?;
        self.on_actor(session, move |engine| {
            if engine.held_reason(session).is_none() {
                return Ok(false);
            }
            engine.append_direct(session, None, origin, Event::AutomaticRunsResumed {})?;
            engine.inner.store.persist_buffered_session(session)?;
            Ok(true)
        })
        .await
    }
}

/// Whether a cancellation recorded under `origin` was the user's: a client's
/// `run.cancel`.
/// Acceptance guards for one agent-mail send, evaluated against the recipient's
/// projected inbox *after* the idempotency replay check.
///
/// Pure (projection plus configuration only) so the chain-depth and window
/// arithmetic is testable without an actor, a log, or a model server. Order and
/// the `0` disable rules are the production contract: depth first, then the
/// recipient-wide inbox cap, then the directed sender window.
pub(crate) fn agent_message_guard(
    projection: &GoalProducerProjection,
    owner: &ProducerOwner,
    hop: u32,
    messaging: &cookie_agent_config::MessagingConfig,
) -> Result<(), GuardRefusal> {
    let max_hops = messaging.max_hops;
    if max_hops > 0 && i64::from(hop) > i64::from(max_hops) {
        return Err(GuardRefusal::MaxHops { max: max_hops });
    }
    let limit = messaging.max_pending_per_session;
    let pending_agent = projection
        .messages
        .iter()
        .filter(|message| {
            pending(message) && matches!(message.producer_owner, ProducerOwner::Agent { .. })
        })
        .count();
    if pending_agent >= limit {
        return Err(GuardRefusal::InboxFull { limit });
    }
    // The pair window counts this sender's unacknowledged mail only: a
    // busy third party must not be able to starve one conversation.
    let pair_limit = messaging.max_inflight_per_pair;
    if pair_limit > 0 {
        let inflight = projection
            .messages
            .iter()
            .filter(|message| pending(message) && message.producer_owner == *owner)
            .count();
        if inflight >= usize::try_from(pair_limit).unwrap_or(usize::MAX) {
            return Err(GuardRefusal::InflightFull { limit: inflight });
        }
    }
    Ok(())
}

/// Which acceptance guard refused an agent message, with the limit it hit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GuardRefusal {
    MaxHops { max: i32 },
    InboxFull { limit: usize },
    InflightFull { limit: usize },
}

impl GuardRefusal {
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::MaxHops { .. } => super::api::MESSAGE_MAX_HOPS_EXCEEDED,
            Self::InboxFull { .. } => super::api::MESSAGE_INBOX_FULL,
            Self::InflightFull { .. } => super::api::MESSAGE_INFLIGHT_FULL,
        }
    }

    /// The refusal of a message to `recipient`, named as the sender knows it.
    fn error(self, recipient: &str) -> EngineError {
        let detail = match self {
            Self::MaxHops { max } => format!(
                "this chain of agent messages has passed its limit of {max} hops \
                 (`[messaging] max_hops`), so nothing was sent. Put what you wanted to say in \
                 your final answer instead."
            ),
            Self::InboxFull { limit } => format!(
                "`{recipient}` already holds {limit} unread agent messages, the most it takes, \
                 so nothing was sent. Wait until it has read them, then send again."
            ),
            Self::InflightFull { limit } => format!(
                "`{recipient}` has not read the last {limit} messages you sent it, the most \
                 you may have waiting, so nothing was sent. Wait until it has read them, then \
                 send again."
            ),
        };
        super::api::messaging_error(self.code(), detail)
    }
}

/// A producer operation an external sender requests.
#[derive(Clone, Debug)]
pub(crate) enum ExternalProducerOperation {
    Register(ProducerRegisterParams),
    Send(ProducerSendParams),
    Unregister(ProducerUnregisterParams),
    Discard(ProducerDiscardParams),
}

/// The answer to an [`ExternalProducerOperation`].
#[derive(Clone, Debug)]
pub(crate) enum ExternalProducerResult {
    Register(ProducerRegisterResult),
    Send(ProducerSendResult),
    Unregister(ProducerUnregisterResult),
    Discard(ProducerDiscardResult),
}

/// Records whether `session` counts for its parent in `children` (child to
/// parent), and returns the parent when that changed: the one to refresh.
fn count_for_parent(
    children: &mut HashMap<SessionId, SessionId>,
    session: SessionId,
    counts: bool,
    parent_of: &mut dyn FnMut() -> Option<SessionId>,
) -> Option<SessionId> {
    if !counts {
        return children.remove(&session);
    }
    if let Entry::Vacant(entry) = children.entry(session) {
        let parent = parent_of();
        if let Some(parent) = parent {
            entry.insert(parent);
        }
        return parent;
    }
    None
}

/// Whether `owner` is a webhook's.
pub(crate) fn is_webhook_owner(owner: &ProducerOwner) -> bool {
    owner
        .source()
        .is_some_and(|source| source.webhook_id().is_some())
}

/// Whether `message` is the engine's restart notice, which goes first in the
/// run that takes it.
pub(crate) fn is_restart_notice(message: &crate::goal_projection::ProducerMessageRecord) -> bool {
    matches!(message.producer_owner, ProducerOwner::Restart {})
}

/// One input a daemon restart carried over to the next run: a queued input,
/// or a steered one the run never reached (`docs/site/specs/restart-recovery.md`
/// section 5).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CarriedInput {
    /// The seq of its `user_input_queued` or `user_input_admitted`.
    pub(crate) seq: u64,
    pub(crate) origin: EventOrigin,
    pub(crate) content: UserContent,
}

/// What the next run of a session takes because a restart ended its last
/// run: its carried queue and the steered inputs that run never reached, in
/// submission order.
pub(crate) fn carried_inputs(state: &crate::events::LogState) -> Vec<CarriedInput> {
    let mut carried = Vec::new();
    if state.queue().carried() {
        carried.extend(state.queue().entries().iter().map(|entry| CarriedInput {
            seq: entry.queued_seq,
            origin: entry.origin.clone().unwrap_or_else(|| event_origin("user")),
            content: entry.content.clone(),
        }));
    }
    carried.extend(
        state
            .carried_inputs()
            .iter()
            .filter_map(|event| match &event.payload {
                Event::UserInputAdmitted { content, .. } => Some(CarriedInput {
                    seq: event.seq,
                    origin: event.origin.clone().unwrap_or_else(|| event_origin("user")),
                    content: content.clone(),
                }),
                _ => None,
            }),
    );
    carried.sort_by_key(|input| input.seq);
    carried
}

impl Engine {
    /// Submits `carried`, the input a restart carried over, to `run`, each
    /// under the origin of the client that sent it.
    pub(in crate::runtime) fn submit_carried_inputs_direct(
        &self,
        session: SessionId,
        run: RunId,
        carried: Vec<CarriedInput>,
    ) -> Result<(), EngineError> {
        for input in carried {
            self.append_direct(
                session,
                Some(run),
                input.origin,
                Event::UserInputSubmitted {
                    content: input.content,
                    client_input_id: None,
                },
            )?;
        }
        Ok(())
    }
}

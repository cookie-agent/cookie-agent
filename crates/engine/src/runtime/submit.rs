//! Input from any client: start a run, steer the running one, or queue
//! behind it, decided atomically; take back one's own pending or queued
//! input; and start the queue's head once a run completes.

use std::time::Duration;

use cookie_agent_protocol::{
    ClientRunId, EventOrigin, InputDelivery, Open, RunId, RunPreparingStage, RunSelection,
    RunStartParams, SessionId, SessionRecallInputResult, SessionStatus, SessionSubmitInputParams,
    SessionSubmitInputResult,
};

use super::{Engine, EngineError, Event, messaging::mailbox::pending_inputs};

/// Times `submit_input` re-reads a session whose run started or ended while
/// the input was on its way. Each wait is longer than the last.
const SUBMIT_ATTEMPTS: u32 = 6;
const SUBMIT_RETRY_BASE: Duration = Duration::from_millis(20);

/// How long a step of preparing a client's run may take before the client
/// hears what it waits on (`run_preparing`).
const PREPARING_QUIET: Duration = Duration::from_millis(300);

/// How many keyed steers the engine remembers, across sessions, so a resent
/// steer resolves to its admission.
const RECENT_STEERS: usize = 256;

impl Engine {
    /// Starts a run when the session is idle; otherwise steers or queues
    /// per `params.delivery`. A run that starts or ends while the input is
    /// on its way only changes which of those happens.
    pub async fn submit_input(
        &self,
        params: SessionSubmitInputParams,
        origin: EventOrigin,
    ) -> Result<SessionSubmitInputResult, EngineError> {
        let session = params.session;
        self.ensure_appendable(session)?;
        self.ensure_session_owned(session)?;
        for attempt in 0..SUBMIT_ATTEMPTS {
            if attempt > 0 {
                tokio::time::sleep(SUBMIT_RETRY_BASE * attempt).await;
            }
            // A manual compaction, or another run's start, holds the
            // session; the input waits for it rather than failing.
            self.preparing(
                session,
                &params.client_run_id,
                RunPreparingStage::WaitingForSession {},
                self.wait_for_compaction(session),
            )
            .await;
            // A resent input resolves to what its first submission did.
            if let Some(done) = self.submitted_input(session, &params.client_run_id)? {
                return Ok(done);
            }
            // While the session's agent is gone, input on it waits in its
            // queue, which a pick or the agent's return runs (setup spec 7).
            if let Some(agent) = self.agent_missing_now(session)
                && params
                    .selection
                    .as_ref()
                    .is_none_or(|selection| selection.agent == agent)
                && let Some(queued_seq) = self.queue_input(&params, origin.clone(), true).await?
            {
                return Ok(SessionSubmitInputResult::Queued { queued_seq });
            }
            if let Some(run_id) = self.running_run(session)? {
                match params.mode {
                    InputDelivery::Steer => {
                        #[cfg(test)]
                        self.pause_before_submit_steer().await;
                        match self
                            .steer_input(
                                run_id,
                                params.content.clone(),
                                origin.clone(),
                                Some(params.client_run_id.clone()),
                            )
                            .await
                        {
                            Ok(steered) => {
                                if let Some(reason) = steered.handled_reason {
                                    return Ok(SessionSubmitInputResult::Handled { reason });
                                }
                                if let Some(user_input_seq) = steered.user_input_seq {
                                    return Ok(SessionSubmitInputResult::Steered {
                                        run_id,
                                        user_input_seq,
                                    });
                                }
                            }
                            // The run ended between reading the session and
                            // reaching it, which is no failure of this input.
                            Err(EngineError::MissingRun(missing)) if missing == run_id => {}
                            Err(error) => return Err(error),
                        }
                    }
                    InputDelivery::Queue => {
                        if let Some(queued_seq) =
                            self.queue_input(&params, origin.clone(), false).await?
                        {
                            return Ok(SessionSubmitInputResult::Queued { queued_seq });
                        }
                    }
                }
                // The run ended before the input reached it: start one.
            }
            // Inputs queued behind the run that just ended go first: start
            // the oldest here, and steer or queue this one behind it.
            if attempt + 1 < SUBMIT_ATTEMPTS && self.queue_waits_idle(session)? {
                self.drain_queued_input(session).await;
                continue;
            }
            let selection = match &params.selection {
                Some(selection) => selection.clone(),
                None => self.current_selection(session)?,
            };
            match self
                .start_run(
                    RunStartParams {
                        reset_fallback: params.reset_fallback,
                        session,
                        client_run_id: params.client_run_id.clone(),
                        selection,
                        content: params.content.clone(),
                    },
                    origin.clone(),
                )
                .await
            {
                Ok(started) => {
                    return Ok(SessionSubmitInputResult::Started {
                        run_id: started.run_id,
                    });
                }
                Err(EngineError::InputHandled(reason)) => {
                    return Ok(SessionSubmitInputResult::Handled { reason });
                }
                // Another client's run started first: steer or queue it.
                Err(EngineError::SessionRunning(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Err(EngineError::SessionRunning(session))
    }

    /// Makes `selection` the session's model selection. Client drafts follow
    /// it, and later runs use it unless the request names its own. An active
    /// run (including its tools and approvals) and already queued inputs
    /// keep their selections.
    /// Validated as a run start would validate it. Returns false when the
    /// session already had it.
    pub async fn select_model(
        &self,
        session: SessionId,
        selection: RunSelection,
        origin: EventOrigin,
    ) -> Result<bool, EngineError> {
        self.ensure_session_owned(session)?;
        let projection = self.inner.store.get(session)?;
        self.reconcile_provider_store_off_worker().await?;
        // An explicit pick resolves against the agent's current chain, so a
        // delegated session can be switched only to a model its agent lists;
        // picking the selection it already has keeps its model choice.
        let kept = (self.session_model_selection(session)? == selection)
            .then(|| super::model_loop::session_choice(&projection, &selection))
            .flatten();
        match &projection.meta.origin {
            cookie_agent_protocol::SessionOrigin::Root => {
                self.freeze_root_selection(
                    &selection,
                    false,
                    kept.as_ref(),
                    &crate::permissions::MemoryVariables::default(),
                )?;
            }
            cookie_agent_protocol::SessionOrigin::Delegated { .. } => {
                let (_, frozen) = self.freeze_delegated_selection(
                    &projection,
                    &selection,
                    kept.as_ref(),
                    crate::policy::ResultLimits::from_config(&self.inner.config.load().runtime),
                    &crate::permissions::MemoryVariables::default(),
                )?;
                if frozen != selection {
                    return Err(EngineError::UnavailableAgentModel {
                        agent: selection.agent.clone(),
                        model: selection.model.model.clone(),
                    });
                }
            }
        }
        // A runtime chosen to run an ACP agent that the session does not
        // attach yet is attached, at its home, before its agent starts.
        if let Some(chosen) = &selection.acp_runtime
            && !self.session_runtime_ids(session)?.contains(chosen)
            && self.acp_host_hints(session, &selection.agent)?.0.is_none()
        {
            let home = self
                .runtime_home(chosen.as_str())
                .map(std::path::PathBuf::from);
            self.attach_runtime(session, chosen.as_str(), None, home, origin.clone())
                .await?;
        }
        self.on_actor(session, move |engine| {
            if engine.session_model_selection(session)? == selection {
                return Ok(false);
            }
            // An ACP agent stays on the runtime it started on
            // (`docs/site/specs/acp-several-runtimes.md` section 3.3).
            if let Some(chosen) = &selection.acp_runtime
                && let (Some(host), _) = engine.acp_host_hints(session, &selection.agent)?
                && &host != chosen
            {
                return Err(EngineError::Acp(format!(
                    "`{}` runs on runtime `{host}` for this session; start a new session to run \
                     it on `{chosen}`",
                    selection.agent
                )));
            }
            // A pick names exactly what the next run starts from: a fallback
            // the session settled on, and a template's choice, no longer apply.
            engine.inner.store.update_settings(session, |settings| {
                settings.model = Some(cookie_agent_protocol::SessionModelSettings {
                    selection,
                    choice: None,
                    settled_fallback: false,
                });
            })?;
            // Picking an agent for a session whose agent is gone runs what
            // waits in it (`docs/site/specs/session-setup.md` section 7).
            if engine.refresh_agent_missing(session) {
                engine.spawn_go_on(session, Some(origin));
            }
            Ok(true)
        })
        .await
    }

    /// Withdraws `seq`, a pending steered input of the running run or a
    /// queued input, for any client: the recall is recorded under the
    /// recalling `origin`, and its content goes back to that client.
    pub async fn recall_input(
        &self,
        session: SessionId,
        seq: u64,
        origin: EventOrigin,
    ) -> Result<SessionRecallInputResult, EngineError> {
        self.ensure_session_owned(session)?;
        self.on_actor(session, move |engine| {
            let projection = engine.inner.store.get(session)?;
            let state = projection.log.state();
            if let Some(run) = running_run_of(&projection)
                && let Some(pending) = pending_inputs(&state, run)
                    .into_iter()
                    .find(|pending| pending.admission_seq == seq)
            {
                // On its way into an ACP agent's running turn: the agent may
                // already have it.
                if engine.input_is_steering(session, seq) {
                    return Ok(SessionRecallInputResult::Gone);
                }
                engine.append_acknowledged_direct(
                    session,
                    Some(run),
                    origin,
                    Event::UserInputRecalled {
                        user_input_seq: seq,
                        content: pending.content.clone(),
                    },
                )?;
                return Ok(SessionRecallInputResult::Recalled {
                    content: pending.content,
                });
            }
            let Some(entry) = state.queue().get(seq) else {
                return Ok(SessionRecallInputResult::Gone);
            };
            let content = entry.content.clone();
            engine.append_acknowledged_direct(
                session,
                None,
                origin,
                Event::UserInputQueueRecalled { queued_seq: seq },
            )?;
            Ok(SessionRecallInputResult::Recalled { content })
        })
        .await
    }

    /// Starts a run with the oldest queued input once the session's run
    /// completed. Called after a run's task ends and when a session is
    /// resumed, which covers a daemon that stopped between the two.
    pub(super) async fn drain_queued_input(&self, session: SessionId) {
        loop {
            let Ok(projection) = self.inner.store.get(session) else {
                return;
            };
            if projection.status == SessionStatus::Running
                || self.agent_missing_now(session).is_some()
            {
                return;
            }
            let state = projection.log.state();
            // A queue a restart carried over goes with the session's next
            // run, which a resume or the user's next message starts
            // (`docs/site/specs/restart-recovery.md` section 5).
            if state.queue().carried() {
                return;
            }
            let Some(mut head) = state.queue().head().cloned() else {
                return;
            };
            // An input queued while its agent was gone runs on the agent
            // picked since.
            if matches!(
                projection.meta.origin,
                cookie_agent_protocol::SessionOrigin::Root
            ) && self.root_agent_gone(&head.selection)
            {
                head.selection = self.current_selection(session).unwrap_or(head.selection);
            }
            let origin = head
                .origin
                .clone()
                .unwrap_or_else(|| super::event_origin("user"));
            let started = self
                .start_user_run(
                    RunStartParams {
                        reset_fallback: false,
                        session,
                        client_run_id: head.client_run_id,
                        selection: head.selection,
                        content: head.content,
                    },
                    origin,
                    Some(head.queued_seq),
                )
                .await;
            // A recall during setup leaves the next entry untouched,
            // even if setup failed before the actor checked the queue.
            if started.is_err()
                && let Ok(log) = self.inner.store.log(session)
                && log.state().queue().get(head.queued_seq).is_none()
            {
                continue;
            }
            let outcome = match started {
                // The started run consumed the entry; a client's run that
                // won the race keeps the queue waiting for its completion.
                Ok(_) | Err(EngineError::SessionRunning(_)) => return,
                // A restart that is due: the queue waits for the restarted
                // daemon, which drains it when the session resumes. One
                // whose agent went meanwhile waits for a pick.
                Err(EngineError::Restarting | EngineError::AgentMissing(_)) => return,
                // A plugin took the input: drop it and try the next one.
                Err(EngineError::InputHandled(_)) => {
                    self.append(
                        session,
                        None,
                        super::event_origin("engine:input-queue"),
                        Event::UserInputQueueRecalled {
                            queued_seq: head.queued_seq,
                        },
                    )
                    .await
                }
                // Nothing can run it: hand every queued input back to its
                // author instead of leaving the queue stuck.
                Err(error) => {
                    eprintln!(
                        "session {session} queued input could not start: {}",
                        error.user_message()
                    );
                    self.append(
                        session,
                        None,
                        super::event_origin("engine:input-queue"),
                        Event::UserInputQueueVoided {},
                    )
                    .await
                }
            };
            if let Err(error) = outcome {
                eprintln!(
                    "session {session} input queue update failed: {}",
                    error.user_message()
                );
                return;
            }
        }
    }

    /// Appends `params` to the session's queue on its actor, or returns
    /// `None` when no run is active to queue behind, unless the session's
    /// agent is gone (`agent_missing`), when it queues while idle too.
    async fn queue_input(
        &self,
        params: &SessionSubmitInputParams,
        origin: EventOrigin,
        agent_missing: bool,
    ) -> Result<Option<u64>, EngineError> {
        let session = params.session;
        let selection = match &params.selection {
            Some(selection) => selection.clone(),
            None => self.current_selection(session)?,
        };
        let content = params.content.clone();
        let input_artifacts = self.admit_input_media(session, &content).await?;
        let client_run_id = params.client_run_id.clone();
        self.on_actor(session, move |engine| {
            let _input_artifacts = input_artifacts;
            let projection = engine.inner.store.get(session)?;
            if running_run_of(&projection).is_none()
                && !(agent_missing && engine.inner.store.agent_missing(session).is_some())
            {
                return Ok(None);
            }
            let state = projection.log.state();
            if let Some(entry) = state
                .queue()
                .entries()
                .iter()
                .find(|entry| entry.client_run_id == client_run_id)
            {
                // A retried submission resolves to the entry it queued.
                return if entry.content == content && entry.selection == selection {
                    Ok(Some(entry.queued_seq))
                } else {
                    Err(EngineError::RunIdempotencyConflict)
                };
            }
            if projection
                .runs
                .values()
                .any(|run| run.client_run_id == client_run_id)
            {
                return Err(EngineError::RunIdempotencyConflict);
            }
            // The user's own input: acknowledged once written, synced in
            // the background (store locks and durability, decision 10).
            engine.append_acknowledged_direct(
                session,
                None,
                origin,
                Event::UserInputQueued {
                    content,
                    selection,
                    client_run_id,
                },
            )?;
            Ok(Some(engine.inner.store.get(session)?.meta.last_event_seq))
        })
        .await
    }

    /// What an input submitted with `key` already did, when it did: the run
    /// it started (one still setting up, or one that took it), the queue
    /// entry it made, or the steer it was admitted as.
    fn submitted_input(
        &self,
        session: SessionId,
        key: &ClientRunId,
    ) -> Result<Option<SessionSubmitInputResult>, EngineError> {
        if let Some((run_id, user_input_seq)) = self.recent_steer(session, key) {
            return Ok(Some(SessionSubmitInputResult::Steered {
                run_id,
                user_input_seq,
            }));
        }
        let projection = self.inner.store.get(session)?;
        if let Some(run) = projection.runs.values().find(|run| {
            &run.client_run_id == key
                && (run.input.is_some() || run.status == SessionStatus::Running)
        }) {
            return Ok(Some(SessionSubmitInputResult::Started { run_id: run.id }));
        }
        Ok(projection
            .log
            .state()
            .queue()
            .entries()
            .iter()
            .find(|entry| &entry.client_run_id == key)
            .map(|entry| SessionSubmitInputResult::Queued {
                queued_seq: entry.queued_seq,
            }))
    }

    /// The run and admission of a steer `key` submitted lately.
    pub(super) fn recent_steer(
        &self,
        session: SessionId,
        key: &ClientRunId,
    ) -> Option<(RunId, u64)> {
        self.inner
            .sessions
            .recent_steers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .rev()
            .find(|(held, held_key, ..)| *held == session && held_key == key)
            .map(|(_, _, run, seq)| (*run, *seq))
    }

    pub(super) fn remember_steer(
        &self,
        session: SessionId,
        key: ClientRunId,
        run: RunId,
        user_input_seq: u64,
    ) {
        let mut recent = self
            .inner
            .sessions
            .recent_steers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if recent.len() == RECENT_STEERS {
            recent.pop_front();
        }
        recent.push_back((session, key, run, user_input_seq));
    }

    /// Awaits `step` of preparing the run `key` asked for. One that takes
    /// longer than [`PREPARING_QUIET`] tells the session's clients what the
    /// input waits on, as a live-only `run_preparing`.
    pub(super) async fn preparing<F: std::future::Future>(
        &self,
        session: SessionId,
        key: &ClientRunId,
        stage: RunPreparingStage,
        step: F,
    ) -> F::Output {
        let step = std::pin::pin!(step);
        let mut step = step;
        tokio::select! {
            biased;
            done = &mut step => return done,
            () = tokio::time::sleep(PREPARING_QUIET) => {}
        }
        self.publish_transient(
            session,
            None,
            super::Event::RunPreparing {
                client_run_id: key.clone(),
                stage: Open::Known(stage),
            },
        );
        step.await
    }

    /// Starts the runtimes `session` attaches that are not running, one at a
    /// time, naming each slow one to the clients of the run `key` asked for.
    pub(super) async fn prepare_session_runtimes(&self, session: SessionId, key: &ClientRunId) {
        let attachments = match self.session_runtimes(session) {
            Ok(attachments) => attachments,
            Err(error) => {
                eprintln!("cookie-agent: session {session}: runtimes not checked: {error}");
                return;
            }
        };
        let root = self.root_session_of(session);
        for attachment in attachments {
            let stage = RunPreparingStage::StartingRuntime {
                runtime: attachment.runtime_id.as_str().to_owned(),
            };
            if let Err(error) = self
                .preparing(
                    session,
                    key,
                    stage,
                    self.inner.runtimes.ensure_attachment(root, &attachment),
                )
                .await
            {
                eprintln!(
                    "cookie-agent: session {session}: runtime `{}` is unavailable: {error}",
                    attachment.name
                );
            }
        }
    }

    /// Whether queued inputs wait on an idle session for runs of their own.
    /// Ones a restart carried over do not: the next run takes them all. Nor
    /// do ones whose agent is gone, which wait for a pick.
    fn queue_waits_idle(&self, session: SessionId) -> Result<bool, EngineError> {
        let projection = self.inner.store.get(session)?;
        let state = projection.log.state();
        Ok(running_run_of(&projection).is_none()
            && !state.queue().is_empty()
            && !state.queue().carried()
            && self.agent_missing_now(session).is_none())
    }

    fn running_run(&self, session: SessionId) -> Result<Option<RunId>, EngineError> {
        Ok(running_run_of(&*self.inner.store.get(session)?))
    }

    /// The selection a run started without one uses: the session's picked
    /// or latest, or its creation selection before any run.
    fn current_selection(&self, session: SessionId) -> Result<RunSelection, EngineError> {
        self.session_model_selection(session)
    }
}

fn running_run_of(projection: &crate::session::SessionProjection) -> Option<RunId> {
    projection
        .runs
        .values()
        .find(|run| run.status == SessionStatus::Running)
        .map(|run| run.id)
}

//! Subagent reports (`docs/site/specs/background-tools.md` section 7.2): every
//! turn a delegated session finishes reports to its direct parent, whatever
//! started the turn, but a silent one (`docs/site/specs/silent-replies.md`)
//! and one its agent started on its own that said and did nothing.
//!
//! A run of a delegated session that ends schedules a `<subagent_report>`
//! producer message to the parent, owned by `Subagent { session_id }` (the
//! child) with the run ID as idempotency key, so each run reports once across
//! retries and restarts. Two runs report elsewhere: the first run of a
//! background delegation, through its invocation's completion, and the first
//! run of a foreground delegation, whose tool result carries it while the
//! call waits.

use cookie_agent_protocol::{
    PersistedAssistantPart, ProducerDeliveryMode, ProducerIdempotencyKey, ProducerOwner,
    ProducerSendParams, RunId, SessionId, SessionOrigin, SessionStatus,
};

use crate::runtime::{
    Engine, EngineError, Event,
    helpers::{RETRY_BACKOFF, retry_is_futile},
    messaging::producers::ProducerAuthority,
};

impl Engine {
    /// A descendant's restart report can be admitted alongside other work,
    /// but must not by itself wake an idle delegated parent. Use the exact
    /// reported run, not the descendant's latest status: an ordinary stop
    /// or a later normal report still wakes its parent as usual.
    pub(in crate::runtime) fn is_restart_subagent_report(
        &self,
        message: &crate::goal_projection::ProducerMessageRecord,
    ) -> bool {
        let (child, run) = match message.producer_owner {
            ProducerOwner::Subagent { session_id } => {
                let Ok(run) = message.idempotency_key.as_str().parse::<RunId>() else {
                    return false;
                };
                (session_id, run)
            }
            ProducerOwner::Delegation { invocation_id } => {
                let Some(entry) = self.inner.delegation_events.get(invocation_id) else {
                    return false;
                };
                let Some(run) = entry.child_run_id else {
                    return false;
                };
                (entry.reservation.child_session_id, run)
            }
            _ => return false,
        };
        let store = &self.inner.store;
        // A normal terminal report needs no log read. Only a possibly
        // interrupted run needs the exact terminal record, not a scan.
        if store.terminal_run_status(child, run) != Some(SessionStatus::Interrupted) {
            return false;
        }
        let Some((projection, seq)) = store.get(child).ok().and_then(|projection| {
            let ended = projection.runs.get(&run)?;
            let seq = ended.ended_seq?;
            (ended.status == SessionStatus::Interrupted).then_some((projection, seq))
        }) else {
            return false;
        };
        projection
            .log
            .history_range(seq..=seq)
            .ok()
            .and_then(|mut history| history.next()?.ok())
            .is_some_and(|event| {
                event.run_id == Some(run)
                    && matches!(
                        &event.payload,
                        Event::RunFinished { outcome }
                            if cookie_agent_protocol::restart_end(event.origin.as_ref(), outcome)
                                .is_some()
                    )
            })
    }

    /// Called once `event` is appended to `session`: a run of a delegated
    /// session that started or ended changes its parent's background calls,
    /// and one that ended reports to the parent.
    pub(in crate::runtime) fn observe_subagent_run(
        &self,
        session: SessionId,
        run: RunId,
        ended: bool,
    ) {
        let Ok(projection) = self.inner.store.get(session) else {
            return;
        };
        let SessionOrigin::Delegated {
            parent_session_id, ..
        } = projection.meta.origin
        else {
            return;
        };
        // An ACP agent's own subagent reports nothing: its parent agent gets
        // the child's result itself.
        if projection.log.is_acp_subagent() {
            self.notify_background_changed(parent_session_id);
            return;
        }
        // The report on its way wakes the parent: a push notification
        // waits for it (push notifications spec section 3.2).
        if ended {
            self.report_in_flight(session, run, parent_session_id, true);
        }
        self.notify_background_changed(parent_session_id);
        if !ended {
            return;
        }
        let engine = self.clone();
        let Some(runtime) = self
            .inner
            .runtime
            .clone()
            .or_else(|| tokio::runtime::Handle::try_current().ok())
        else {
            self.report_in_flight(session, run, parent_session_id, false);
            return;
        };
        if !self.spawn_admission_task(&runtime, async move {
            engine
                .deliver_subagent_report_until_done(session, run)
                .await;
            engine.report_in_flight(session, run, parent_session_id, false);
            engine.refresh_live_waiting(parent_session_id);
        }) {
            self.report_in_flight(session, run, parent_session_id, false);
        }
    }

    /// Delivers the report of `run` of `child`, retrying with a growing
    /// delay until it is delivered, not owed, can no longer be delivered
    /// (the child or its parent is gone), or the engine shuts down.
    pub(in crate::runtime) async fn deliver_subagent_report_until_done(
        &self,
        child: SessionId,
        run: RunId,
    ) {
        let mut backoff = RETRY_BACKOFF.delays();
        loop {
            match self.deliver_subagent_report(child, run).await {
                Ok(()) => return,
                Err(error) if retry_is_futile(&error) || self.admission_tasks_closing() => return,
                Err(_) => tokio::time::sleep(backoff.next_delay()).await,
            }
        }
    }

    async fn deliver_subagent_report(
        &self,
        child: SessionId,
        run: RunId,
    ) -> Result<(), EngineError> {
        #[cfg(test)]
        self.wait_for_subagent_report_hook(run).await;
        let projection = self.inner.store.get(child)?;
        let SessionOrigin::Delegated {
            parent_session_id, ..
        } = projection.meta.origin
        else {
            return Ok(());
        };
        // The run may be one the child's projection let go of, as its log
        // keeps only the latest that ended while an ACP agent's window holds it.
        let Some(outcome) = projection.run_outcome(run)? else {
            return Ok(());
        };
        // A silent reply reports nothing: the parent is not woken
        // (`docs/site/specs/silent-replies.md` section 4).
        if outcome.status == SessionStatus::Completed
            && outcome
                .final_text
                .as_deref()
                .is_some_and(|text| cookie_agent_protocol::no_reply::parse(text).is_some())
        {
            return Ok(());
        }
        // A turn the agent started on its own that said and did nothing,
        // as Claude Code's that only compacts its own context, has nothing
        // to report.
        if outcome.status == SessionStatus::Completed
            && outcome
                .final_text
                .as_deref()
                .is_none_or(|text| text.trim().is_empty())
            && self.idle_own_turn(child, &projection, run)?
        {
            return Ok(());
        }
        let status = outcome.status;
        if !matches!(
            status,
            SessionStatus::Completed
                | SessionStatus::Failed
                | SessionStatus::Cancelled
                | SessionStatus::Interrupted
        ) {
            return Ok(());
        }
        if !self.report_owed(parent_session_id, child, run)? {
            return Ok(());
        }
        let teaser = super::delegate_teaser(
            &projection,
            child,
            status,
            Some(run),
            self.subagent_preview_limits(),
        );
        let body = render_subagent_report(&teaser);
        let authority = ProducerAuthority {
            owner: ProducerOwner::Subagent { session_id: child },
            connection_epoch: None,
        };
        let key = ProducerIdempotencyKey::new(run.to_string())
            .map_err(|error| EngineError::Producer(error.to_string()))?;
        let producer_id = self
            .register_producer(parent_session_id, authority.clone())
            .await?;
        let description = crate::runtime::messaging::producers::producer_description(
            "Subagent: ",
            &format!("{} {}", teaser.short_id, super::session_status_name(status)),
        );
        let accepted = self
            .on_actor(parent_session_id, move |engine| {
                let already = engine
                    .goal_producer_projection(parent_session_id)?
                    .accepted(&authority.owner, &key)
                    .is_some();
                if already {
                    return Ok(());
                }
                engine
                    .accept_producer_with_output_direct(
                        &authority,
                        ProducerSendParams {
                            session_id: parent_session_id,
                            producer_id,
                            mode: ProducerDeliveryMode::Steer,
                            idempotency_key: key,
                            description,
                            body,
                        },
                        None,
                        None,
                    )
                    .map(|_| ())
            })
            .await;
        self.drop_producer_registration(parent_session_id, producer_id);
        accepted
    }

    /// Whether `run` of `child` is a turn its agent started on its own,
    /// with nothing else to read (every message it admitted is the agent's
    /// own wake, and no input came with it), in which the agent wrote no
    /// text and called no tool. A run whose messages the projection let go
    /// of is not one: it reports as before.
    fn idle_own_turn(
        &self,
        child: SessionId,
        projection: &crate::session::SessionProjection,
        run: RunId,
    ) -> Result<bool, EngineError> {
        let Some(started) = projection.log.state().run_started(run).map(|e| e.seq) else {
            return Ok(false);
        };
        let mut admitted = Vec::new();
        for event in projection.log.history_range(started..)? {
            let event = event?;
            if event.run_id != Some(run) {
                continue;
            }
            match &event.payload {
                Event::ProducerMessageAdmitted { message_id } => admitted.push(*message_id),
                Event::UserInputSubmitted { .. } | Event::ToolCallStarted { .. } => {
                    return Ok(false);
                }
                Event::ModelTurnCommitted { turn, .. }
                    if turn.content.iter().any(|part| match part {
                        PersistedAssistantPart::Text { text, .. } => !text.trim().is_empty(),
                        PersistedAssistantPart::Reasoning { .. } => false,
                        _ => true,
                    }) =>
                {
                    return Ok(false);
                }
                Event::RunFinished { .. } => break,
                _ => {}
            }
        }
        if admitted.is_empty() {
            return Ok(false);
        }
        let producers = self.goal_producer_projection(child)?;
        Ok(admitted.iter().all(|id| {
            producers.messages.iter().any(|message| {
                message.message_id == *id
                    && matches!(message.producer_owner, ProducerOwner::AcpAgent { .. })
            })
        }))
    }

    /// Whether `run` of `child` reports through a subagent report, rather
    /// than through its invocation's completion or a foreground tool result.
    fn report_owed(
        &self,
        parent: SessionId,
        child: SessionId,
        run: RunId,
    ) -> Result<bool, EngineError> {
        let Some(entry) = self.inner.delegation_events.find_child_run(child, run) else {
            return Ok(true);
        };
        if entry.request.background {
            return Ok(false);
        }
        if self.foreground_waits_for(child, run) {
            return Ok(false);
        }
        // A foreground call that got the child's result reported it already.
        let call = entry.reservation.parent_tool_call_id;
        let parent = self.inner.store.get(parent)?;
        // A call still open has no result to read.
        let ended = if parent.log.state().open_call(call).is_some() {
            None
        } else {
            parent
                .log
                .history()?
                .last_map_ok(|event| match &event.payload {
                    Event::ToolCallTerminated { termination }
                        if termination.tool_call_id == call =>
                    {
                        Some(termination.result.as_ref().is_some_and(|result| {
                            result.background.is_none()
                                && crate::delegation_api::delegate_result_matches_child(
                                    result, child,
                                )
                        }))
                    }
                    _ => None,
                })?
        };
        match ended {
            Some(reported) => Ok(!reported),
            // Nothing waits on the call, which has not ended either, as after
            // a restart: whether its result carries the child's comes out
            // when it ends, which delivers the report then if it is owed
            // ([`Self::observe_delegate_call_ended`]).
            None if parent
                .runs
                .get(&entry.reservation.parent_run_id)
                .is_some_and(|parent_run| parent_run.pending_calls.contains_key(&call)) =>
            {
                Ok(false)
            }
            None => Ok(true),
        }
    }

    /// Called once `call` of `run` of `parent` ended: a foreground
    /// delegation's report undecided while the call was pending is decided
    /// now, and delivered if the call's result does not carry the child's.
    pub(in crate::runtime) fn observe_delegate_call_ended(
        &self,
        parent: SessionId,
        run: RunId,
        call: cookie_agent_protocol::ToolCallId,
    ) {
        let Some(entry) = self
            .inner
            .delegation_events
            .get(crate::runtime::helpers::invocation_id(parent, run, call))
        else {
            return;
        };
        if entry.request.background {
            return;
        }
        let (child, Some(child_run)) = (entry.reservation.child_session_id, entry.child_run_id)
        else {
            return;
        };
        // A run still going reports when it ends.
        let ended = self.inner.store.get(child).is_ok_and(|projection| {
            projection
                .run_outcome(child_run)
                .ok()
                .flatten()
                .is_some_and(|run| {
                    matches!(
                        run.status,
                        SessionStatus::Completed
                            | SessionStatus::Failed
                            | SessionStatus::Cancelled
                            | SessionStatus::Interrupted
                    )
                })
        });
        if !ended {
            return;
        }
        let Some(runtime) = self
            .inner
            .runtime
            .clone()
            .or_else(|| tokio::runtime::Handle::try_current().ok())
        else {
            return;
        };
        self.report_in_flight(child, child_run, parent, true);
        let engine = self.clone();
        if !self.spawn_admission_task(&runtime, async move {
            engine
                .deliver_subagent_report_until_done(child, child_run)
                .await;
            engine.report_in_flight(child, child_run, parent, false);
            engine.refresh_live_waiting(parent);
        }) {
            self.report_in_flight(child, child_run, parent, false);
        }
    }
}

/// The `<subagent_report>` element a subagent's finished turn reports.
pub(in crate::runtime) fn render_subagent_report(teaser: &super::DelegateTeaser) -> String {
    format!(
        "<subagent_report session_id=\"{}\" status=\"{}\">\n{}\n</subagent_report>",
        cookie_agent_protocol::model_text::escape_xml_attribute(&teaser.short_id),
        super::session_status_name(teaser.status),
        super::render_delegate_teaser_body(
            &teaser.preview,
            teaser.status,
            teaser.total_lines,
            &teaser.short_id,
            teaser.ending.as_ref(),
        )
    )
}

use cookie_agent_protocol::{
    ApprovalReasonCode, SafeToolError, SessionId, SessionStatus, ToolCallTermination,
    ToolTerminationOutcome,
};

use super::{
    Engine, EngineError, Event, ToolCallFailureCode, ToolFailure,
    delegation::{
        cancelled_delegate_result, cancelled_delegate_result_with_reason,
        completed_delegate_result, delegate_failure_result, is_delegation_event_append_failure,
    },
    helpers::{invocation_id, safe_code, safe_error},
};
use crate::delegation_api::DelegateHandle;

impl Engine {
    pub(super) fn reconcile_session(&self, session_id: SessionId) -> Result<(), EngineError> {
        // A subagent whose agent is gone cannot go on: the run the restart
        // cut off fails (`docs/site/specs/session-setup.md` section 7).
        let deleted = self.deleted_subagent_refusal(session_id);
        self.reconcile_session_with(
            session_id,
            cookie_agent_protocol::RESTART_INTERRUPT_REASON,
            deleted.as_deref(),
        )?;
        if self.live_session(session_id).is_none() {
            self.discard_acp_wakes(session_id, true)?;
        }
        Ok(())
    }

    /// Closes what `session_id`'s log leaves open — runs, tool calls, internal
    /// agents, approvals — recording `reason`. Adoption runs it after a
    /// restart, and a revert after cutting the log inside a run. An open run
    /// ends interrupted, or failed with `failed` when that is given.
    pub(super) fn reconcile_session_with(
        &self,
        session_id: SessionId,
        reason: &str,
        failed: Option<&str>,
    ) -> Result<(), EngineError> {
        self.release_recovered_producer_claims(session_id)?;
        self.reconcile_consumed_producers(session_id, true, None)?;
        let session = self.inner.store.get(session_id)?;
        let state = session.log.state();
        let interrupted_runs = session
            .runs
            .values()
            .filter(|run| run.status == SessionStatus::Running)
            .map(|run| run.id)
            .collect::<Vec<_>>();
        {
            for ((invocation_id, internal_run_id), open) in state.open_internal_agents() {
                self.append_recovery_direct(
                    session.meta.session_id,
                    open.run,
                    super::event_origin("engine:recovery"),
                    Event::internal_agent_finished(
                        *invocation_id,
                        *internal_run_id,
                        open.kind,
                        cookie_agent_protocol::InternalAgentOutcome::Interrupted {
                            reason: Some(safe_error(reason)),
                        },
                    ),
                )?;
            }
            for run in session
                .runs
                .values()
                .filter(|run| run.status == SessionStatus::Running)
            {
                self.append_recovery_direct(
                    session.meta.session_id,
                    Some(run.id),
                    super::event_origin("engine:recovery"),
                    Event::run_finished(match failed {
                        Some(error) => cookie_agent_protocol::RunOutcome::Failed {
                            error: safe_error(error),
                            model_error: None,
                            resolved_model: None,
                        },
                        None => cookie_agent_protocol::RunOutcome::Interrupted {
                            reason: Some(safe_error(reason)),
                        },
                    }),
                )?;
            }
            #[cfg(test)]
            if crate::runtime::take_injected_failure(
                &self.inner.test_hooks.adoption_reconcile_failures,
            ) {
                return Err(EngineError::ActorStopped);
            }
            for run in session.runs.values() {
                for (tool_call_id, tool) in &run.pending_calls {
                    if super::cron::run::is_delegating_tool(tool) {
                        continue;
                    }
                    let failure = restart_tool_failure();
                    self.append_recovery_direct(
                        session.meta.session_id,
                        Some(run.id),
                        super::event_origin("engine:recovery"),
                        Event::ToolCallTerminated {
                            termination: ToolCallTermination {
                                tool_call_id: *tool_call_id,
                                owner: self.tool_call_owner(
                                    session.meta.session_id,
                                    run.id,
                                    *tool_call_id,
                                )?,
                                outcome: ToolTerminationOutcome::Interrupted,
                                result: None,
                                error: Some(SafeToolError {
                                    code: failure.code.safe_code(),
                                    message: safe_error(&failure.message),
                                }),
                                presentation: None,
                            },
                        },
                    )?;
                }
            }
            for open in state.open_approvals() {
                let approval_run = open.run.ok_or(EngineError::ApprovalConflict)?;
                self.append_recovery_direct(
                    session.meta.session_id,
                    Some(approval_run),
                    super::event_origin("engine:recovery"),
                    Event::approval_finalized(
                        open.record.request.approval_id(),
                        cookie_agent_protocol::ApprovalFinalization::Cancelled {
                            reason_code: ApprovalReasonCode::PreparedCapabilityLost,
                        },
                    ),
                )?;
            }
        }
        for entry in self.inner.delegation_events.entries() {
            if entry.reservation.child_session_id == session_id
                && entry.request.resume_session_id.is_none()
            {
                self.ensure_delegated_context_seed_blocking(
                    session_id,
                    entry.reservation.invocation_id,
                    entry.request.seeded_context,
                )?;
                self.ensure_delegated_title_blocking(
                    session_id,
                    entry.reservation.invocation_id,
                    entry.request.title,
                )?;
            }
        }
        self.interrupt_delegation_accounting(session_id, &interrupted_runs)?;
        // A run a restart ended holds its root and leaves the agent a notice
        // (`docs/site/specs/restart-recovery.md` section 3), also when an
        // earlier adoption closed the run and failed before this.
        if reason == cookie_agent_protocol::RESTART_INTERRUPT_REASON
            && matches!(
                session.meta.origin,
                cookie_agent_protocol::SessionOrigin::Root
            )
        {
            self.recover_root_after_restart(
                session_id,
                cookie_agent_protocol::RestartHow::Crash,
                true,
            )?;
        }
        Ok(())
    }

    /// The latest run of `session` and how a daemon restart ended it, when
    /// one did and no run started since.
    pub(super) fn restart_hold_owed(
        &self,
        session_id: SessionId,
    ) -> Result<
        Option<(
            cookie_agent_protocol::RunId,
            cookie_agent_protocol::RestartHow,
            jiff::Timestamp,
        )>,
        EngineError,
    > {
        let session = self.inner.store.get(session_id)?;
        let Some(run) = session
            .log
            .state()
            .latest_run_started()
            .and_then(|started| started.run_id)
        else {
            return Ok(None);
        };
        let Some(ended) = session.runs.get(&run).and_then(|run| run.ended_seq) else {
            return Ok(None);
        };
        let Some(event) = session
            .log
            .history_range(ended..=ended)?
            .next()
            .transpose()?
        else {
            return Ok(None);
        };
        Ok(match &event.payload {
            Event::RunFinished { outcome } => {
                cookie_agent_protocol::restart_end(event.origin.as_ref(), outcome)
                    .map(|how| (run, how, event.timestamp))
            }
            _ => None,
        })
    }

    pub(super) fn recover_missing_delegation_children(
        &self,
        parent_session_id: SessionId,
    ) -> Result<(), EngineError> {
        for entry in self.inner.delegation_events.entries() {
            if entry.reservation.parent_session_id != parent_session_id
                || entry.terminal_status.is_some()
                || self
                    .inner
                    .store
                    .get(entry.reservation.child_session_id)
                    .is_ok()
            {
                continue;
            }
            let reason = safe_error("child_missing: child session was never created");
            let parent = self.inner.store.get(parent_session_id)?;
            let pending = parent
                .runs
                .get(&entry.reservation.parent_run_id)
                .and_then(|run| {
                    run.pending_calls
                        .get(&entry.reservation.parent_tool_call_id)
                })
                .is_some_and(|tool| super::cron::run::is_delegating_tool(tool));
            let teaser =
                self.finished_teaser(entry.reservation.invocation_id, SessionStatus::Failed);
            self.inner.delegation_events.mark_finished_with_reason(
                entry.reservation.invocation_id,
                SessionStatus::Failed,
                Some(reason),
                teaser,
            )?;
            if pending {
                self.terminate_tool_direct(
                    parent_session_id,
                    entry.reservation.parent_run_id,
                    entry.reservation.parent_tool_call_id,
                    ToolTerminationOutcome::Failed,
                    Some(delegate_failure_result(
                        Some(entry.reservation.child_session_id),
                        None,
                        "delegate child session was never created",
                    )),
                    Some(SafeToolError {
                        code: safe_code("child_missing"),
                        message: safe_error("delegate child session was never created"),
                    }),
                )?;
            }
        }
        Ok(())
    }

    pub(super) async fn resolve_interrupted_direct(
        &self,
        session_id: SessionId,
    ) -> Result<(), EngineError> {
        let session = self.inner.store.get(session_id)?;
        let state = session.log.state();
        for open in state.open_approvals() {
            let record = &open.record;
            let Some(run_id) = open.run else {
                continue;
            };
            // Resume is a liveness sweep, not a session-open ritual: a run
            // that is still Running owns live approvals being evaluated or
            // awaited, and finalizing them here would kill healthy work.
            if session
                .runs
                .get(&run_id)
                .is_some_and(|run| run.status == SessionStatus::Running)
            {
                continue;
            }
            self.append_direct(
                session_id,
                Some(run_id),
                super::event_origin("engine:recovery"),
                Event::approval_finalized(
                    record.request.approval_id(),
                    cookie_agent_protocol::ApprovalFinalization::Cancelled {
                        reason_code: ApprovalReasonCode::PreparedCapabilityLost,
                    },
                ),
            )?;
        }
        for run in session.runs.values().filter(|run| {
            matches!(
                run.status,
                SessionStatus::Interrupted | SessionStatus::Cancelled
            )
        }) {
            for (call, tool) in &run.pending_calls {
                if super::cron::run::is_delegating_tool(tool) {
                    let recovery_key = (session_id, run.id, *call);
                    if self
                        .inner
                        .delegation
                        .recovery_waiters
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .contains(&recovery_key)
                    {
                        continue;
                    }
                    let invocation = invocation_id(session_id, run.id, *call);
                    let Some(entry) = self.delegation_event_get(invocation).await? else {
                        self.terminate_tool_direct(
                            session_id,
                            run.id,
                            *call,
                            ToolTerminationOutcome::Interrupted,
                            Some(delegate_failure_result(
                                None,
                                None,
                                "delegate interrupted by daemon restart: no durable reservation",
                            )),
                            Some(SafeToolError {
                                code: safe_code("restart_interrupted"),
                                message: safe_error(
                                    "delegate reservation is missing after restart",
                                ),
                            }),
                        )?;
                        continue;
                    };
                    let child_id = entry.reservation.child_session_id;
                    if run.status == SessionStatus::Cancelled {
                        let result = cancelled_delegate_result_with_reason(
                            Some(child_id),
                            None,
                            "parent delegate run was cancelled",
                        );
                        self.terminate_tool_direct(
                            session_id,
                            run.id,
                            *call,
                            ToolTerminationOutcome::Cancelled,
                            Some(result),
                            Some(SafeToolError {
                                code: safe_code("parent_cancelled"),
                                message: safe_error("parent delegate run was cancelled"),
                            }),
                        )?;
                        continue;
                    }
                    let child = match self.inner.store.get(child_id) {
                        Ok(child) => child,
                        Err(_) => {
                            let teaser = self.finished_teaser(invocation, SessionStatus::Failed);
                            self.inner.delegation_events.mark_finished_with_reason(
                                invocation,
                                SessionStatus::Failed,
                                Some(safe_error(
                                    "child_missing: delegate child session is missing",
                                )),
                                teaser,
                            )?;
                            self.terminate_tool_direct(
                                session_id,
                                run.id,
                                *call,
                                ToolTerminationOutcome::Failed,
                                Some(delegate_failure_result(
                                    Some(child_id),
                                    None,
                                    "delegate child session is missing",
                                )),
                                Some(SafeToolError {
                                    code: safe_code("child_missing"),
                                    message: safe_error("delegate child session is missing"),
                                }),
                            )?;
                            continue;
                        }
                    };
                    if child.status == SessionStatus::Completed {
                        let teaser = self.finished_teaser(invocation, SessionStatus::Completed);
                        self.inner.delegation_events.mark_finished(
                            invocation,
                            SessionStatus::Completed,
                            teaser,
                        )?;
                        let result = completed_delegate_result(
                            &child,
                            entry.child_run_id,
                            self.subagent_preview_limits(),
                        );
                        self.terminate_tool_direct(
                            session_id,
                            run.id,
                            *call,
                            ToolTerminationOutcome::Completed,
                            Some(result),
                            None,
                        )?;
                    } else if child.status == SessionStatus::Cancelled {
                        let teaser = self.finished_teaser(invocation, SessionStatus::Cancelled);
                        self.inner.delegation_events.mark_finished(
                            invocation,
                            SessionStatus::Cancelled,
                            teaser,
                        )?;
                        let result = cancelled_delegate_result(
                            child_id,
                            child.meta.short_id.as_deref(),
                            None,
                        );
                        self.terminate_tool_direct(
                            session_id,
                            run.id,
                            *call,
                            ToolTerminationOutcome::Cancelled,
                            Some(result),
                            Some(SafeToolError {
                                code: safe_code("child_cancelled"),
                                message: safe_error("delegate child was cancelled"),
                            }),
                        )?;
                    } else if entry.child_run_id.is_none() {
                        self.inner
                            .delegation
                            .recovery_waiters
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .insert(recovery_key);
                        let child_run_id = match self.ensure_delegate_run(&entry, None).await {
                            Ok(run_id) => run_id,
                            Err(error) => {
                                self.inner
                                    .delegation
                                    .recovery_waiters
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                                    .remove(&recovery_key);
                                if is_delegation_event_append_failure(&error) {
                                    let _ = self.resolve_delegate_failure_if_pending_direct(
                                        session_id,
                                        run.id,
                                        *call,
                                        delegate_failure_result(
                                            Some(child_id),
                                            child.meta.short_id.as_deref(),
                                            "delegate run event confirmation failed",
                                        ),
                                    );
                                }
                                return Err(error);
                            }
                        };
                        let engine = self.clone();
                        let parent_run_id = run.id;
                        let tool_call_id = *call;
                        tokio::spawn(async move {
                            let result = engine
                                .await_delegate(DelegateHandle {
                                    invocation_id: entry.reservation.invocation_id,
                                    child_session_id: child_id,
                                    child_run_id: Some(child_run_id),
                                })
                                .await;
                            if let Ok(result) = result {
                                let _ = engine
                                    .submit_tool_result(
                                        session_id,
                                        parent_run_id,
                                        tool_call_id,
                                        Ok(result),
                                    )
                                    .await;
                            }
                            engine
                                .inner
                                .delegation
                                .recovery_waiters
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner())
                                .remove(&(session_id, parent_run_id, tool_call_id));
                        });
                    } else {
                        let teaser = self.finished_teaser(invocation, SessionStatus::Interrupted);
                        self.inner.delegation_events.mark_finished(
                            invocation,
                            SessionStatus::Interrupted,
                            teaser,
                        )?;
                        self.terminate_tool_direct(
                            session_id,
                            run.id,
                            *call,
                            ToolTerminationOutcome::Interrupted,
                            Some(delegate_failure_result(
                                Some(child_id),
                                child.meta.short_id.as_deref(),
                                "delegate child interrupted by daemon restart",
                            )),
                            Some(SafeToolError {
                                code: safe_code("child_interrupted"),
                                message: safe_error("delegate child interrupted by daemon restart"),
                            }),
                        )?;
                    }
                } else {
                    let failure = restart_tool_failure();
                    self.terminate_tool_direct(
                        session_id,
                        run.id,
                        *call,
                        ToolTerminationOutcome::Interrupted,
                        None,
                        Some(SafeToolError {
                            code: failure.code.safe_code(),
                            message: safe_error(&failure.message),
                        }),
                    )?;
                }
            }
        }
        Ok(())
    }
}

pub(crate) fn restart_tool_failure() -> ToolFailure {
    ToolFailure {
        partial_output: None,
        code: ToolCallFailureCode::PreparedCapabilityLost,
        message: "prepared capability lost during daemon restart".into(),
    }
}

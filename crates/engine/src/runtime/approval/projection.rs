use std::collections::HashMap;

use cookie_agent_protocol::{
    ApprovalDecisionSource, ApprovalFeedback, ApprovalFinalDecision, ApprovalFinalOutcome,
    ApprovalId, ApprovalInternalDecision, ApprovalInternalDecisionKind, ApprovalReasonCode,
    ApprovalRecord, ApprovalRequest, ApprovalRespondErrorCode, ApprovalRespondParams,
    ApprovalRespondResult, ApprovalStatus, ApprovalUserDecision, PermissionMode, PermissionRuleKey,
    ReviewerPermissionAttribution, RunId, SafeErrorMessage, SessionId, TreeApprovalGrant,
};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::reviewer_rule;

use crate::events::state::{apply_approval_event, approval_event_id, pending_record};
use crate::runtime::{
    ApprovalEvaluationTransition, ApprovalOutcome, ApprovalRespondFailure, ApprovalTerminal,
    Engine, EngineError, Event, PendingApproval, PreparedApprovalInvalidation, Refusal,
    ReviewOutcome,
    approval::flow::{
        PendingReview, approval_constraints, approval_deadline_exhausted, approval_evaluations,
        approval_expiry,
    },
    helpers::root_id,
};
use cookie_agent_runtime_api::PreparedExecutorCell;

const AUTO_APPROVE_N_REJECTION_FEEDBACK: &str = "rejected by auto-approve(N) mode";

impl Engine {
    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime) fn approval_evaluation_complete_direct(
        &self,
        session: SessionId,
        run: RunId,
        request: ApprovalRequest,
        executor: PreparedExecutorCell,
        mode_review: (PermissionMode, ReviewOutcome),
        proposal: Option<reviewer_rule::Proposal>,
        cancellation: &CancellationToken,
        stale: bool,
    ) -> Result<(ApprovalEvaluationTransition, Option<u64>), EngineError> {
        let mut evaluated_seq = None;
        let transition = self.approval_evaluation_complete_inner(
            session,
            run,
            request,
            executor,
            mode_review,
            proposal,
            cancellation,
            stale,
            &mut evaluated_seq,
        )?;
        Ok((transition, evaluated_seq))
    }

    /// [`Self::approval_evaluation_complete_direct`], noting in
    /// `evaluated_seq` where the log recorded a reviewer's verdict.
    #[allow(clippy::too_many_arguments)]
    fn approval_evaluation_complete_inner(
        &self,
        session: SessionId,
        run: RunId,
        request: ApprovalRequest,
        executor: PreparedExecutorCell,
        mode_review: (PermissionMode, ReviewOutcome),
        proposal: Option<reviewer_rule::Proposal>,
        cancellation: &CancellationToken,
        stale: bool,
        evaluated_seq: &mut Option<u64>,
    ) -> Result<ApprovalEvaluationTransition, EngineError> {
        let (permission_mode, review) = mode_review;
        let approval_id = request.approval_id();
        let log = self.inner.store.log(session)?;
        let Some((record, record_run)) = approval_with_run(&log, session, approval_id)? else {
            return Err(EngineError::ApprovalNotPending {
                session_id: session,
                approval_id,
            });
        };
        if record.status != ApprovalStatus::Pending || record_run != Some(run) {
            // The record was finalized (run cancel, resume sweep, capability
            // invalidation) while the internal approval agent was still
            // evaluating. Fold the durable terminal decision into the same
            // clean denial the terminal paths produce instead of surfacing a
            // raw invariant error in the tool result.
            if matches!(
                record.status,
                ApprovalStatus::Cancelled | ApprovalStatus::Expired
            ) {
                return Ok(ApprovalEvaluationTransition::Resolved(
                    approval_lost_outcome(&record),
                ));
            }
            return Err(EngineError::ApprovalNotPending {
                session_id: session,
                approval_id,
            });
        }
        let cancel = || {
            self.approval_terminal_direct(session, run, approval_id, ApprovalTerminal::Cancelled)?;
            Ok(ApprovalEvaluationTransition::Resolved(
                ApprovalOutcome::refused(Refusal::Cancelled),
            ))
        };
        if stale || cancellation.is_cancelled() {
            return cancel();
        }
        if approval_deadline_exhausted(approval_constraints(&request).expires_at) {
            self.approval_terminal_direct(session, run, approval_id, ApprovalTerminal::Expired)?;
            return Ok(ApprovalEvaluationTransition::Resolved(
                ApprovalOutcome::refused(Refusal::Expired),
            ));
        }

        // The caller holds permission_overlay_mutation for a proposal and
        // has rechecked the reviewed policy. A rejected rule must not change
        // the independent call verdict. If it is saved, the new epoch is the
        // one an escalated approval binds to below.
        if let Some(proposal) = proposal {
            let key = PermissionRuleKey {
                action: proposal.action,
                resource: proposal.resource,
                runtime: request.runtime_id().cloned(),
            };
            let overlay = self.prepare_session_allow_rule(
                session,
                &key,
                Some(ReviewerPermissionAttribution {
                    approval_id,
                    reason: proposal.reason,
                }),
            );
            if cancellation.is_cancelled() {
                return cancel();
            }
            match overlay {
                Ok(overlay) => {
                    self.inner.store.update_settings(session, |settings| {
                        settings.permission_overlay = overlay
                    })?;
                }
                Err(EngineError::Permission(_)) => {}
                Err(error) => return Err(error),
            }
        }
        let overlay_epoch = self.inner.store.get(session)?.settings().overlay_revision;

        let source = ApprovalDecisionSource::InternalAgent;
        let reviewed = matches!(review, ReviewOutcome::Verdict { .. });
        let (decision, reason_code, rationale) = match review {
            ReviewOutcome::Verdict {
                decision: ApprovalInternalDecisionKind::Allow,
                reason,
            } => (
                ApprovalInternalDecisionKind::Allow,
                ApprovalReasonCode::InternalAgentAllowed,
                reason,
            ),
            ReviewOutcome::Verdict {
                decision: ApprovalInternalDecisionKind::Deny,
                reason,
            } => (
                ApprovalInternalDecisionKind::Deny,
                ApprovalReasonCode::InternalAgentDenied,
                reason,
            ),
            ReviewOutcome::Verdict {
                decision: ApprovalInternalDecisionKind::Ask | ApprovalInternalDecisionKind::Escalate,
                reason,
            } => (
                ApprovalInternalDecisionKind::Escalate,
                ApprovalReasonCode::Escalated,
                reason,
            ),
            ReviewOutcome::Unreviewed => (
                ApprovalInternalDecisionKind::Escalate,
                ApprovalReasonCode::Escalated,
                None,
            ),
            ReviewOutcome::Failed => (
                ApprovalInternalDecisionKind::Escalate,
                ApprovalReasonCode::InternalAgentFailed,
                None,
            ),
        };
        let reviewer_failed = reason_code == ApprovalReasonCode::InternalAgentFailed;
        let pending_review = if reviewer_failed {
            PendingReview::Failed
        } else if reviewed {
            PendingReview::Escalated
        } else {
            PendingReview::Unreviewed
        };
        let denial_reason = rationale.clone();
        let evaluated = self.append_direct_record(
            session,
            Some(run),
            crate::runtime::event_origin("engine:approvals"),
            Event::approval_step(
                approval_id,
                cookie_agent_protocol::ApprovalStep::Evaluated {
                    decision: ApprovalInternalDecision {
                        decision,
                        source,
                        reason_code,
                        evaluations: approval_evaluations(&request),
                        rationale: rationale.clone(),
                    },
                },
            ),
        )?;
        if reviewed {
            *evaluated_seq = Some(evaluated.seq);
        }
        if matches!(
            decision,
            ApprovalInternalDecisionKind::Allow | ApprovalInternalDecisionKind::Deny
        ) {
            let approved = decision == ApprovalInternalDecisionKind::Allow;
            self.append_direct(
                session,
                Some(run),
                crate::runtime::event_origin("engine:approvals"),
                Event::approval_finalized(
                    approval_id,
                    cookie_agent_protocol::ApprovalFinalization::Decided {
                        decision: ApprovalFinalDecision {
                            outcome: if approved {
                                ApprovalFinalOutcome::Approved
                            } else {
                                ApprovalFinalOutcome::Rejected
                            },
                            source,
                            reason_code,
                            feedback: None,
                            tree_grant_id: None,
                        },
                    },
                ),
            )?;
            return Ok(ApprovalEvaluationTransition::Resolved(if approved {
                ApprovalOutcome::approved()
            } else {
                ApprovalOutcome::refused(Refusal::Reviewer {
                    reason: denial_reason,
                })
            }));
        }

        let mode_resolution = match permission_mode {
            PermissionMode::AutoApproveN => Some((
                ApprovalFinalOutcome::Rejected,
                ApprovalReasonCode::AutoApproveNRejected,
                Some(AUTO_APPROVE_N_REJECTION_FEEDBACK),
            )),
            // A failed review is never approved for the user: it is
            // theirs, as in `auto_approve`.
            PermissionMode::AutoApproveY if !reviewer_failed => Some((
                ApprovalFinalOutcome::Approved,
                ApprovalReasonCode::AutoApproveYApproved,
                None,
            )),
            PermissionMode::AutoApproveY | PermissionMode::AutoApprove | PermissionMode::Ask => {
                None
            }
            PermissionMode::Yolo => unreachable!("yolo approvals resolve before evaluation"),
        };
        if let Some((outcome, reason_code, feedback)) = mode_resolution {
            self.append_direct(
                session,
                Some(run),
                crate::runtime::event_origin("engine:approvals"),
                Event::approval_finalized(
                    approval_id,
                    cookie_agent_protocol::ApprovalFinalization::Decided {
                        decision: ApprovalFinalDecision {
                            outcome,
                            source: ApprovalDecisionSource::PermissionMode,
                            reason_code,
                            feedback: feedback.map(|message| ApprovalFeedback {
                                message: SafeErrorMessage::new(message)
                                    .expect("static permission mode feedback is safe"),
                            }),
                            tree_grant_id: None,
                        },
                    },
                ),
            )?;
            return Ok(ApprovalEvaluationTransition::Resolved(mode_outcome(
                outcome,
            )));
        }

        // The user's window starts now: the reviewer's time never comes
        // out of it (approval reviewer spec section 10, b).
        let expires_at = approval_constraints(&request)
            .expires_at
            .or_else(|| approval_expiry(self.inner.config.load().runtime.approval.window()));
        self.append_direct(
            session,
            Some(run),
            crate::runtime::event_origin("engine:approvals"),
            Event::approval_step(
                approval_id,
                cookie_agent_protocol::ApprovalStep::Escalated {
                    reason_code: ApprovalReasonCode::Escalated,
                    expires_at,
                },
            ),
        )?;
        self.signal_approval_needs_you(session, &request, expires_at);
        let (sender, receiver) = oneshot::channel();
        let replaced = self
            .inner
            .approvals
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(
                (session, approval_id),
                PendingApproval {
                    sender,
                    executor,
                    permission_overlay_epoch: overlay_epoch,
                    review: pending_review,
                },
            );
        if replaced.is_some() {
            return Err(EngineError::ApprovalConflict);
        }
        #[cfg(test)]
        self.inner.test_hooks.pending_approval_ready.notify_one();
        Ok(ApprovalEvaluationTransition::Escalated {
            receiver,
            expires_at,
        })
    }

    pub(in crate::runtime) fn approval_respond_direct(
        &self,
        params: ApprovalRespondParams,
    ) -> Result<ApprovalRespondResult, EngineError> {
        let projection = self.inner.store.get(params.session)?;
        let state = projection.log.state();
        if let Some(recorded) = state.response(&params.client_response_id) {
            let (recorded_approval_id, recorded_decision, recorded_feedback) =
                (recorded.approval_id, recorded.decision, &recorded.feedback);
            let Some((request, _)) =
                approval_with_run(&projection.log, params.session, recorded_approval_id)?
            else {
                return Err(approval_response_failure(
                    &params,
                    ApprovalRespondErrorCode::ApprovalNotFound,
                    None,
                ));
            };
            if recorded_approval_id != params.approval_id
                || recorded_decision != params.decision
                || *recorded_feedback != params.feedback
                || recorded.agent_option != params.agent_option
                || recorded.session_rule != params.session_rule
                || approval_request_revision(&request.request) != params.request_revision
                || request.request.operation_fingerprint() != &params.operation_fingerprint
            {
                return Err(approval_response_failure(
                    &params,
                    ApprovalRespondErrorCode::IdempotencyConflict,
                    Some(&request),
                ));
            }
            return Ok(ApprovalRespondResult {
                client_response_id: params.client_response_id,
                approval: request,
            });
        }

        let Some((record, record_run)) =
            approval_with_run(&projection.log, params.session, params.approval_id)?
        else {
            return Err(approval_response_failure(
                &params,
                ApprovalRespondErrorCode::ApprovalNotFound,
                None,
            ));
        };
        if !matches!(
            record.status,
            ApprovalStatus::Pending | ApprovalStatus::Escalated
        ) {
            return Err(approval_response_failure(
                &params,
                ApprovalRespondErrorCode::ApprovalNotPending,
                Some(&record),
            ));
        }
        let run_id = record_run.ok_or(EngineError::ApprovalConflict)?;
        if approval_deadline_exhausted(approval_constraints(&record.request).expires_at) {
            self.approval_terminal_direct(
                params.session,
                run_id,
                params.approval_id,
                ApprovalTerminal::Expired,
            )?;
            let current = approval_with_run(
                &self.inner.store.get(params.session)?.log,
                params.session,
                params.approval_id,
            )?
            .map(|(record, _)| record);
            return Err(approval_response_failure(
                &params,
                ApprovalRespondErrorCode::ApprovalNotPending,
                current.as_ref(),
            ));
        }
        if record.status != ApprovalStatus::Escalated {
            return Err(approval_response_failure(
                &params,
                ApprovalRespondErrorCode::ApprovalNotPending,
                Some(&record),
            ));
        }
        if approval_request_revision(&record.request) != params.request_revision {
            return Err(approval_response_failure(
                &params,
                ApprovalRespondErrorCode::ApprovalRevisionConflict,
                Some(&record),
            ));
        }
        if record.request.operation_fingerprint() != &params.operation_fingerprint {
            return Err(approval_response_failure(
                &params,
                ApprovalRespondErrorCode::OperationFingerprintMismatch,
                Some(&record),
            ));
        }
        // An agent's option must be one it offered, approving with an
        // approval and rejecting with a rejection.
        let option_agrees = params.agent_option.as_ref().is_none_or(|chosen| {
            record
                .request
                .agent_options()
                .iter()
                .find(|option| &option.option_id == chosen)
                .is_some_and(|option| {
                    option.kind.allows() == (params.decision == ApprovalUserDecision::ApproveOnce)
                })
        });
        let allowed = option_agrees
            && match params.decision {
                ApprovalUserDecision::ApproveOnce => {
                    approval_constraints(&record.request).allow_once
                }
                ApprovalUserDecision::ApproveTree => {
                    approval_constraints(&record.request).allow_tree_grant
                }
                ApprovalUserDecision::Reject => true,
                ApprovalUserDecision::Cancel => approval_constraints(&record.request).cancellable,
            };
        if !allowed {
            return Err(approval_response_failure(
                &params,
                ApprovalRespondErrorCode::DecisionNotAllowed,
                Some(&record),
            ));
        }
        if let Some(key) = &params.session_rule
            && (params.decision != ApprovalUserDecision::ApproveOnce
                || !record.request.agent_options().is_empty()
                || params.agent_option.is_some()
                || params.feedback.is_some()
                || record
                    .request
                    .constraints()
                    .suggested_session_rules
                    .is_empty()
                || key.runtime.as_ref() != record.request.runtime_id())
        {
            return Err(approval_response_failure(
                &params,
                ApprovalRespondErrorCode::DecisionNotAllowed,
                Some(&record),
            ));
        }
        if params.decision == ApprovalUserDecision::ApproveTree || params.session_rule.is_some() {
            let pending_epoch = self
                .inner
                .approvals
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(&(params.session, params.approval_id))
                .map(|pending| pending.permission_overlay_epoch)
                .ok_or_else(|| {
                    approval_response_failure(
                        &params,
                        ApprovalRespondErrorCode::ApprovalNotPending,
                        Some(&record),
                    )
                })?;
            if pending_epoch != projection.settings().overlay_revision {
                return Err(approval_response_failure(
                    &params,
                    ApprovalRespondErrorCode::OperationChanged,
                    Some(&record),
                ));
            }
        }
        // Validate the editable rule before consuming the response ID or
        // approving the call. Fold its full resulting overlay from the same
        // durable event as the user's decision.
        let permission_overlay = params
            .session_rule
            .as_ref()
            .map(|key| self.prepare_session_allow_rule(params.session, key, None))
            .transpose()?;
        if permission_overlay.is_some()
            && self
                .active_run_in(params.session, run_id)
                .map_or(true, |active| active.cancellation.is_cancelled())
        {
            return Err(approval_response_failure(
                &params,
                ApprovalRespondErrorCode::ApprovalNotPending,
                Some(&record),
            ));
        }
        // The session rule the answer saves is the session's from now on
        // (`docs/site/specs/session-setup.md` section 4.2); the answer's
        // record names it too.
        if let Some(overlay) = &permission_overlay {
            self.inner
                .store
                .update_settings(params.session, |settings| {
                    settings.permission_overlay = overlay.clone();
                })?;
        }
        // The user's answer is acknowledged once written; its sync runs in
        // the background (store locks and durability, decision 10).
        self.append_acknowledged_direct(
            params.session,
            Some(run_id),
            crate::runtime::event_origin("user"),
            Event::approval_step(
                params.approval_id,
                cookie_agent_protocol::ApprovalStep::UserDecision {
                    client_response_id: params.client_response_id.clone(),
                    decision: params.decision,
                    feedback: params.feedback.clone(),
                    agent_option: params.agent_option.clone(),
                    session_rule: params.session_rule.clone(),
                    permission_overlay,
                },
            ),
        )?;
        let root = root_id(&projection.meta.origin, params.session);
        let grant = if params.decision == ApprovalUserDecision::ApproveTree {
            let grant = TreeApprovalGrant {
                grant_id: cookie_agent_protocol::TreeApprovalGrantId::new_v7(),
                root_session_id: root,
                approval_id: params.approval_id,
                operation_fingerprint: record.request.operation_fingerprint().clone(),
                capabilities: record.request.operation().capabilities().to_vec(),
                resources: record.request.operation().resources().to_vec(),
                created_at: jiff::Timestamp::now(),
                runtime_id: record.request.runtime_id().cloned(),
            };
            grant
                .validate()
                .map_err(|_| EngineError::ApprovalConflict)?;
            Some(grant)
        } else {
            None
        };
        if let Some(grant) = &grant {
            // The root's settings hold the tree's grants.
            self.inner.store.commit_tree_grant(grant.clone())?;
            self.inner.approvals.store.grant(grant.clone());
        }
        let (outcome, reason_code, approved) = match params.decision {
            ApprovalUserDecision::ApproveOnce => (
                ApprovalFinalOutcome::Approved,
                ApprovalReasonCode::UserApprovedOnce,
                true,
            ),
            ApprovalUserDecision::ApproveTree => (
                ApprovalFinalOutcome::Approved,
                ApprovalReasonCode::UserApprovedTree,
                true,
            ),
            ApprovalUserDecision::Reject => (
                ApprovalFinalOutcome::Rejected,
                ApprovalReasonCode::UserRejected,
                false,
            ),
            ApprovalUserDecision::Cancel => (
                ApprovalFinalOutcome::Cancelled,
                ApprovalReasonCode::UserCancelled,
                false,
            ),
        };
        self.append_acknowledged_direct(
            params.session,
            Some(run_id),
            crate::runtime::event_origin("engine:approvals"),
            Event::approval_finalized(
                params.approval_id,
                cookie_agent_protocol::ApprovalFinalization::Decided {
                    decision: ApprovalFinalDecision {
                        outcome,
                        source: ApprovalDecisionSource::User,
                        reason_code,
                        feedback: params.feedback.clone(),
                        tree_grant_id: grant.as_ref().map(|grant| grant.grant_id),
                    },
                },
            ),
        )?;
        if let Some(pending) = self
            .inner
            .approvals
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&(params.session, params.approval_id))
        {
            let _ = pending.sender.send(if approved {
                ApprovalOutcome::approved()
            } else {
                ApprovalOutcome::refused(Refusal::User {
                    note: params
                        .feedback
                        .as_ref()
                        .map(|feedback| feedback.message.to_string()),
                })
            });
        }
        let (approval, _) = approval_with_run(
            &self.inner.store.get(params.session)?.log,
            params.session,
            params.approval_id,
        )?
        .ok_or(EngineError::ApprovalConflict)?;
        Ok(ApprovalRespondResult {
            client_response_id: params.client_response_id,
            approval,
        })
    }

    pub(in crate::runtime) fn approval_capability_invalid_direct(
        &self,
        params: ApprovalRespondParams,
        invalidation: PreparedApprovalInvalidation,
    ) -> Result<ApprovalRespondResult, EngineError> {
        let projection = self.inner.store.get(params.session)?;
        if projection
            .log
            .state()
            .response(&params.client_response_id)
            .is_some()
        {
            return self.approval_respond_direct(params);
        }
        let Some((record, record_run)) =
            approval_with_run(&projection.log, params.session, params.approval_id)?
        else {
            return Err(approval_response_failure(
                &params,
                ApprovalRespondErrorCode::ApprovalNotFound,
                None,
            ));
        };
        if record.status != ApprovalStatus::Escalated {
            return Err(approval_response_failure(
                &params,
                ApprovalRespondErrorCode::ApprovalNotPending,
                Some(&record),
            ));
        }
        if approval_request_revision(&record.request) != params.request_revision {
            return Err(approval_response_failure(
                &params,
                ApprovalRespondErrorCode::ApprovalRevisionConflict,
                Some(&record),
            ));
        }
        if record.request.operation_fingerprint() != &params.operation_fingerprint {
            return Err(approval_response_failure(
                &params,
                ApprovalRespondErrorCode::OperationFingerprintMismatch,
                Some(&record),
            ));
        }
        let run_id = record_run.ok_or(EngineError::ApprovalConflict)?;
        let reason_code = match invalidation {
            PreparedApprovalInvalidation::OperationChanged => ApprovalReasonCode::OperationChanged,
            PreparedApprovalInvalidation::PreparedCapabilityLost => {
                ApprovalReasonCode::PreparedCapabilityLost
            }
        };
        self.append_direct(
            params.session,
            Some(run_id),
            crate::runtime::event_origin("engine:approvals"),
            Event::approval_finalized(
                params.approval_id,
                cookie_agent_protocol::ApprovalFinalization::Cancelled { reason_code },
            ),
        )?;
        if let Some(pending) = self
            .inner
            .approvals
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&(params.session, params.approval_id))
        {
            let _ = pending
                .sender
                .send(ApprovalOutcome::refused(match invalidation {
                    PreparedApprovalInvalidation::OperationChanged => Refusal::OperationChanged,
                    PreparedApprovalInvalidation::PreparedCapabilityLost => Refusal::CapabilityLost,
                }));
        }
        let current = approval_with_run(
            &self.inner.store.get(params.session)?.log,
            params.session,
            params.approval_id,
        )?
        .map(|(record, _)| record);
        Err(approval_response_failure(
            &params,
            ApprovalRespondErrorCode::OperationChanged,
            current.as_ref(),
        ))
    }

    pub(in crate::runtime) fn approval_terminal_direct(
        &self,
        session: SessionId,
        run: RunId,
        approval_id: ApprovalId,
        terminal: ApprovalTerminal,
    ) -> Result<bool, EngineError> {
        let log = self.inner.store.log(session)?;
        let Some((record, record_run)) = approval_with_run(&log, session, approval_id)? else {
            return Ok(false);
        };
        if !matches!(
            record.status,
            ApprovalStatus::Pending | ApprovalStatus::Escalated
        ) || record_run != Some(run)
        {
            // Another path already finalized this record (user cancel on the
            // RPC racing a terminal sweep, revert, recovery). An escalated
            // waiter may still be parked on the responder: drain and wake it
            // so the tool's select! can never hang on a dead approval.
            self.drain_approval_waiter(session, approval_id, terminal);
            return Ok(false);
        }
        let reason_code = match terminal {
            ApprovalTerminal::Cancelled => ApprovalReasonCode::RequestCancelled,
            ApprovalTerminal::Expired => ApprovalReasonCode::ApprovalExpired,
        };
        self.append_direct(
            session,
            Some(run),
            crate::runtime::event_origin("engine:approvals"),
            Event::approval_finalized(
                approval_id,
                cookie_agent_protocol::ApprovalFinalization::Cancelled { reason_code },
            ),
        )?;
        self.drain_approval_waiter(session, approval_id, terminal);
        Ok(true)
    }

    /// Decides `approval_id`, waiting on the user in `session`, as the
    /// tree's new permission `mode` decides an escalation (approval
    /// reviewer spec section 10g): `auto_approve_y` approves one the
    /// reviewer left to the user, and `auto_approve_n` rejects one the
    /// reviewer looked at. One no reviewer looked at stays with the user,
    /// as does every one under `ask` and `yolo`, and an ACP agent's. Returns whether it was decided. Called on the session
    /// actor.
    pub(in crate::runtime) fn approval_mode_changed_direct(
        &self,
        session: SessionId,
        approval_id: ApprovalId,
        mode: PermissionMode,
    ) -> Result<bool, EngineError> {
        let Some(review) = self
            .inner
            .approvals
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&(session, approval_id))
            .map(|pending| pending.review)
        else {
            return Ok(false);
        };
        // `yolo` applies to the next call only: what waits on the user was
        // put to them, and stays theirs.
        let resolution = match (mode, review) {
            (PermissionMode::AutoApproveY, PendingReview::Escalated) => (
                ApprovalFinalOutcome::Approved,
                ApprovalReasonCode::AutoApproveYApproved,
                None,
            ),
            (PermissionMode::AutoApproveN, PendingReview::Escalated | PendingReview::Failed) => (
                ApprovalFinalOutcome::Rejected,
                ApprovalReasonCode::AutoApproveNRejected,
                Some(AUTO_APPROVE_N_REJECTION_FEEDBACK),
            ),
            _ => return Ok(false),
        };
        let log = self.inner.store.log(session)?;
        let Some((record, Some(run))) = approval_with_run(&log, session, approval_id)? else {
            return Ok(false);
        };
        if record.status != ApprovalStatus::Escalated
            || self.active_run_in(session, run).map_or(true, |active| {
                active.cancellation.is_cancelled() || active.policy.acp_agent().is_some()
            })
        {
            return Ok(false);
        }
        let (outcome, reason_code, feedback) = resolution;
        self.append_direct(
            session,
            Some(run),
            crate::runtime::event_origin("engine:approvals"),
            Event::approval_finalized(
                approval_id,
                cookie_agent_protocol::ApprovalFinalization::Decided {
                    decision: ApprovalFinalDecision {
                        outcome,
                        source: ApprovalDecisionSource::PermissionMode,
                        reason_code,
                        feedback: feedback.map(|message| ApprovalFeedback {
                            message: SafeErrorMessage::new(message)
                                .expect("static permission mode feedback is safe"),
                        }),
                        tree_grant_id: None,
                    },
                },
            ),
        )?;
        if let Some(pending) = self
            .inner
            .approvals
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&(session, approval_id))
        {
            let _ = pending.sender.send(mode_outcome(outcome));
        }
        Ok(true)
    }

    fn drain_approval_waiter(
        &self,
        session: SessionId,
        approval_id: ApprovalId,
        terminal: ApprovalTerminal,
    ) {
        if let Some(pending) = self
            .inner
            .approvals
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&(session, approval_id))
        {
            let _ = pending.sender.send(approval_terminal_outcome(terminal));
        }
    }
}

/// The outcome of a call the permission mode decided.
fn mode_outcome(outcome: ApprovalFinalOutcome) -> ApprovalOutcome {
    if outcome == ApprovalFinalOutcome::Approved {
        ApprovalOutcome::approved()
    } else {
        ApprovalOutcome::refused(Refusal::PermissionMode)
    }
}

fn approval_terminal_outcome(terminal: ApprovalTerminal) -> ApprovalOutcome {
    ApprovalOutcome::refused(match terminal {
        ApprovalTerminal::Cancelled => Refusal::Cancelled,
        ApprovalTerminal::Expired => Refusal::Expired,
    })
}

fn approval_lost_outcome(record: &ApprovalRecord) -> ApprovalOutcome {
    let reason_code = record
        .final_decision
        .as_ref()
        .map(|decision| decision.reason_code);
    ApprovalOutcome::refused(match reason_code {
        Some(ApprovalReasonCode::RequestCancelled) => Refusal::Cancelled,
        Some(ApprovalReasonCode::ApprovalExpired) => Refusal::Expired,
        _ => Refusal::Interrupted,
    })
}

pub(in crate::runtime) fn approval_response_failure(
    params: &ApprovalRespondParams,
    code: ApprovalRespondErrorCode,
    current: Option<&ApprovalRecord>,
) -> EngineError {
    EngineError::ApprovalResponse(Box::new(ApprovalRespondFailure {
        code,
        session_id: params.session,
        approval_id: params.approval_id,
        client_response_id: params.client_response_id.to_string(),
        current_status: current.map(|record| record.status),
        current_revision: current.map(|record| approval_request_revision(&record.request)),
        current_expires_at: current
            .and_then(|record| approval_constraints(&record.request).expires_at),
        current_operation_fingerprint: current
            .map(|record| record.request.operation_fingerprint().clone()),
    }))
}

pub(in crate::runtime) fn approval_request_revision(request: &ApprovalRequest) -> u64 {
    request.revision()
}

pub(crate) fn approval_records(
    session_id: SessionId,
    log: &crate::events::EventLog,
) -> Result<HashMap<ApprovalId, ApprovalRecord>, crate::events::EventLogError> {
    let mut records = HashMap::<ApprovalId, ApprovalRecord>::new();
    for envelope in log.history()? {
        let envelope = envelope?;
        if let Event::ApprovalRequested { request } = &envelope.payload {
            records.insert(request.approval_id(), pending_record(session_id, request));
        } else if let Some(approval_id) = approval_event_id(&envelope.payload)
            && let Some(record) = records.get_mut(&approval_id)
        {
            apply_approval_event(record, &envelope.payload);
        }
    }
    Ok(records)
}

/// The record of `approval_id` and the run that asked: folded while it is open
/// and as it settles, and a pass over the log for one that settled earlier.
pub(crate) fn approval_with_run(
    log: &crate::events::EventLog,
    session_id: SessionId,
    approval_id: ApprovalId,
) -> Result<Option<(ApprovalRecord, Option<RunId>)>, crate::events::EventLogError> {
    let state = log.state();
    if let Some(known) = state
        .open_approval(approval_id)
        .or_else(|| state.settled_approval(approval_id))
    {
        return Ok(Some((known.record.clone(), known.run)));
    }
    let mut found = None::<(ApprovalRecord, Option<RunId>)>;
    for envelope in log.history()? {
        let envelope = envelope?;
        match &envelope.payload {
            Event::ApprovalRequested { request } if request.approval_id() == approval_id => {
                // The run of the first request, as a repeat keeps it.
                let run = found.as_ref().map_or(envelope.run_id, |(_, run)| *run);
                found = Some((pending_record(session_id, request), run));
            }
            payload => {
                if let Some((record, _)) = found.as_mut()
                    && approval_event_id(payload) == Some(approval_id)
                {
                    apply_approval_event(record, payload);
                }
            }
        }
    }
    Ok(found)
}

/// The model-facing text of a denied tool call. `source` names who refused
/// it: `policy`, `model` (a model-requested approval the user refused), or
/// `approval_reviewer`. Model history reads it back.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::runtime) struct DeniedToolFailure {
    kind: String,
    source: String,
    reason: String,
    feedback: Option<String>,
}

/// What the model reads for a call a permission rule denies: the action and
/// resource denied, the rule that denies it, that calling again is denied
/// too, and what would let it through (`AGENTS.md`, tool results, rule 19).
pub(in crate::runtime) fn policy_denial_text(
    evaluations: &[cookie_agent_protocol::ApprovalEvaluation],
) -> String {
    let Some(denied) = evaluations
        .iter()
        .find(|evaluation| evaluation.effect == cookie_agent_protocol::PermissionEffect::Deny)
    else {
        return "A permission rule denies this call, so it did not run, and calling it again \
                will be denied too. Do the task another way, or ask the user to change their \
                permission rules."
            .to_owned();
    };
    let action = denied.trace.action.as_str();
    let what = if denied.trace.normalized_resource
        == crate::permissions::UNSCOPED_PERMISSION_RESOURCE_DISPLAY
    {
        format!("`{action}`")
    } else {
        format!("`{action}` for `{}`", denied.trace.normalized_resource)
    };
    let rules = denied
        .trace
        .candidates
        .iter()
        .filter(|rule| rule.effect == cookie_agent_protocol::PermissionEffect::Deny)
        .map(|rule| {
            let layer = match rule.source_layer.as_str() {
                "session_overlay" => "this session's rules",
                "agent_document" => "the agent's permissions",
                "default" => "cookie's default rules",
                other => other,
            };
            match &rule.runtime {
                Some(runtime) => format!(
                    "`{}@{runtime}: {}` in {layer}",
                    rule.action.as_str(),
                    rule.resource.as_str()
                ),
                None => format!(
                    "`{}: {}` in {layer}",
                    rule.action.as_str(),
                    rule.resource.as_str()
                ),
            }
        })
        .collect::<Vec<_>>();
    let by = if rules.is_empty() {
        String::new()
    } else {
        format!(" (the deny rule {})", rules.join(", "))
    };
    format!(
        "A permission rule denies {what}{by}, so this call did not run, and calling it again \
         will be denied too. Do the task another way, or ask the user to allow it in their \
         permission rules."
    )
}

pub(in crate::runtime) fn denied_tool_failure(
    source: &str,
    reason: impl Into<String>,
    feedback: Option<String>,
) -> String {
    serde_json::to_string(&DeniedToolFailure {
        kind: "tool_denied".into(),
        source: source.to_owned(),
        reason: reason.into(),
        feedback,
    })
    .expect("denied tool failure serializes")
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use cookie_agent_protocol::{
        ApprovalBoundary, ApprovalEvaluation, ApprovalResourceSource, ApprovalTrigger,
        DecisionTrace, OperationFingerprint, PreparedApprovalResource, StoredEvent, ToolCallId,
        ToolTerminationOutcome,
    };

    use super::*;

    fn test_record(
        status: ApprovalStatus,
        final_decision: Option<ApprovalFinalDecision>,
    ) -> ApprovalRecord {
        let binding = cookie_agent_protocol::PreparedResourceDigest::from_canonical_binding_bytes(
            b"projection-test-binding",
        );
        let resource = PreparedApprovalResource {
            capability: cookie_agent_protocol::PermissionAction::BASH,
            canonical: cookie_agent_protocol::PreparedResourceIdentity::new("command:test")
                .expect("prepared resource identity"),
            binding_digest: binding.clone(),
            binding_lifetime: cookie_agent_protocol::PreparedBindingLifetime::RestartStable,
            boundary: ApprovalBoundary::Exact,
            source: ApprovalResourceSource::PrimaryOperation,
        };
        let operation = cookie_agent_protocol::PreparedOperationIdentity::new(
            cookie_agent_protocol::Sha256Digest::of_bytes(b"projection-test-args"),
            vec![cookie_agent_protocol::ApprovalCapability {
                action: cookie_agent_protocol::PermissionAction::BASH,
                operation: cookie_agent_protocol::PreparedCapabilityOperation::new("bash:execute")
                    .expect("capability"),
            }],
            vec![resource],
            cookie_agent_protocol::Sha256Digest::of_bytes(b"projection-test-context"),
        )
        .expect("prepared operation");
        let request = ApprovalRequest::new(
            ApprovalId::new_v7(),
            1,
            cookie_agent_protocol::ToolCallId::new_v7(),
            ApprovalTrigger::PermissionPolicy,
            operation,
            vec![ApprovalEvaluation {
                resource_digest: binding,
                effect: cookie_agent_protocol::PermissionEffect::Ask,
                trace: DecisionTrace {
                    action: cookie_agent_protocol::PermissionAction::BASH,
                    normalized_resource: "command:test".into(),
                    candidates: Vec::new(),
                    effect: cookie_agent_protocol::PermissionEffect::Ask,
                    precedence_reason: "projection-test".into(),
                },
            }],
            cookie_agent_protocol::ApprovalConstraints {
                allow_once: true,
                allow_tree_grant: true,
                cancellable: true,
                expires_at: None,
                suggested_session_rules: Vec::new(),
            },
        )
        .expect("approval request");
        ApprovalRecord {
            session_id: SessionId::new_v7(),
            request,
            status,
            internal_decision: None,
            user_decision: None,
            final_decision,
        }
    }

    fn system_final(reason_code: ApprovalReasonCode) -> Option<ApprovalFinalDecision> {
        Some(ApprovalFinalDecision {
            outcome: ApprovalFinalOutcome::Cancelled,
            source: ApprovalDecisionSource::System,
            reason_code,
            feedback: None,
            tree_grant_id: None,
        })
    }

    fn refusal(record: &ApprovalRecord) -> Refusal {
        let outcome = approval_lost_outcome(record);
        assert!(!outcome.approved);
        outcome.refusal.expect("a lost approval is a refusal")
    }

    #[test]
    fn lost_approval_outcome_is_a_denial_keyed_on_reason_code() {
        assert!(matches!(
            refusal(&test_record(
                ApprovalStatus::Cancelled,
                system_final(ApprovalReasonCode::RequestCancelled),
            )),
            Refusal::Cancelled
        ));
        assert!(matches!(
            refusal(&test_record(
                ApprovalStatus::Cancelled,
                system_final(ApprovalReasonCode::PreparedCapabilityLost),
            )),
            Refusal::Interrupted
        ));
        assert!(matches!(
            refusal(&test_record(
                ApprovalStatus::Expired,
                Some(ApprovalFinalDecision {
                    outcome: ApprovalFinalOutcome::Expired,
                    source: ApprovalDecisionSource::System,
                    reason_code: ApprovalReasonCode::ApprovalExpired,
                    feedback: None,
                    tree_grant_id: None,
                }),
            )),
            Refusal::Expired
        ));
        // A cancellation event without its finalization must still produce a
        // denial instead of surfacing the raw invariant error.
        assert!(matches!(
            refusal(&test_record(ApprovalStatus::Cancelled, None)),
            Refusal::Interrupted
        ));
    }

    #[test]
    fn terminal_outcomes_are_refusals_of_their_own_cause() {
        let cancelled = approval_terminal_outcome(ApprovalTerminal::Cancelled);
        assert!(!cancelled.approved);
        assert!(matches!(cancelled.refusal, Some(Refusal::Cancelled)));
        let expired = approval_terminal_outcome(ApprovalTerminal::Expired);
        assert!(!expired.approved);
        assert!(matches!(expired.refusal, Some(Refusal::Expired)));
    }

    /// Only the user's own refusal tells the model the user refused, and
    /// every refusal carries a code that says the call was not permitted,
    /// or what changed under it.
    #[test]
    fn each_refusal_reads_as_its_own_cause() {
        let denial = |refusal: Refusal| {
            let failure = ApprovalOutcome::refused(refusal).denial("policy");
            let denied: serde_json::Value =
                serde_json::from_str(&failure.message).expect("denial JSON");
            (
                failure.code.safe_code().as_str().to_owned(),
                denied["source"].as_str().unwrap_or_default().to_owned(),
                denied["reason"].as_str().unwrap_or_default().to_owned(),
            )
        };
        let (code, source, user) = denial(Refusal::User {
            note: Some("not on main".into()),
        });
        assert_eq!(
            (code.as_str(), source.as_str()),
            ("permission_denied", "policy")
        );
        assert!(user.contains("not on main"), "{user}");
        let causes = [
            Refusal::Cancelled,
            Refusal::Expired,
            Refusal::Interrupted,
            Refusal::RulesChanged,
            Refusal::PermissionMode,
            Refusal::DoomLoop { repetitions: 4 },
        ];
        let mut texts = vec![user.clone()];
        for cause in causes {
            let (code, _, reason) = denial(cause);
            assert_eq!(code, "permission_denied");
            assert!(!reason.contains("user refused"), "{reason}");
            assert!(!texts.contains(&reason), "{reason}");
            texts.push(reason);
        }
        assert_eq!(denial(Refusal::OperationChanged).0, "operation_changed");
        assert_eq!(
            denial(Refusal::CapabilityLost).0,
            "prepared_capability_lost"
        );
        let (code, source, reviewer) = denial(Refusal::Reviewer {
            reason: Some("writes outside the workspace".into()),
        });
        assert_eq!(code, "permission_denied");
        assert_eq!(
            source,
            crate::runtime::approval::flow::REVIEWER_DENIAL_SOURCE
        );
        assert!(
            reviewer.contains("writes outside the workspace"),
            "{reviewer}"
        );
    }

    /// A policy denial names the action, the resource, and the rule.
    #[test]
    fn a_policy_denial_names_the_action_resource_and_rule() {
        let record = test_record(ApprovalStatus::Pending, None);
        let mut evaluations = approval_evaluations(&record.request);
        let evaluation = evaluations
            .first_mut()
            .expect("the test request has an evaluation");
        evaluation.effect = cookie_agent_protocol::PermissionEffect::Deny;
        evaluation.trace.normalized_resource = "rm -rf build".into();
        evaluation.trace.candidates = vec![cookie_agent_protocol::MatchedPermissionRule {
            source_layer: cookie_agent_protocol::SafeCode::new("session_overlay").unwrap(),
            action: cookie_agent_protocol::PermissionAction::BASH,
            runtime: None,
            resource: cookie_agent_protocol::WildcardPattern::new("rm *").unwrap(),
            effect: cookie_agent_protocol::PermissionEffect::Deny,
        }];
        let text = policy_denial_text(&evaluations);
        assert!(text.contains("`bash`"), "{text}");
        assert!(text.contains("rm -rf build"), "{text}");
        assert!(text.contains("`bash: rm *`"), "{text}");
    }

    #[test]
    fn reverse_doom_loop_count_matches_the_forward_fold() {
        let run = RunId::new_v7();
        let other_run = RunId::new_v7();
        let looping = test_record(ApprovalStatus::Pending, None).request;
        let fingerprint = looping.operation_fingerprint().clone();
        let other = serde_json::from_value::<OperationFingerprint>(serde_json::json!({
            "digest": cookie_agent_protocol::Sha256Digest::of_bytes(b"other operation"),
        }))
        .expect("fingerprint");
        let owner = cookie_agent_protocol::AssistantToolCallRef {
            model_turn_seq: 1,
            content_index: 0,
            model_call_id: cookie_agent_protocol::ModelCallId::new("call").unwrap(),
            provider_item_id: None,
        };
        // Steps: R request, S(fp) start, T completed termination of the last
        // start, F failed termination, U user input, X another run's request.
        let scripts = [
            "RRRR",
            "RRSoTRR",
            "RRSlTRR",
            "RRSoFRR",
            "RRURR",
            "RSoRSlTRToRR",
            "RSoSlRTxRTyR",
            "XXRXR",
            "RSoRRUSoTRR",
            // A call started before the input and ended after it resets nothing.
            "SoRURTxR",
            "",
            "SoT",
        ];
        for script in scripts {
            let mut events = Vec::new();
            let mut starts = Vec::<ToolCallId>::new();
            let mut push = |run_id: RunId, payload: Event| {
                let seq = events.len() as u64 + 1;
                events.push(Arc::new(StoredEvent {
                    engine_version: None,
                    origin: None,
                    session_id: SessionId::new_v7(),
                    run_id: Some(run_id),
                    seq,
                    timestamp: jiff::Timestamp::from_second(i64::try_from(seq).unwrap()).unwrap(),
                    payload,
                }));
            };
            push(
                run,
                Event::RunStarted {
                    client_run_id: cookie_agent_protocol::ClientRunId::new("script").unwrap(),
                    selection: crate::test_support::run_selection("test"),
                    revisions: None,
                    internal_agents: crate::test_support::internal_agent_definitions(),
                    agent: Some(Box::new(crate::test_support::agent_snapshot(
                        "test",
                        cookie_agent_protocol::AgentMode::Primary,
                    ))),
                    input_through_seq: 1,
                },
            );
            let mut chars = script.chars().peekable();
            while let Some(step) = chars.next() {
                match step {
                    'R' | 'X' => push(
                        if step == 'R' { run } else { other_run },
                        Event::ApprovalRequested {
                            request: looping.clone(),
                        },
                    ),
                    'U' => push(run, Event::UserInputApplied { user_input_seq: 1 }),
                    'S' => {
                        let operation = match chars.next() {
                            Some('l') => fingerprint.clone(),
                            _ => other.clone(),
                        };
                        let id = ToolCallId::new_v7();
                        starts.push(id);
                        push(
                            run,
                            Event::ToolCallStarted {
                                start: cookie_agent_protocol::ToolCallStart {
                                    background: false,
                                    tool_call_id: id,
                                    output: Default::default(),
                                    owner: owner.clone(),
                                    presentation: crate::test_support::base_presentation(
                                        cookie_agent_runtime_api::tool_title_only("bash"),
                                    ),
                                    operation_fingerprint: operation,
                                },
                            },
                        );
                    }
                    'T' | 'F' => {
                        // `Tx`/`Ty`/`To` pick the first, second, or latest start.
                        let id = match chars.peek() {
                            Some('x') => {
                                chars.next();
                                starts[0]
                            }
                            Some('y') => {
                                chars.next();
                                starts[1]
                            }
                            Some('o') => {
                                chars.next();
                                *starts.last().unwrap()
                            }
                            _ => *starts.last().unwrap(),
                        };
                        push(
                            run,
                            Event::ToolCallTerminated {
                                termination: cookie_agent_protocol::ToolCallTermination {
                                    tool_call_id: id,
                                    owner: owner.clone(),
                                    outcome: if step == 'T' {
                                        ToolTerminationOutcome::Completed
                                    } else {
                                        ToolTerminationOutcome::Failed
                                    },
                                    result: None,
                                    error: None,
                                    presentation: None,
                                },
                            },
                        );
                    }
                    _ => unreachable!("unknown step {step}"),
                }
            }
            let mut state = crate::events::LogState::default();
            for event in &events {
                state.observe(event);
            }
            assert_eq!(
                state.doom_loop_repetitions(run, &fingerprint),
                crate::events::state::reference::doom_loop_repetitions(&events, run, &fingerprint),
                "script {script}"
            );
        }
    }
}

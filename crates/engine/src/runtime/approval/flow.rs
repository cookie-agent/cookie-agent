use std::{
    borrow::Cow,
    collections::HashMap,
    sync::{Arc, Mutex},
};

use cookie_agent_protocol::{
    ApprovalConstraints, ApprovalDecisionSource, ApprovalEvaluation, ApprovalFinalDecision,
    ApprovalFinalOutcome, ApprovalId, ApprovalInternalDecision, ApprovalInternalDecisionKind,
    ApprovalReasonCode, ApprovalRequest, ApprovalTrigger, PermissionMode,
    PreparedOperationIdentity, RunId, SessionId, SessionOrigin,
};
use tokio::sync::oneshot;

use crate::permissions::ApprovalStore;
use crate::permissions::UNSCOPED_PERMISSION_RESOURCE_DISPLAY;
use crate::runtime::{
    ActiveRun, Engine, EngineError, Event, FrozenInternalAgentPolicy, InternalAgentExecution,
    InternalAgentHistoryInput, approval::context as approval_context, helpers::root_id,
    internal_agents::expand_internal_prompt,
};
use cookie_agent_protocol::InternalAgentKind;
use cookie_agent_runtime_api::PreparedExecutorCell;

use super::reviewer_rule;

#[derive(Clone, Debug)]
pub(crate) struct ApprovalOutcome {
    pub(crate) approved: bool,
    /// Why a refused call did not run; `None` when it was approved.
    pub(crate) refusal: Option<Refusal>,
}

/// Why a call that needed approval did not get it. Each cause reads
/// differently to the model: only [`Refusal::User`] is the user's refusal.
#[derive(Clone, Debug)]
pub(crate) enum Refusal {
    /// The user refused it, with the note they wrote, if any.
    User { note: Option<String> },
    /// The approval reviewer denied it, with its rationale, if any
    /// (approval reviewer spec section 7).
    Reviewer { reason: Option<String> },
    /// `auto_approve_n` refused what the reviewer left to the user.
    PermissionMode,
    /// A permission rule denies it: the model-facing text, which names the
    /// action and resource.
    Policy(String),
    /// The same call asked for approval this many times in one run.
    DoomLoop { repetitions: u32 },
    /// The run, or the approval request, was cancelled before an answer.
    Cancelled,
    /// Nobody answered the approval request in time.
    Expired,
    /// What the call was prepared against changed before the answer.
    OperationChanged,
    /// What the call was prepared against was lost before the answer.
    CapabilityLost,
    /// The session was interrupted, as by a restart, while the call waited.
    Interrupted,
    /// The permission rules or mode changed while the call was reviewed.
    RulesChanged,
}

impl ApprovalOutcome {
    pub(crate) fn approved() -> Self {
        Self {
            approved: true,
            refusal: None,
        }
    }

    pub(crate) fn refused(refusal: Refusal) -> Self {
        Self {
            approved: false,
            refusal: Some(refusal),
        }
    }

    /// The tool failure the agent receives for this refused outcome.
    /// `source` names who asked for the approval: `policy` for a permission
    /// rule's `ask`, `model` for a model-requested approval.
    pub(crate) fn denial(self, source: &str) -> crate::runtime::ToolFailure {
        let refusal = self.refusal.unwrap_or(Refusal::User { note: None });
        let code = refusal.code();
        let (source, reason) = match refusal {
            Refusal::Reviewer { reason } => (REVIEWER_DENIAL_SOURCE, reviewer_denial_text(reason)),
            refusal => (source, refusal.text()),
        };
        crate::runtime::ToolFailure {
            partial_output: None,
            code,
            message: super::projection::denied_tool_failure(source, reason, None),
        }
    }
}

impl Refusal {
    const fn code(&self) -> crate::runtime::ToolCallFailureCode {
        use crate::runtime::ToolCallFailureCode;
        match self {
            Self::OperationChanged => ToolCallFailureCode::OperationChanged,
            Self::CapabilityLost => ToolCallFailureCode::PreparedCapabilityLost,
            Self::User { .. }
            | Self::Reviewer { .. }
            | Self::PermissionMode
            | Self::Policy(_)
            | Self::DoomLoop { .. }
            | Self::Cancelled
            | Self::Expired
            | Self::Interrupted
            | Self::RulesChanged => ToolCallFailureCode::PermissionDenied,
        }
    }

    /// What the model reads: what happened, that the call did not run, and
    /// what would let it through (`AGENTS.md`, tool results, rule 19).
    fn text(self) -> String {
        match self {
            Self::User { note } => {
                let mut text = "The user refused this call, so it did not run. Don't call it \
                                again unless they ask you to; do the task another way, or ask \
                                them in your reply."
                    .to_owned();
                if let Some(note) = note.filter(|note| !note.trim().is_empty()) {
                    text.push_str(&format!(" Their note: {note}"));
                }
                text
            }
            Self::Reviewer { reason } => reviewer_denial_text(reason),
            Self::PermissionMode => "This session's permission mode (`auto_approve_n`) refuses \
                                     every call the approval reviewer would ask the user about, \
                                     so this call did not run, and calling it again will be \
                                     refused too. Do the task another way, or ask the user to \
                                     change the permission mode."
                .to_owned(),
            Self::Policy(text) => text,
            Self::DoomLoop { repetitions } => format!(
                "This call did not run: it is the same call you already asked approval for \
                 {repetitions} times in this turn, so it was refused without asking. Stop \
                 repeating it; change your approach, or ask the user in your reply."
            ),
            Self::Cancelled => "The approval request for this call was cancelled before anyone \
                                answered it, so the call did not run."
                .to_owned(),
            Self::Expired => "Nobody answered the approval request for this call in time, so it \
                              did not run. Ask the user in your reply, or call it again later."
                .to_owned(),
            Self::OperationChanged => "What this call works on changed while it waited for \
                                       approval, so it did not run. Call it again to have the \
                                       current version approved."
                .to_owned(),
            Self::CapabilityLost => "What this call was prepared against went away while it \
                                     waited for approval (its runtime disconnected or restarted, \
                                     say), so it did not run. Call it again."
                .to_owned(),
            Self::Interrupted => "The session was interrupted while this call waited for \
                                  approval, so it did not run. Call it again if you still need \
                                  it."
            .to_owned(),
            Self::RulesChanged => "The permission rules changed while this call was under \
                                   review, so it did not run. Call it again to have it checked \
                                   under the current rules."
                .to_owned(),
        }
    }
}

fn reviewer_denial_text(reason: Option<String>) -> String {
    let mut text = "The approval reviewer denied this call, so it did not run, and calling it \
                    again unchanged will be denied too. Do the task another way, or ask the \
                    user in your reply."
        .to_owned();
    if let Some(reason) = reason.filter(|reason| !reason.trim().is_empty()) {
        text.push_str(&format!(" The reviewer's reason: {reason}"));
    }
    text
}

/// The `source` of a tool denial the approval reviewer decided.
pub(crate) const REVIEWER_DENIAL_SOURCE: &str = "approval_reviewer";

pub(crate) struct PendingApproval {
    pub(crate) sender: oneshot::Sender<ApprovalOutcome>,
    pub(crate) executor: PreparedExecutorCell,
    pub(crate) permission_overlay_epoch: u64,
    /// What the review concluded before the call escalated: a later change
    /// of the tree's permission mode decides it from this.
    pub(crate) review: PendingReview,
}

/// How a call waiting on the user got there.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PendingReview {
    /// No reviewer looked at it (`ask` mode, or no review ran).
    Unreviewed,
    /// The reviewer looked and left it to the user.
    Escalated,
    /// The review failed.
    Failed,
}

#[derive(Clone, Copy)]
pub(crate) enum PreparedApprovalInvalidation {
    OperationChanged,
    PreparedCapabilityLost,
}

#[derive(Clone, Copy)]
pub(crate) enum ApprovalTerminal {
    Cancelled,
    Expired,
}

/// What the approval reviewer made of a call, or that it never ran.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ReviewOutcome {
    /// The permission mode sends the call to the user without a review.
    Unreviewed,
    /// The reviewer answered `allow`, `deny`, or `ask`.
    Verdict {
        decision: ApprovalInternalDecisionKind,
        reason: Option<String>,
    },
    /// The reviewer failed: an error, a timeout, an unparseable reply, or
    /// no model. No permission mode approves such a call for the user.
    Failed,
}

pub(crate) enum ApprovalEvaluationTransition {
    Resolved(ApprovalOutcome),
    /// The call waits for the user until `expires_at`.
    Escalated {
        receiver: oneshot::Receiver<ApprovalOutcome>,
        expires_at: Option<jiff::Timestamp>,
    },
}

/// The call an approval is for. The reviewer reads the rest of it from the
/// log (approval reviewer spec section 4.6).
pub(crate) struct ApprovalToolInput<'a> {
    pub(crate) tool_call_id: cookie_agent_protocol::ToolCallId,
    /// Layer or runtime that owns the tool: the request and any tree grant
    /// made from it belong to that runtime.
    pub(crate) origin: Option<&'a crate::ToolOrigin>,
    /// The tool's origin identifies the policy scope (no alternate runtime targets).
    pub(crate) allow_reviewer_rule: bool,
}

pub(crate) struct ModelApprovalInput<'a> {
    pub(crate) operation: &'a PreparedOperationIdentity,
    pub(crate) policy_labels: &'a [Option<String>],
    pub(crate) executor: PreparedExecutorCell,
    pub(crate) message: Option<String>,
    pub(crate) tool: ApprovalToolInput<'a>,
}

/// Approval runtime state owned by [`crate::runtime::Inner`].
#[derive(Default)]
pub(crate) struct ApprovalRuntimeState {
    pub(crate) store: ApprovalStore,
    pub(crate) pending: Mutex<HashMap<(SessionId, ApprovalId), PendingApproval>>,
    pub(crate) permission_overlay_mutation: tokio::sync::Mutex<()>,
    /// One review at a time per session, from reading the reviewer's log to
    /// recording its turn, so each turn follows the one before it.
    pub(crate) reviews: Mutex<HashMap<SessionId, Arc<tokio::sync::Mutex<()>>>>,
    /// A session's first reviewer turn that was sent and not recorded, as its
    /// review failed, with how many cuts its log had then: the next review
    /// reads on from its cut rather than pass over the whole log again. The
    /// count is the open log's own, so a revert, and the session leaving
    /// memory or being deleted, forgets the turn ([`Engine::forget_reviews`]):
    /// a log opened again counts its cuts from zero.
    pub(crate) unrecorded: Mutex<HashMap<SessionId, (u64, cookie_agent_protocol::ReviewerTurn)>>,
    /// The input tokens the provider reported for a session's last recorded
    /// reviewer turn, by that turn's cut: the next review's window check
    /// counts from it. Kept in memory only; a restart estimates again.
    pub(crate) measured: Mutex<HashMap<SessionId, (u64, u64)>>,
}

/// A review's turn, to record in the reviewer's log once the session's log
/// holds its verdict.
pub(crate) struct PendingReviewTurn {
    _review: tokio::sync::OwnedMutexGuard<()>,
    prepared: approval_context::thread::Prepared,
    /// The reviewer's log holds no turn yet: this one creates it.
    create: bool,
    /// How many cuts the session's log had when the review read it: a revert
    /// since leaves the turn out.
    cuts: u64,
    /// The input tokens the provider reported for the review.
    input_tokens: Option<u64>,
    permission_rule: Option<reviewer_rule::Proposal>,
}

/// Room for the records a review appends around its model calls.
const REVIEW_BOOKKEEPING_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// How long a review may take, from its start to its verdict in hand: the
/// reviewer's `limits.timeout_ms` for each of its models, which bounds that
/// model's attempts, plus a little for the records it appends.
fn review_budget(policy: &FrozenInternalAgentPolicy) -> std::time::Duration {
    review_budget_for(policy.limits.timeout_ms, policy.models.len())
}

/// [`review_budget`] for a reviewer with `timeout_ms` and `models` models.
fn review_budget_for(timeout_ms: u64, models: usize) -> std::time::Duration {
    let per_model = std::time::Duration::from_millis(
        crate::runtime::internal_agents::internal_timeout_ms(timeout_ms),
    );
    per_model.saturating_mul(u32::try_from(models.max(1)).unwrap_or(u32::MAX))
        + REVIEW_BOOKKEEPING_GRACE
}

impl Engine {
    pub(in crate::runtime) async fn request_model_approval(
        &self,
        active: &ActiveRun,
        run: RunId,
        input: ModelApprovalInput<'_>,
    ) -> Result<ApprovalOutcome, EngineError> {
        let request = approval_request_for_operation(
            input.tool.tool_call_id,
            ApprovalTrigger::ModelToolApproval,
            input.operation.clone(),
            input
                .operation
                .resources()
                .iter()
                .zip(input.policy_labels)
                .map(|(resource, label)| cookie_agent_protocol::DecisionTrace {
                    action: resource.capability.clone(),
                    normalized_resource: label
                        .clone()
                        .unwrap_or_else(|| UNSCOPED_PERMISSION_RESOURCE_DISPLAY.to_owned()),
                    candidates: Vec::new(),
                    effect: cookie_agent_protocol::PermissionEffect::Ask,
                    precedence_reason: input
                        .message
                        .clone()
                        .unwrap_or_else(|| "model requested tool approval".into()),
                })
                .collect(),
            false,
            // The user's window, `[approval].timeout_ms`, starts when the
            // call escalates to them; the reviewer's own `limits.timeout_ms`
            // bounds only its model call (see `run_internal_history_agent`).
            None,
        );
        self.await_user_approval(active, run, request, input.executor, false, input.tool)
            .await
    }

    pub(in crate::runtime) async fn await_user_approval(
        &self,
        active: &ActiveRun,
        run: RunId,
        request: ApprovalRequest,
        executor: PreparedExecutorCell,
        allow_prior_grant: bool,
        tool: ApprovalToolInput<'_>,
    ) -> Result<ApprovalOutcome, EngineError> {
        // The request, and any tree grant made from it, belongs to the
        // runtime of the tool it is for.
        let request = request.with_runtime(
            tool.origin
                .and_then(crate::ToolOrigin::runtime)
                .and_then(|runtime| cookie_agent_protocol::RuntimeId::new(runtime.id()).ok()),
        );
        let approval_id = request.approval_id();
        let session = self.inner.store.get(active.session)?;
        let root = root_id(&session.meta.origin, active.session);
        let overlay_epoch = session.settings().overlay_revision;
        let cuts = session.log.cut_count();
        self.append(
            active.session,
            Some(run),
            crate::runtime::event_origin("engine:approvals"),
            Event::ApprovalRequested {
                request: request.clone(),
            },
        )
        .await?;

        // Every approval of a session, an ACP agent's too.
        let repetitions = self
            .inner
            .store
            .log(active.session)?
            .state()
            .doom_loop_repetitions(run, request.operation_fingerprint());
        if repetitions >= 4 {
            self.append(
                active.session,
                Some(run),
                crate::runtime::event_origin("engine:approvals"),
                Event::approval_step(
                    approval_id,
                    cookie_agent_protocol::ApprovalStep::DoomLoop {
                        operation_fingerprint: request.operation_fingerprint().clone(),
                        repetitions,
                    },
                ),
            )
            .await?;
            self.append(
                active.session,
                Some(run),
                crate::runtime::event_origin("engine:approvals"),
                Event::approval_finalized(
                    approval_id,
                    cookie_agent_protocol::ApprovalFinalization::Decided {
                        decision: ApprovalFinalDecision {
                            outcome: ApprovalFinalOutcome::Rejected,
                            source: ApprovalDecisionSource::DoomLoopGuard,
                            reason_code: ApprovalReasonCode::DoomLoopDetected,
                            feedback: None,
                            tree_grant_id: None,
                        },
                    },
                ),
            )
            .await?;
            return Ok(ApprovalOutcome::refused(Refusal::DoomLoop { repetitions }));
        }

        if approval_evaluations(&request)
            .iter()
            .any(|evaluation| evaluation.effect == cookie_agent_protocol::PermissionEffect::Deny)
        {
            let decision = ApprovalInternalDecision {
                decision: ApprovalInternalDecisionKind::Deny,
                source: ApprovalDecisionSource::Policy,
                reason_code: ApprovalReasonCode::PolicyDenied,
                evaluations: approval_evaluations(&request),
                rationale: None,
            };
            self.append(
                active.session,
                Some(run),
                crate::runtime::event_origin("engine:approvals"),
                Event::approval_step(
                    approval_id,
                    cookie_agent_protocol::ApprovalStep::Evaluated { decision },
                ),
            )
            .await?;
            self.append(
                active.session,
                Some(run),
                crate::runtime::event_origin("engine:approvals"),
                Event::approval_finalized(
                    approval_id,
                    cookie_agent_protocol::ApprovalFinalization::Decided {
                        decision: ApprovalFinalDecision {
                            outcome: ApprovalFinalOutcome::Rejected,
                            source: ApprovalDecisionSource::Policy,
                            reason_code: ApprovalReasonCode::PolicyDenied,
                            feedback: None,
                            tree_grant_id: None,
                        },
                    },
                ),
            )
            .await?;
            return Ok(ApprovalOutcome::refused(Refusal::Policy(
                super::projection::policy_denial_text(&approval_evaluations(&request)),
            )));
        }

        if allow_prior_grant
            && let Some(grant) =
                self.inner
                    .approvals
                    .store
                    .matching(root, request.operation(), request.runtime_id())
        {
            let decision = ApprovalInternalDecision {
                decision: ApprovalInternalDecisionKind::Allow,
                source: ApprovalDecisionSource::TreeGrant,
                reason_code: ApprovalReasonCode::TreeGrantMatched,
                evaluations: approval_evaluations(&request),
                rationale: None,
            };
            self.append(
                active.session,
                Some(run),
                crate::runtime::event_origin("engine:approvals"),
                Event::approval_step(
                    approval_id,
                    cookie_agent_protocol::ApprovalStep::Evaluated { decision },
                ),
            )
            .await?;
            self.append(
                active.session,
                Some(run),
                crate::runtime::event_origin("engine:approvals"),
                Event::approval_finalized(
                    approval_id,
                    cookie_agent_protocol::ApprovalFinalization::Decided {
                        decision: ApprovalFinalDecision {
                            outcome: ApprovalFinalOutcome::Approved,
                            source: ApprovalDecisionSource::TreeGrant,
                            reason_code: ApprovalReasonCode::TreeGrantMatched,
                            feedback: None,
                            tree_grant_id: Some(grant.grant_id),
                        },
                    },
                ),
            )
            .await?;
            return Ok(ApprovalOutcome::approved());
        }

        // An ACP agent's harness is its only gate that asks: what cookie's
        // rules leave open goes to the user, whatever the tree's mode
        // (`docs/site/specs/acp-permissions.md`).
        let permission_mode = if active.policy.acp_agent().is_some() {
            PermissionMode::Ask
        } else {
            self.permission_mode(root)
        };
        if permission_mode == PermissionMode::Yolo {
            self.append(
                active.session,
                Some(run),
                crate::runtime::event_origin("engine:approvals"),
                Event::approval_step(
                    approval_id,
                    cookie_agent_protocol::ApprovalStep::Evaluated {
                        decision: ApprovalInternalDecision {
                            decision: ApprovalInternalDecisionKind::Allow,
                            source: ApprovalDecisionSource::Policy,
                            reason_code: ApprovalReasonCode::YoloApproved,
                            evaluations: approval_evaluations(&request),
                            rationale: None,
                        },
                    },
                ),
            )
            .await?;
            self.append(
                active.session,
                Some(run),
                crate::runtime::event_origin("engine:approvals"),
                Event::approval_finalized(
                    approval_id,
                    cookie_agent_protocol::ApprovalFinalization::Decided {
                        decision: ApprovalFinalDecision {
                            outcome: ApprovalFinalOutcome::Approved,
                            source: ApprovalDecisionSource::Policy,
                            reason_code: ApprovalReasonCode::YoloApproved,
                            feedback: None,
                            tree_grant_id: None,
                        },
                    },
                ),
            )
            .await?;
            return Ok(ApprovalOutcome::approved());
        }

        let (review, mut pending_turn) = match permission_mode {
            PermissionMode::Ask => (ReviewOutcome::Unreviewed, None),
            PermissionMode::AutoApprove
            | PermissionMode::AutoApproveN
            | PermissionMode::AutoApproveY => {
                #[cfg(test)]
                let hook = {
                    self.inner
                        .test_hooks
                        .approval_evaluation_hook
                        .lock()
                        .expect("approval evaluation hook lock poisoned")
                        .take()
                };
                #[cfg(test)]
                if let Some(hook) = hook {
                    if let Some(reached) = hook
                        .reached
                        .lock()
                        .expect("approval evaluation reached lock poisoned")
                        .take()
                    {
                        let _ = reached.send(());
                    }
                    hook.release.notified().await;
                }
                let approval_policy =
                    self.active_internal_policy(active, InternalAgentKind::Approval)?;
                self.review_approval(
                    active,
                    run,
                    &session,
                    &approval_policy,
                    &request,
                    tool.allow_reviewer_rule,
                )
                .await
            }
            PermissionMode::Yolo => unreachable!("yolo approvals resolve before prompting"),
        };
        let session = active.session;
        let cancellation = active.cancellation.clone();
        let proposal = pending_turn
            .as_mut()
            .and_then(|pending| pending.permission_rule.take());
        // Do not let either rule-writing path rely on stale permission
        // checks, including a user-saved rule offered after a long review.
        // Never hold the overlay lock while waiting for a model or a user.
        let recheck_policy =
            proposal.is_some() || !request.constraints().suggested_session_rules.is_empty();
        let permission_guard = if recheck_policy {
            Some(
                self.inner
                    .approvals
                    .permission_overlay_mutation
                    .lock()
                    .await,
            )
        } else {
            None
        };
        let evaluated = (request, executor, review.clone());
        let (transition, evaluated_seq) = self
            .on_actor(session, move |engine| {
                let (request, executor, review) = evaluated;
                let stale = if recheck_policy {
                    let projection = engine.inner.store.get(session)?;
                    let log = &projection.log;
                    engine.permission_mode(root) != permission_mode
                        || projection.settings().overlay_revision != overlay_epoch
                        || log.cut_count() != cuts
                } else {
                    false
                };
                let mut result = engine.approval_evaluation_complete_direct(
                    session,
                    run,
                    request,
                    executor,
                    (permission_mode, review),
                    proposal.filter(|_| !stale),
                    &cancellation,
                    stale,
                )?;
                if stale
                    && !cancellation.is_cancelled()
                    && let ApprovalEvaluationTransition::Resolved(outcome) = &mut result.0
                    && !outcome.approved
                {
                    outcome.refusal = Some(Refusal::RulesChanged);
                }
                Ok(result)
            })
            .await?;
        drop(permission_guard);
        if let Some(pending) = pending_turn {
            match (&review, evaluated_seq) {
                (ReviewOutcome::Verdict { decision, reason }, Some(evaluated_seq)) => {
                    self.record_review_turn(
                        session,
                        pending,
                        &approval_context::Verdict {
                            decision: *decision,
                            reason: reason.clone(),
                        },
                        evaluated_seq,
                    );
                }
                _ => self.keep_unrecorded_turn(session, pending),
            }
        }
        let (mut receiver, expires_at) = match transition {
            ApprovalEvaluationTransition::Resolved(outcome) => return Ok(outcome),
            ApprovalEvaluationTransition::Escalated {
                receiver,
                expires_at,
            } => (receiver, expires_at),
        };
        let expiry_wait = approval_expiry_wait(expires_at);
        tokio::select! {
            decision = &mut receiver => decision.map_err(|_| EngineError::ActorStopped),
            _ = active.cancellation.cancelled() => {
                let finalized = self.on_actor(session, move |engine| {
                    engine.approval_terminal_direct(session, run, approval_id, ApprovalTerminal::Cancelled)
                }).await?;
                if finalized {
                    Ok(ApprovalOutcome::refused(Refusal::Cancelled))
                } else {
                    receiver.await.map_err(|_| EngineError::ActorStopped)
                }
            },
            _ = tokio::time::sleep(expiry_wait) => {
                let finalized = self.on_actor(session, move |engine| {
                    engine.approval_terminal_direct(session, run, approval_id, ApprovalTerminal::Expired)
                }).await?;
                if finalized {
                    Ok(ApprovalOutcome::refused(Refusal::Expired))
                } else {
                    receiver.await.map_err(|_| EngineError::ActorStopped)
                }
            }
        }
    }

    /// Asks the approval reviewer about `request`, the call under review,
    /// in the session's reviewer conversation (approval reviewer spec
    /// section 4), and what its log records once the verdict is evaluated.
    ///
    /// The conversation is the reviewer's own log
    /// (`docs/site/specs/forever-sessions.md` section 5.5): this reads the
    /// session's log only after the last turn's cut, and the whole of it only
    /// for a log's first turn, which a session an earlier build reviewed
    /// starts with.
    #[allow(clippy::too_many_arguments)]
    async fn review_approval(
        &self,
        active: &ActiveRun,
        run: RunId,
        session: &crate::session::SessionProjection,
        policy: &FrozenInternalAgentPolicy,
        request: &ApprovalRequest,
        allow_reviewer_rule: bool,
    ) -> (ReviewOutcome, Option<PendingReviewTurn>) {
        let gate = Arc::clone(
            self.inner
                .approvals
                .reviews
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .entry(active.session)
                .or_default(),
        );
        let guard = gate.lock_owned().await;
        let review_started = std::time::Instant::now();
        // A delta the provider refuses as over its context starts an epoch
        // and goes to the same model again, as a model turn compacts and
        // retries (approval reviewer spec section 6).
        let mut force_epoch = false;
        loop {
            let Ok(prepared) = self.prepare_review(session, policy, request, force_epoch) else {
                return (ReviewOutcome::Failed, None);
            };
            let Some((prepared, create, cuts, system)) = prepared else {
                return (ReviewOutcome::Failed, None);
            };
            let retry_on_context = !prepared.starts_epoch();
            let history = prepared.conversation.history(system);
            let summary_source = prepared.conversation.request.clone();
            // The reviewer's whole turn, the records it appends included, is
            // bounded (`review_budget`): on a stalled store those appends once
            // held tool calls for minutes past the reviewer's timeout. Past
            // its budget the review is abandoned as failed, so the mode's
            // fallback decides; the reviewer's model call is cancelled, and
            // its records finish on their own.
            let review_cancellation = active.cancellation.child_token();
            let reviewer = {
                let engine = self.clone();
                let session = active.session;
                let policy = policy.clone();
                let cancellation = review_cancellation.clone();
                let input = InternalAgentHistoryInput {
                    history,
                    summary_source,
                    tools: allow_reviewer_rule
                        .then(reviewer_rule::definition)
                        .into_iter()
                        .collect(),
                    accept_permission_rule: allow_reviewer_rule,
                    reject_non_text: true,
                    accept: Some(|reply| approval_context::parse_verdict(reply).is_some()),
                    stop_on_context_length: retry_on_context,
                };
                tokio::spawn(async move {
                    engine
                        .run_internal_history_agent(
                            session,
                            Some(run),
                            InternalAgentKind::Approval,
                            &policy,
                            input,
                            InternalAgentExecution {
                                cancellation: &cancellation,
                                actor_direct: false,
                            },
                        )
                        .await
                })
            };
            let budget = review_budget(policy).saturating_sub(review_started.elapsed());
            let result = match tokio::time::timeout(budget, reviewer).await {
                Ok(joined) => joined.unwrap_or(Err(EngineError::ActorStopped)),
                Err(_) => {
                    review_cancellation.cancel();
                    eprintln!(
                        "session {}: the approval reviewer took longer than its {:.0?} budget; \
                         its mode's fallback decides",
                        active.session,
                        review_budget(policy)
                    );
                    Err(EngineError::Model(Box::new(oven_sdk::ModelError::timeout(
                        "the approval review took longer than its budget",
                    ))))
                }
            };
            if retry_on_context
                && matches!(&result, Err(EngineError::Model(error))
                    if error.kind == oven_sdk::ModelErrorKind::ContextLength)
            {
                force_epoch = true;
                continue;
            }
            let input_tokens = result.as_ref().ok().and_then(|result| result.input_tokens);
            let mut pending = PendingReviewTurn {
                _review: guard,
                prepared,
                create,
                cuts,
                input_tokens,
                permission_rule: None,
            };
            let outcome = match result {
                Ok(result) => approval_context::parse_verdict(&result.text).map_or(
                    ReviewOutcome::Failed,
                    |verdict| {
                        pending.permission_rule = result.permission_rule;
                        ReviewOutcome::Verdict {
                            decision: verdict.decision,
                            reason: verdict.reason,
                        }
                    },
                ),
                Err(_) => ReviewOutcome::Failed,
            };
            return (outcome, Some(pending));
        }
    }

    /// What the review of `request` sends, from the reviewer's log and the
    /// session's since the log's last turn, whether it creates the log, how
    /// many cuts the session's log had, and the system prompt. `None` when the
    /// session's log does not hold the request.
    #[allow(clippy::type_complexity)]
    fn prepare_review(
        &self,
        session: &crate::session::SessionProjection,
        policy: &FrozenInternalAgentPolicy,
        request: &ApprovalRequest,
        force_epoch: bool,
    ) -> Result<Option<(approval_context::thread::Prepared, bool, u64, String)>, EngineError> {
        let session_id = session.meta.session_id;
        let log = self.inner.store.log(session_id)?;
        let cuts = log.cut_count();
        // The model's context holds the call under review, open, with its
        // committed turn, and the request just appended.
        let context = log.model_context_events()?;
        let Some(cut) = context.iter().rev().find_map(|event| match &event.payload {
            Event::ApprovalRequested { request: requested }
                if requested.approval_id() == request.approval_id() =>
            {
                Some(event.seq)
            }
            _ => None,
        }) else {
            return Ok(None);
        };
        let turns = |owner: &cookie_agent_protocol::AssistantToolCallRef| {
            approval_context::thread::turn_arguments(&context, owner)
        };
        let call = log.state().open_call(request.tool_call_id()).map(|start| {
            let arguments = match &start.payload {
                Event::ToolCallStarted { start } => turns(&start.owner),
                _ => None,
            };
            approval_context::thread::call_facts(start, arguments)
        });
        let thread = match self.inner.store.reviewer_log(session_id)? {
            Some(reviewer) => {
                approval_context::thread::thread_of(&reviewer.model_context_events()?)
            }
            None => Vec::new(),
        };
        // What the provider counted for the thread's last turn, while the
        // thread still ends with the turn it was counted for.
        let measured = thread.last().and_then(|last| {
            self.inner
                .approvals
                .measured
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(&session_id)
                .filter(|(cut, _)| *cut == last.cut_seq)
                .and_then(|(_, tokens)| usize::try_from(*tokens).ok())
        });
        // A first turn sent and not recorded since, of this log as it stands.
        let unrecorded = thread
            .is_empty()
            .then(|| {
                self.inner
                    .approvals
                    .unrecorded
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .get(&session_id)
                    .filter(|(at, turn)| *at == cuts && turn.cut_seq < cut)
                    .map(|(_, turn)| turn.clone())
            })
            .flatten();
        // The official `approval` document's body is the whole prompt; the
        // output contract stays in the request block
        // (`approval_context::REQUEST_CONTRACT`).
        let system = expand_internal_prompt(policy, "");
        // The window of the reviewer's first model, the one a review runs
        // on unless it falls back, at most `[approval] max_context_tokens`,
        // less the agent's own output cap: a model's output limit (384K on
        // some) would leave no window (approval reviewer spec section 6).
        let first = policy.models.first();
        let bounds = approval_context::Bounds::new(
            first.and_then(|binding| binding.descriptor.capabilities.limits.context),
            self.inner
                .config
                .load()
                .runtime
                .approval
                .reviewer_context_cap(),
            first
                .zip(
                    (policy.limits.max_output_tokens > 0)
                        .then_some(policy.limits.max_output_tokens),
                )
                .and_then(|(binding, cap)| {
                    crate::policy::effective_max_output_tokens(binding, cap)
                }),
            &system,
        );
        // A log's first turn opens with what a delegated session inherits,
        // read once, and reads the session's log from its start.
        let inherited = if thread.is_empty() && unrecorded.is_none() {
            self.reviewer_inheritance(session)?
        } else {
            None
        };
        let review = approval_context::thread::Review {
            thread: &thread,
            unrecorded: unrecorded.as_ref(),
            inherited: inherited.as_ref(),
            request,
            cut,
            call: call.as_ref(),
            turns: Some(&turns),
            bounds,
            parent: match &session.meta.origin {
                SessionOrigin::Delegated {
                    parent_session_id, ..
                } => Some(*parent_session_id),
                _ => None,
            },
            measured,
            force_epoch,
            kept_reviews: self
                .inner
                .config
                .load()
                .runtime
                .approval
                .kept_review_count(),
        };
        // The delta after the last turn's cut, from the nearest point the log
        // can read from; a log's first turn passes over the whole log once.
        let from = thread
            .last()
            .or(unrecorded.as_ref())
            .map_or(1, |last| last.cut_seq.saturating_add(1));
        let read = log
            .history_range(from..=cut)?
            .collect::<Result<Vec<_>, _>>()?;
        #[cfg(test)]
        self.inner
            .test_hooks
            .reviewer_reads
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push((from, read.len()));
        let prepared = review.prepare(read);
        Ok(Some((prepared, thread.is_empty(), cuts, system)))
    }

    /// Keeps `pending`, a log's first turn whose review gave no verdict to
    /// record, for the next review to read on from, unless a revert cut the
    /// session's log since the review read it.
    fn keep_unrecorded_turn(&self, session: SessionId, pending: PendingReviewTurn) {
        let PendingReviewTurn {
            _review,
            prepared,
            create,
            cuts,
            ..
        } = pending;
        if !create
            || self
                .inner
                .store
                .log(session)
                .map_or(true, |log| log.cut_count() != cuts)
        {
            return;
        }
        if let Some(turn) = prepared.into_unrecorded() {
            self.inner
                .approvals
                .unrecorded
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(session, (cuts, turn));
        }
    }

    /// Forgets the reviews of `sessions`, which a revert cut, or which left
    /// memory or were deleted: the first reviewer turn kept for each, whose cut
    /// count a log opened again would match from zero, and each review gate
    /// no review holds.
    pub(in crate::runtime) fn forget_reviews(
        &self,
        sessions: &std::collections::HashSet<SessionId>,
    ) {
        self.inner
            .approvals
            .unrecorded
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|session, _| !sessions.contains(session));
        self.inner
            .approvals
            .measured
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|session, _| !sessions.contains(session));
        self.inner
            .approvals
            .reviews
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|session, gate| !sessions.contains(session) || Arc::strong_count(gate) > 1);
    }

    /// Records `pending`, the turn a review sent, with `verdict`, which the
    /// session's log evaluated at `evaluated_seq`, in the reviewer's log. A
    /// revert of the session since the review read it leaves it out, and a
    /// failure only costs the next review a longer delta.
    fn record_review_turn(
        &self,
        session: SessionId,
        pending: PendingReviewTurn,
        verdict: &approval_context::Verdict,
        evaluated_seq: u64,
    ) {
        let PendingReviewTurn {
            _review,
            prepared,
            create,
            cuts,
            input_tokens,
            ..
        } = pending;
        if self
            .inner
            .store
            .log(session)
            .map_or(true, |log| log.cut_count() != cuts)
        {
            return;
        }
        self.inner
            .approvals
            .unrecorded
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&session);
        let cut_seq = prepared.cut_seq();
        let payloads = prepared
            .record_all(verdict, evaluated_seq)
            .into_iter()
            .map(|turn| Event::ReviewerTurnRecorded {
                turn: Box::new(turn),
            })
            .collect::<Vec<_>>();
        let recorded = if create {
            self.inner
                .store
                .create_reviewer_log(session, payloads)
                .map(drop)
        } else {
            payloads.into_iter().try_for_each(|payload| {
                self.inner.store.append_reviewer(session, payload).map(drop)
            })
        };
        let mut measured = self
            .inner
            .approvals
            .measured
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match (recorded, input_tokens) {
            (Ok(()), Some(tokens)) => {
                measured.insert(session, (cut_seq, tokens));
            }
            (Ok(()), None) => {
                measured.remove(&session);
            }
            (Err(error), _) => {
                measured.remove(&session);
                eprintln!(
                    "cookie-agent: session {session}: the reviewer's turn was not recorded: {error}"
                );
            }
        }
    }

    /// What a delegated session's reviewer conversation opens with: its
    /// root's user messages up to the delegation, then each ancestor's
    /// instructions from its parent, and the root's `AGENTS.md` (approval
    /// reviewer spec sections 4.3 and 4.5). `None` for a root.
    fn reviewer_inheritance(
        &self,
        session: &crate::session::SessionProjection,
    ) -> Result<Option<approval_context::Inherited>, EngineError> {
        let mut origin = session.meta.origin.clone();
        let mut ancestors = Vec::new();
        while let SessionOrigin::Delegated {
            parent_session_id, ..
        } = origin
        {
            let Ok(parent) = self.inner.store.get(parent_session_id) else {
                return Ok(None);
            };
            origin = parent.meta.origin.clone();
            ancestors.push(parent);
        }
        let Some(root) = ancestors.pop() else {
            return Ok(None);
        };
        // The root's child on the way down: the delegation that started
        // this branch.
        let Some(delegated_at) = ancestors
            .last()
            .map_or(&session.log, |child| &child.log)
            .creation()
            .map(|created| created.timestamp)
        else {
            return Ok(None);
        };
        // An ancestor can be an ACP agent's session, whose log is windowed: a
        // pass over each, not its model's context.
        let mut opening = approval_context::RootOpening::new(delegated_at);
        for event in root.log.history()? {
            opening.observe(event?);
        }
        let (mut entries, agents_md) = opening.finish();
        for ancestor in ancestors.iter().rev() {
            entries.extend(
                ancestor
                    .log
                    .history()?
                    .find_map_ok(approval_context::delegation_prompt)?,
            );
        }
        Ok(Some(approval_context::Inherited { entries, agents_md }))
    }
}

/// Untrusted `text` for the reviewer's tagged blocks: every `<` becomes
/// `&lt;`, so the text can neither close nor open a block (approval
/// reviewer spec section 4.7). The blocks' own tags are fixed strings.
pub(in crate::runtime) fn escape_untrusted(text: &str) -> Cow<'_, str> {
    if text.contains('<') {
        Cow::Owned(text.replace('<', "&lt;"))
    } else {
        Cow::Borrowed(text)
    }
}

pub(in crate::runtime) fn approval_evaluations(
    request: &ApprovalRequest,
) -> Vec<ApprovalEvaluation> {
    request.evaluations().to_vec()
}

pub(in crate::runtime) fn approval_constraints(request: &ApprovalRequest) -> ApprovalConstraints {
    request.constraints().clone()
}

pub(in crate::runtime) fn approval_request_for_operation(
    tool_call_id: cookie_agent_protocol::ToolCallId,
    trigger: ApprovalTrigger,
    operation: PreparedOperationIdentity,
    traces: Vec<cookie_agent_protocol::DecisionTrace>,
    allow_tree_grant: bool,
    expires_at: Option<jiff::Timestamp>,
) -> ApprovalRequest {
    let evaluations = operation
        .resources()
        .iter()
        .zip(traces)
        .map(|(resource, trace)| ApprovalEvaluation {
            resource_digest: resource.binding_digest.clone(),
            effect: trace.effect,
            trace,
        })
        .collect::<Vec<_>>();
    ApprovalRequest::new(
        ApprovalId::new_v7(),
        1,
        tool_call_id,
        trigger,
        operation,
        evaluations,
        ApprovalConstraints {
            allow_once: true,
            allow_tree_grant,
            cancellable: true,
            expires_at,
            suggested_session_rules: Vec::new(),
        },
    )
    .expect("prepared approval request is complete")
}

/// When an approval escalated now expires: never without a `window`.
pub(in crate::runtime) fn approval_expiry(
    window: Option<std::time::Duration>,
) -> Option<jiff::Timestamp> {
    jiff::Timestamp::now().checked_add(window?).ok()
}

pub(in crate::runtime) fn approval_deadline_exhausted(expires_at: Option<jiff::Timestamp>) -> bool {
    expires_at.is_some_and(|expires_at| expires_at <= jiff::Timestamp::now())
}

pub(in crate::runtime) fn approval_expiry_wait(
    expires_at: Option<jiff::Timestamp>,
) -> std::time::Duration {
    let Some(expires_at) = expires_at else {
        return std::time::Duration::from_secs(100 * 365 * 24 * 60 * 60);
    };
    let now = jiff::Timestamp::now();
    if expires_at <= now {
        std::time::Duration::ZERO
    } else {
        expires_at.duration_since(now).unsigned_abs()
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod review_budget_tests {
    use super::*;

    /// The budget is the reviewer's timeout for each of its models plus the
    /// room for its records.
    #[test]
    fn a_review_budget_counts_every_model_and_its_records() {
        let grace = REVIEW_BOOKKEEPING_GRACE;
        assert_eq!(
            review_budget_for(1_500, 2),
            std::time::Duration::from_millis(3_000) + grace
        );
        assert_eq!(
            review_budget_for(1_500, 1),
            std::time::Duration::from_millis(1_500) + grace
        );
        // A reviewer without models still gets one model's time.
        assert_eq!(review_budget_for(1_500, 0), review_budget_for(1_500, 1));
    }
}

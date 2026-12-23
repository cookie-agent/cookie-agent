pub(super) mod ended;
pub(crate) mod handles;
pub(crate) mod listing;
pub(crate) mod model_choice;
pub(super) mod reports;
pub(crate) mod runtimes;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use cookie_agent_protocol::{
    DelegateRequestPayload, DelegatedContextRole, DelegatedContextTurn, DisplayBlock, InvocationId,
    PersistedToolResult as ToolResult, ProducerId, ProducerOwner, RunId, RunStartParams,
    SafeToolError, SessionId, SessionOrigin, SessionStatus, ToolCallId, ToolCallTermination,
    ToolTerminationOutcome,
};
use serde_json::Value;
use tokio::{sync::oneshot, task::JoinHandle};
use tokio_util::sync::CancellationToken;

use super::{
    DelegatedResumeAdmission, Engine, EngineError, Event, SessionCommand,
    admission::{AdmissionGuard, InflightDelegation},
    delegation::handles::SubagentScope,
    helpers::{invocation_id, safe_code, safe_display, safe_error, session_depth},
    messaging::mailbox::pending_inputs,
    messaging::producers::ProducerAuthority,
};
use crate::{
    delegation_api::{DelegateAwait, DelegateHandle, DelegateInvocation},
    delegation_events::{self, DelegationEventError},
    policy::{self, FrozenRunPolicy, freeze_delegated_agent_policy, resolve_agent},
    preview::{self, PreviewLimits},
    session,
};

/// How long [`Engine::resume`] waits for the delegation recovery its adoption
/// scheduled before giving up on the ordering guarantee.
///
/// Recovery is a handful of local appends and mailbox round-trips per recovered
/// child, so this is generous. Exceeding it is not an error: the wait degrades
/// to the eventually-consistent behaviour, logs once, and lets the resume
/// succeed.
pub(super) const DELEGATION_RECOVERY_SETTLE_BOUND: std::time::Duration =
    std::time::Duration::from_secs(5);

/// The `model` and `effort` a job's or webhook's template asks of an ACP
/// agent.
pub(crate) type JobAcpChoice = (Option<String>, Option<i64>);

/// Delegation runtime state owned by [`super::Inner`].
pub(crate) struct DelegationRuntimeState {
    pub(super) inflight: Mutex<HashMap<InvocationId, HashMap<u64, InflightDelegation>>>,
    pub(super) by_session: Mutex<HashMap<SessionId, DelegationRecord>>,
    pub(crate) queue: Mutex<VecDeque<SessionId>>,
    pub(crate) admission: tokio::sync::Mutex<()>,
    pub(crate) reconciliation_running: AtomicBool,
    pub(crate) reconciliation_requested: AtomicBool,
    pub(crate) recovery_stale_producers: Mutex<Vec<(SessionId, InvocationId, ProducerId)>>,
    pub(crate) next_admission_generation: AtomicU64,
    /// What an ACP child's start did with the `model` and `effort` of its
    /// call, by child session, for the result that reports it
    /// ([`model_choice`]); kept in memory, for the call that waits.
    pub(crate) acp_choices: Mutex<HashMap<SessionId, String>>,
    /// The `model` and `effort` of the cron job or webhook that made an ACP
    /// session, by session, until the agent starts and applies them
    /// (`docs/site/specs/delegate-model-effort.md` section 8.2).
    pub(crate) job_acp_choices: Mutex<HashMap<SessionId, JobAcpChoice>>,
    pub(crate) admission_tasks: Mutex<Vec<JoinHandle<()>>>,
    pub(crate) admission_blocking_tasks: Mutex<Vec<JoinHandle<()>>>,
    pub(crate) admission_tasks_closing: AtomicBool,
    pub(crate) recovery_waiters: Mutex<HashSet<(SessionId, RunId, ToolCallId)>>,
    /// Recovered background monitors claimed but not yet accounted for: the
    /// root of each, by the child session and invocation it monitors.
    ///
    /// A claim is made under [`Engine::claim_recovered_monitor`] and released
    /// by [`Engine::settle_recovered_monitor`] once its record no longer
    /// over-counts: the child's run is seen live here, or the record is
    /// marked finished. [`Engine::await_delegation_recovery`] reads this to
    /// decide when an adoption's recovery has settled.
    pub(crate) recovery_pending: Mutex<HashMap<(SessionId, InvocationId), SessionId>>,
    /// The roots whose delegation records a reconciliation pass still has to
    /// go through: asked for and not yet taken, or taken by the running pass.
    pub(crate) recovery_roots: Mutex<RecoveryRoots>,
    /// Woken whenever a recovery claim is released or a reconciliation pass
    /// ends, so a settling waiter need not poll on its own.
    pub(crate) recovery_settled: tokio::sync::Notify,
    /// The new-session cron jobs `cron_run` calls run now as delegated
    /// children, by the call's ID, while the child is admitted
    /// (`docs/site/specs/cron.md` section 8.2).
    pub(crate) cron_runs: Mutex<HashMap<ToolCallId, super::cron::run::CronDelegation>>,
    /// A signal per session a subagent wait watches, sent when something it
    /// reads may have changed (see [`Engine::watch_subagent`]). An entry
    /// lives while a wait holds its receiver.
    pub(super) subagent_changes: Mutex<HashMap<SessionId, tokio::sync::watch::Sender<()>>>,
}

/// How long a subagent wait goes without a signal before it rechecks what it
/// waits for anyway: a safety net, should a change ever slip past
/// [`Engine::subagent_changed`].
const SUBAGENT_WAIT_RECHECK: std::time::Duration = std::time::Duration::from_secs(5);

/// The longest pause between retries of a background delegate's completion
/// that failed for a reason no session change will clear.
const BACKGROUND_COMPLETION_RETRY_CAP: std::time::Duration = std::time::Duration::from_secs(5);

/// The pauses between retries of a background delegate's completion: from
/// 100 ms, doubling up to [`BACKGROUND_COMPLETION_RETRY_CAP`].
fn background_completion_backoff() -> cookie_agent_identity::Backoff {
    cookie_agent_identity::Backoff::new(
        std::time::Duration::from_millis(100),
        BACKGROUND_COMPLETION_RETRY_CAP,
    )
}

/// Waits for `changes` to signal, or [`SUBAGENT_WAIT_RECHECK`] at most.
pub(super) async fn subagent_changed_or_recheck(changes: &mut tokio::sync::watch::Receiver<()>) {
    if let Ok(Err(_)) = tokio::time::timeout(SUBAGENT_WAIT_RECHECK, changes.changed()).await {
        // No sender: nothing will signal, so only the recheck is left.
        tokio::time::sleep(SUBAGENT_WAIT_RECHECK).await;
    }
}

/// Whether appending `event` to a session may change what a wait on it as a
/// subagent reads: its status, its pending mail, or whether it ended.
pub(super) fn changes_subagent_waits(event: &Event) -> bool {
    matches!(
        event,
        Event::RunStarted { .. }
            | Event::RunFinished { .. }
            | Event::DelegateChildTerminated { .. }
            | Event::ProducerMessageAccepted { .. }
            | Event::ProducerMessageDiscarded { .. }
    )
}

/// The roots delegation reconciliation works through (see
/// [`DelegationRuntimeState::recovery_roots`]).
#[derive(Default)]
pub(crate) struct RecoveryRoots {
    /// Asked for by an adoption, for the next pass.
    pub(crate) requested: HashSet<SessionId>,
    /// Taken by the pass that is running.
    pub(crate) running: HashSet<SessionId>,
    /// Taken by a pass that failed: the next pass goes through them again,
    /// but nothing waits on them meanwhile.
    pub(crate) deferred: HashSet<SessionId>,
}

impl Default for DelegationRuntimeState {
    fn default() -> Self {
        Self {
            inflight: Mutex::new(HashMap::new()),
            acp_choices: Mutex::new(HashMap::new()),
            job_acp_choices: Mutex::new(HashMap::new()),
            by_session: Mutex::new(HashMap::new()),
            queue: Mutex::new(VecDeque::new()),
            admission: tokio::sync::Mutex::new(()),
            reconciliation_running: AtomicBool::new(false),
            reconciliation_requested: AtomicBool::new(false),
            recovery_stale_producers: Mutex::new(Vec::new()),
            // Generation zero is the "never admitted" sentinel.
            next_admission_generation: AtomicU64::new(1),
            admission_tasks: Mutex::new(Vec::new()),
            admission_blocking_tasks: Mutex::new(Vec::new()),
            admission_tasks_closing: AtomicBool::new(false),
            recovery_waiters: Mutex::new(HashSet::new()),
            cron_runs: Mutex::new(HashMap::new()),
            recovery_pending: Mutex::new(HashMap::new()),
            recovery_roots: Mutex::new(RecoveryRoots::default()),
            recovery_settled: tokio::sync::Notify::new(),
            subagent_changes: Mutex::new(HashMap::new()),
        }
    }
}

impl Engine {
    /// A receiver that is signalled whenever `session` may have changed in
    /// a way a wait on it as a subagent reads: a run started or ended, mail
    /// arrived or was discarded, a producer wake settled, or the session was
    /// deleted. Subscribe before reading the state waited on, so no change
    /// between the read and the wait is missed.
    pub(super) fn watch_subagent(&self, session: SessionId) -> tokio::sync::watch::Receiver<()> {
        let mut changes = self
            .inner
            .delegation
            .subagent_changes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        changes.retain(|_, sender| sender.receiver_count() > 0);
        changes
            .entry(session)
            .or_insert_with(|| tokio::sync::watch::channel(()).0)
            .subscribe()
    }

    /// Signals the waits watching `session`; see [`Self::watch_subagent`].
    pub(super) fn subagent_changed(&self, session: SessionId) {
        let mut changes = self
            .inner
            .delegation
            .subagent_changes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(sender) = changes.get(&session) {
            if sender.receiver_count() == 0 {
                changes.remove(&session);
            } else {
                sender.send_replace(());
            }
        }
    }

    pub(crate) fn validate_resume_target(
        &self,
        parent_session_id: SessionId,
        resume_session_id: SessionId,
        agent_type: &cookie_agent_protocol::AgentId,
        preset: Option<&str>,
    ) -> Result<Arc<session::SessionProjection>, EngineError> {
        if resume_session_id == parent_session_id {
            return Err(EngineError::ToolFailed(
                "resume_session_id cannot reference the delegating session itself".into(),
            ));
        }
        let mut cursor = parent_session_id;
        let mut visited = std::collections::HashSet::new();
        while visited.insert(cursor) {
            let current = self.inner.store.get(cursor)?;
            let SessionOrigin::Delegated {
                parent_session_id, ..
            } = current.meta.origin
            else {
                break;
            };
            if parent_session_id == resume_session_id {
                return Err(EngineError::ToolFailed(
                    "resume_session_id cannot reference an ancestor session".into(),
                ));
            }
            cursor = parent_session_id;
        }
        let resumed = self.inner.store.get(resume_session_id).map_err(|_| {
            EngineError::ToolFailed(format!("resume session {resume_session_id} was not found"))
        })?;
        let direct_child = matches!(
            resumed.meta.origin,
            SessionOrigin::Delegated {
                parent_session_id: owner,
                ..
            } if owner == parent_session_id
        ) && self.inner.delegation_events.entries().iter().any(|entry| {
            entry.reservation.parent_session_id == parent_session_id
                && entry.reservation.child_session_id == resume_session_id
        });
        if !direct_child {
            return Err(EngineError::ToolFailed(
                "resume session is not a prior direct child of the delegating parent".into(),
            ));
        }
        if &resumed.meta.creation_selection.agent != agent_type {
            return Err(EngineError::ToolFailed(
                "resume session agent does not match the requested agent".into(),
            ));
        }
        if resumed.meta.creation_selection.preset.as_deref() != preset {
            return Err(EngineError::ToolFailed(
                "resume target belongs to a different agent preset".into(),
            ));
        }
        if let Some(record) = self
            .inner
            .delegation
            .by_session
            .lock()
            .map_err(|_| EngineError::ActorStopped)?
            .get(&resume_session_id)
            .copied()
            && matches!(
                record.state,
                DelegationState::Queued | DelegationState::Starting
            )
        {
            return Err(EngineError::ToolFailed(format!(
                "resume session already has in-flight delegation {} in {} state",
                record.invocation_id,
                if record.state == DelegationState::Queued {
                    "queued"
                } else {
                    "starting"
                }
            )));
        }
        Ok(resumed)
    }

    fn delegated_context_seed(
        &self,
        parent_session_id: SessionId,
    ) -> Result<Vec<DelegatedContextTurn>, EngineError> {
        let history = self.history_for_delegation(parent_session_id)?;
        Ok(context_seed_from_history(history))
    }

    pub(super) fn is_delegate_call_result(
        &self,
        session: SessionId,
        run: RunId,
        tool_call_id: ToolCallId,
        result: &ToolResult,
    ) -> bool {
        let Ok(parent) = self.inner.store.get(session) else {
            return false;
        };
        if parent
            .runs
            .get(&run)
            .and_then(|run| run.pending_calls.get(&tool_call_id))
            .is_none_or(|name| !super::cron::run::is_delegating_tool(name))
        {
            return false;
        }
        self.inner
            .delegation_events
            .get(invocation_id(session, run, tool_call_id))
            .is_some_and(|entry| {
                entry.reservation.parent_session_id == session
                    && entry.reservation.parent_run_id == run
                    && entry.reservation.parent_tool_call_id == tool_call_id
                    && crate::delegation_api::delegate_result_matches_child(
                        result,
                        entry.reservation.child_session_id,
                    )
            })
    }

    /// Serializes the durable parent backlink per invocation. Every admission
    /// path re-checks under this barrier; only the first appends it.
    pub(super) async fn ensure_parent_link(
        &self,
        parent_session_id: SessionId,
        parent_run_id: RunId,
        parent_tool_call_id: ToolCallId,
        child_session_id: SessionId,
    ) -> Result<(), EngineError> {
        self.on_actor(parent_session_id, move |engine| {
            let linked = engine
                .inner
                .store
                .log(parent_session_id)?
                .state()
                .call_linked(parent_tool_call_id, child_session_id);
            if !linked {
                engine.append_direct(
                    parent_session_id,
                    Some(parent_run_id),
                    super::event_origin("engine:delegation"),
                    Event::ToolCallLinked {
                        tool_call_id: parent_tool_call_id,
                        child_session_id,
                    },
                )?;
            }
            Ok(())
        })
        .await
    }

    pub(super) async fn terminal_parent_delegate(
        &self,
        parent_session_id: SessionId,
        parent_run_id: RunId,
        parent_tool_call_id: ToolCallId,
    ) -> Result<bool, EngineError> {
        let parent = self.inner.store.get(parent_session_id)?;
        let Some(run) = parent.runs.get(&parent_run_id) else {
            return Ok(true);
        };
        if !matches!(
            run.status,
            SessionStatus::Cancelled | SessionStatus::Failed | SessionStatus::Completed
        ) {
            return Ok(false);
        }
        if run
            .pending_calls
            .get(&parent_tool_call_id)
            .is_some_and(|tool| super::cron::run::is_delegating_tool(tool))
        {
            let result = cancelled_delegate_result_with_reason(
                None,
                None,
                "parent run was already terminal",
            );
            self.append(
                parent_session_id,
                Some(parent_run_id),
                super::event_origin("engine:delegation"),
                Event::ToolCallTerminated {
                    termination: ToolCallTermination {
                        tool_call_id: parent_tool_call_id,
                        owner: self.tool_call_owner(
                            parent_session_id,
                            parent_run_id,
                            parent_tool_call_id,
                        )?,
                        outcome: ToolTerminationOutcome::Cancelled,
                        result: Some(result),
                        error: Some(SafeToolError {
                            code: safe_code("parent_terminal"),
                            message: safe_error("parent run was already terminal"),
                        }),
                        presentation: None,
                    },
                },
            )
            .await?;
        }
        Ok(true)
    }

    /// Admits a delegate invocation, creates/attaches its child, and starts the
    /// invocation-derived child run exactly once.
    pub async fn delegate_invoke(
        &self,
        invocation: DelegateInvocation,
    ) -> Result<DelegateHandle, EngineError> {
        let invocation_id = invocation_id(
            invocation.parent_session_id,
            invocation.parent_run_id,
            invocation.parent_tool_call_id,
        );
        let mut admission =
            AdmissionGuard::begin(self.inner.clone(), invocation_id, invocation.parent_run_id);
        admission.set_parent(invocation.parent_session_id, invocation.parent_tool_call_id);
        // The admission task, rather than this observer, owns the durable start
        // confirmation and therefore survives a dropped caller future.
        let (reply, receiver) = oneshot::channel();
        let engine = self.clone();
        let generation = admission.generation;
        let Some(runtime) = tokio::runtime::Handle::try_current().ok() else {
            return Err(EngineError::ActorStopped);
        };
        if !self.spawn_admission_task(&runtime, async move {
            let result = engine
                .delegate_invoke_admitted(invocation, invocation_id, generation)
                .await;
            let _ = reply.send(result);
        }) {
            return Err(EngineError::ActorStopped);
        }
        let result = receiver.await.map_err(|_| EngineError::ActorStopped)?;
        if result.is_ok() {
            admission.handoff();
        } else {
            admission.complete();
        }
        result
    }

    pub(super) async fn delegate_invoke_admitted(
        &self,
        invocation: DelegateInvocation,
        invocation_id: InvocationId,
        generation: u64,
    ) -> Result<DelegateHandle, EngineError> {
        if invocation
            .prompt
            .starts_with(super::skills::RESERVED_STAGED_SKILL_PREFIX)
        {
            return Err(EngineError::ToolFailed(
                "delegate prompt uses a reserved staged-skill prefix".into(),
            ));
        }
        // The runtimes a root names start before anything is reserved, and
        // outside the admission lock: a template may take seconds to start.
        // A runtime that does not start fails the call with nothing created.
        let cron = self.cron_delegation(invocation.parent_tool_call_id);
        let delegated_attachments = match &invocation.capabilities {
            _ if cron.is_some() => cron.as_ref().map(|cron| cron.attachments.clone()),
            Some(capabilities) => {
                if invocation.resume_session_id.is_some() {
                    return Err(EngineError::ToolFailed(
                        "capabilities cannot be combined with resume_session_id: a resumed subagent keeps its own attachments".into(),
                    ));
                }
                let parent = self.inner.store.get(invocation.parent_session_id)?;
                Some(
                    self.open_delegated_capabilities(&parent, capabilities)
                        .await?,
                )
            }
            None => None,
        };
        let admission_guard = self.inner.delegation.admission.lock().await;
        let staged_skill = self
            .inner
            .skills_runtime
            .pending_forks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&invocation.parent_tool_call_id)
            .map(super::skills::PreparedSkillInvocation::staged_payload);
        if invocation.resume_session_id.is_some() && invocation.inherit_context {
            return Err(EngineError::ToolFailed(
                "resume and inherit_context cannot both be set".into(),
            ));
        }
        let resume_session_id = invocation
            .resume_session_id
            .as_deref()
            .map(|reference| {
                self.resolve_subagent_target(
                    invocation.parent_session_id,
                    reference,
                    SubagentScope::DirectChildren,
                )
            })
            .transpose()?;
        if let Some(existing) = self.delegation_event_get(invocation_id).await?
            && existing.child_run_id.is_some()
        {
            validate_redelivery_mode(existing.request.background, invocation.background)?;
            let request_matches = existing.reservation.parent_session_id
                == invocation.parent_session_id
                && existing.reservation.parent_run_id == invocation.parent_run_id
                && existing.reservation.parent_tool_call_id == invocation.parent_tool_call_id
                && existing.agent == invocation.agent
                && existing.request.description == invocation.description
                && existing.request.prompt == invocation.prompt
                && existing.request.resume_session_id == resume_session_id
                && existing.request.inherit_context == invocation.inherit_context
                && existing.request.staged_skill == staged_skill
                && existing.request.model == invocation.model
                && existing.request.effort == invocation.effort;
            if !request_matches {
                return Err(EngineError::ToolFailed(
                    "delegate redelivery does not match its durable reservation".into(),
                ));
            }
            let registry_owns_invocation = self
                .inner
                .delegation
                .by_session
                .lock()
                .map_err(|_| EngineError::ActorStopped)?
                .get(&existing.reservation.child_session_id)
                .is_some_and(|record| record.invocation_id == invocation_id);
            if existing.run_attached || registry_owns_invocation {
                if existing.request.background && registry_owns_invocation {
                    let producer_missing = self
                        .inner
                        .delegation
                        .by_session
                        .lock()
                        .map_err(|_| EngineError::ActorStopped)?
                        .get(&existing.reservation.child_session_id)
                        .is_some_and(|record| {
                            !record.notification_sent && record.producer_id.is_none()
                        });
                    if producer_missing {
                        let mut guard = self
                            .register_background_delegation_producer(
                                existing.reservation.parent_session_id,
                                invocation_id,
                            )
                            .await?;
                        let mut records = self
                            .inner
                            .delegation
                            .by_session
                            .lock()
                            .map_err(|_| EngineError::ActorStopped)?;
                        if let Some(record) = records
                            .get_mut(&existing.reservation.child_session_id)
                            .filter(|record| {
                                record.invocation_id == invocation_id
                                    && record.producer_id.is_none()
                            })
                        {
                            record.producer_id = Some(guard.producer_id);
                            guard.handoff();
                        }
                    }
                }
                return Ok(DelegateHandle {
                    invocation_id,
                    child_session_id: existing.reservation.child_session_id,
                    child_run_id: existing.child_run_id,
                });
            }
        }
        let parent = self.inner.store.get(invocation.parent_session_id)?;
        if parent
            .runs
            .get(&invocation.parent_run_id)
            .is_some_and(|run| run.status == SessionStatus::Interrupted)
            && self.delegation_event_get(invocation_id).await?.is_none()
        {
            return Err(EngineError::ToolFailed(
                "delegate parent run is interrupted; use recovery".into(),
            ));
        }
        let active_parent = self
            .inner
            .sessions
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&invocation.parent_run_id)
            .cloned()
            .ok_or_else(|| EngineError::ToolFailed("delegate parent run is not active".into()))?;
        let parent_policy = Arc::clone(&active_parent.policy);
        // A direct child whose agent is gone cannot be resumed, whatever the
        // parent's own run still knows of that agent (setup spec, section 7).
        if let Some(resumed) = resume_session_id
            && matches!(
                self.inner.store.origin(resumed),
                Ok(SessionOrigin::Delegated { parent_session_id, .. })
                    if parent_session_id == invocation.parent_session_id
            )
            && let Some(refusal) = self.deleted_subagent_refusal(resumed)
        {
            return Err(EngineError::ToolFailed(refusal));
        }
        // A cron job's run now names its agent itself: any agent but an
        // internal one, within the depth (cron spec section 8.2).
        let depth_ceiling = self.delegation_ceiling(&parent_policy, cron.is_some())?;
        let target_allowed = cron.is_some()
            || parent_policy
                .agent
                .delegation
                .as_ref()
                .is_some_and(|delegation| delegation.targets.contains(&invocation.agent));
        if !target_allowed && parent_policy.names_unknown_target(&invocation.agent) {
            return Err(EngineError::ToolFailed(
                parent_policy.delegate_refusal(&invocation.agent),
            ));
        }
        if !target_allowed || session_depth(&parent.meta.origin) >= depth_ceiling {
            return Err(EngineError::ToolFailed(
                "delegate target or depth is not allowed".into(),
            ));
        }
        let resume_child = resume_session_id
            .map(|resume_session_id| {
                self.validate_resume_target(
                    invocation.parent_session_id,
                    resume_session_id,
                    &invocation.agent,
                    parent_policy.preset.as_deref(),
                )
            })
            .transpose()?;
        let child_agent = resolve_agent(&parent_policy.registry, &invocation.agent)?;
        let delegable_mode = if cron.is_some() {
            !matches!(
                child_agent.document.frontmatter.mode,
                cookie_agent_config::AgentMode::Internal
            )
        } else {
            matches!(
                child_agent.document.frontmatter.mode,
                cookie_agent_config::AgentMode::Subagent | cookie_agent_config::AgentMode::All
            )
        };
        if !child_agent.document.frontmatter.enabled || !delegable_mode {
            return Err(EngineError::DisabledAgent(invocation.agent));
        }
        let acp_child = child_agent.acp.is_some();
        if invocation.inherit_context && (parent_policy.acp_agent().is_some() || acp_child) {
            return Err(EngineError::ToolFailed(
                "ACP agents cannot inherit contexts. Consider delegating with a more informative prompt with relevant file or machine references instead".into(),
            ));
        }
        if !acp_child && let Some(error) = crate::policy::unavailable_error(child_agent) {
            return Err(error);
        }
        let fallback_index = active_parent.fallback_index.load(Ordering::Acquire) as usize;
        let inherited = parent_policy.active_suffix(fallback_index);
        if let Some(effort) = invocation.effort
            && effort > cookie_agent_protocol::EFFORT_MAX
        {
            return Err(EngineError::ToolFailed(format!(
                "effort {effort} is out of range: pass 0 to {} (0 the model's least thinking, {} its most), or a negative number for each model's default level",
                cookie_agent_protocol::EFFORT_MAX,
                cookie_agent_protocol::EFFORT_MAX
            )));
        }
        // What `model` and `effort` ask for is resolved now, so a bad value
        // fails the call, and a queued delegation starts on what its call
        // asked (`docs/site/specs/delegate-model-effort.md` sections 3-5).
        let chosen_chain = if acp_child
            || (invocation.model.is_none() && invocation.effort.is_none_or(|effort| effort < 0))
        {
            None
        } else {
            let runtime = parent_policy.runtime.as_ref();
            let base = if child_agent.resolved_fallback.is_empty() {
                inherited
                    .iter()
                    .map(|binding| binding.selection.clone())
                    .collect()
            } else {
                policy::available_chain(child_agent, runtime).collect()
            };
            let mut chain = model_choice::native_chain(
                runtime,
                crate::runtime_snapshot::ModelVariables::of(&self.inner.config.load().runtime),
                base,
                invocation.model.as_deref(),
            )
            .map_err(EngineError::ToolFailed)?;
            model_choice::apply_effort(runtime, &mut chain, invocation.effort.unwrap_or(-1));
            Some(chain)
        };
        let child_selection = child_agent
            .resolved_fallback
            .iter()
            .filter_map(|fallback| match fallback {
                crate::runtime_snapshot::ResolvedAgentFallback::Selection { selection, .. } => {
                    Some(selection)
                }
                crate::runtime_snapshot::ResolvedAgentFallback::ParentModel { .. } => None,
            })
            .find(|selection| {
                parent_policy
                    .runtime
                    .models
                    .model(&selection.model)
                    .is_some_and(|model| {
                        model.model.status
                            == cookie_agent_models::compiler::CompiledModelStatus::Available
                    })
            })
            .cloned()
            .or_else(|| {
                if child_agent.resolved_fallback.is_empty() {
                    inherited.first().map(|binding| binding.selection.clone())
                } else {
                    None
                }
            })
            .or_else(|| {
                acp_child
                    .then(|| cookie_agent_protocol::acp_model_selection(&child_agent.document.id))
            })
            .ok_or_else(|| EngineError::ToolFailed("delegate child has no model suffix".into()))?;
        let child_selection = chosen_chain
            .as_ref()
            .and_then(|chain| chain.first().cloned())
            .unwrap_or(child_selection);
        // The child session does not exist yet: its creation snapshot takes
        // the parent's machines and project, and each of its runs freezes
        // its own.
        let child_policy = if acp_child {
            // An ACP subagent names no model; it runs on the one runtime of
            // the child's attachments (the parent's, or the delegated
            // capabilities) that offers it, and is refused at once without
            // one.
            if let Some(offers) = child_agent.acp.as_ref()
                && invocation.resume_session_id.is_none()
            {
                let attachments = match &delegated_attachments {
                    Some(attachments) => attachments.clone(),
                    None => self.inherited_attachments(
                        &*self.inner.store.get(invocation.parent_session_id)?,
                    )?,
                };
                let mut attached = Vec::new();
                for attachment in &attachments {
                    if !attached.contains(&attachment.runtime_id) {
                        attached.push(attachment.runtime_id.clone());
                    }
                }
                // The first of its capabilities that offers it runs it.
                let placed = offers
                    .place(&attached, None, None)
                    .map_err(EngineError::Acp)?;
                // A `model` is one of the agent's own values, as it last
                // offered them there; an agent never started there offers
                // none yet, and the value is tried when it starts.
                if let Some(model) = invocation.model.as_deref() {
                    model_choice::check_acp_model(
                        &parent_policy.runtime,
                        child_agent.document.id.as_str(),
                        model,
                        &placed.known.options,
                    )
                    .map_err(EngineError::ToolFailed)?;
                }
            }
            policy::freeze_acp_agent_policy(
                child_agent,
                Arc::clone(&parent_policy.registry),
                Arc::clone(&parent_policy.runtime),
                depth_ceiling,
                true,
                policy::ResultLimits::from_config(&self.inner.config.load().runtime),
                parent_policy.model_retry,
                &self.memory_variables(invocation.parent_session_id),
            )?
            .0
        } else if let Some(chain) = &chosen_chain {
            freeze_delegated_chain_policy(
                child_agent,
                &parent_policy,
                inherited,
                chain,
                depth_ceiling,
                policy::ResultLimits::from_config(&self.inner.config.load().runtime),
                &self.memory_variables(invocation.parent_session_id),
            )?
        } else {
            freeze_delegated_child_policy(
                child_agent,
                &parent_policy,
                &child_selection,
                inherited,
                depth_ceiling,
                policy::ResultLimits::from_config(&self.inner.config.load().runtime),
                &self.memory_variables(invocation.parent_session_id),
            )?
        };
        let seeded_context = if invocation.inherit_context {
            self.delegated_context_seed(invocation.parent_session_id)?
        } else {
            Vec::new()
        };
        let proposed_title = super::titles::delegated_title(
            &invocation.description,
            self.inner.config.load().runtime.session_title.max_chars,
        )?;
        let title = resume_child
            .as_ref()
            .and_then(|child| child.meta.title.clone())
            .unwrap_or(proposed_title);
        let request = DelegateRequestPayload {
            description: invocation.description,
            prompt: invocation.prompt,
            title,
            resume_session_id,
            inherit_context: invocation.inherit_context,
            seeded_context,
            background: invocation.background,
            staged_skill,
            model: invocation.model.clone(),
            effort: invocation.effort,
        };
        let root_session_id = match parent.meta.origin {
            SessionOrigin::Delegated {
                root_session_id, ..
            } => root_session_id,
            _ => parent.meta.session_id,
        };
        let resumed_running = if resume_child
            .as_ref()
            .is_some_and(|child| child.status == SessionStatus::Running)
        {
            let record = self
                .inner
                .delegation
                .by_session
                .lock()
                .map_err(|_| EngineError::ActorStopped)?
                .get(
                    &resume_child
                        .as_ref()
                        .expect("checked resume child")
                        .meta
                        .session_id,
                )
                .copied()
                .ok_or_else(|| {
                    EngineError::ToolFailed(
                        "running resume session has no active delegation record".into(),
                    )
                })?;
            let run_id = record.child_run_id.ok_or_else(|| {
                EngineError::ToolFailed("running resume session has no active run".into())
            })?;
            Some((run_id, record))
        } else {
            None
        };
        let fresh_counts_slot =
            invocation.background && !matches!(parent.meta.origin, SessionOrigin::Delegated { .. });
        let counts_slot = resumed_running
            .map(|(_, record)| record.counts_slot)
            .unwrap_or(fresh_counts_slot);
        let queued = resumed_running.is_none()
            && fresh_counts_slot
            && self.background_slot_unavailable(root_session_id)?;
        if queued && self.background_queue_full(root_session_id)? {
            return Err(EngineError::ToolFailed(format!(
                "delegate admission denied: background queue is full for concurrency limit {}",
                self.inner
                    .config
                    .load()
                    .runtime
                    .delegation
                    .max_concurrency
                    .unwrap_or(4)
            )));
        }
        let mut producer_guard = if invocation.background {
            Some(
                self.register_background_delegation_producer(
                    invocation.parent_session_id,
                    invocation_id,
                )
                .await?,
            )
        } else {
            None
        };
        let child = match self
            .create_child(
                invocation.parent_session_id,
                invocation.parent_run_id,
                invocation.parent_tool_call_id,
                &invocation.agent,
                child_policy,
                request,
                Some((invocation_id, generation)),
                delegated_attachments,
            )
            .await
        {
            Ok(child) => child,
            Err(error) => {
                if is_delegation_event_append_failure(&error) {
                    let result = delegate_failure_result(
                        None,
                        None,
                        "delegate reservation event append failed",
                    );
                    self.resolve_delegate_failure_if_pending(
                        invocation.parent_session_id,
                        invocation.parent_run_id,
                        invocation.parent_tool_call_id,
                        result,
                    )
                    .await?;
                }
                return Err(error);
            }
        };
        self.transfer_pending_skill_fork(invocation.parent_tool_call_id, child.session_id);
        self.publish_admission_child(invocation_id, generation, child.session_id)?;
        let entry = self
            .delegation_event_get(invocation_id)
            .await?
            .ok_or_else(|| EngineError::ToolFailed("delegate reservation disappeared".into()))?;
        if let Some(guard) = producer_guard.as_mut() {
            let mut records = self
                .inner
                .delegation
                .by_session
                .lock()
                .map_err(|_| EngineError::ActorStopped)?;
            if let Some(record) = records.get_mut(&child.session_id).filter(|record| {
                record.invocation_id == invocation_id && record.producer_id.is_none()
            }) {
                record.producer_id = Some(guard.producer_id);
                guard.handoff();
            }
        }
        #[cfg(test)]
        let skill_fork_hook = if entry.request.staged_skill.is_some() {
            self.inner
                .test_hooks
                .skill_fork_reservation_hook
                .lock()
                .expect("skill fork reservation hook lock poisoned")
                .take()
        } else {
            None
        };
        #[cfg(test)]
        if let Some(hook) = skill_fork_hook {
            if let Some(reached) = hook
                .reached
                .lock()
                .expect("skill fork reservation reached lock poisoned")
                .take()
            {
                let _ = reached.send(());
            }
            hook.release.notified().await;
        }
        if resume_child.is_some() {
            self.inner
                .delegation
                .queue
                .lock()
                .map_err(|_| EngineError::ActorStopped)?
                .retain(|session_id| *session_id != child.session_id);
        }
        if let Some((child_run_id, previous_record)) = resumed_running {
            if entry.child_run_id == Some(child_run_id)
                && (entry.run_attached || previous_record.invocation_id == invocation_id)
            {
                return Ok(DelegateHandle {
                    invocation_id,
                    child_session_id: child.session_id,
                    child_run_id: Some(child_run_id),
                });
            }
            let delegation_events = self.inner.delegation_events.clone();
            self.spawn_admission_blocking(move || {
                delegation_events.mark_run_attached(invocation_id, child_run_id)
            })
            .await?;
            #[cfg(test)]
            self.wait_for_resume_test_hook(&self.inner.test_hooks.resume_attachment_hook)
                .await;
            if let Err(error) = self.publish_resume_admission_target(
                invocation_id,
                generation,
                child.session_id,
                child_run_id,
                previous_record,
            ) {
                self.mark_delegation_finished(invocation_id, SessionStatus::Cancelled)
                    .await?;
                return Err(error);
            }
            let handle = DelegateHandle {
                invocation_id,
                child_session_id: child.session_id,
                child_run_id: Some(child_run_id),
            };
            let monitor_release = if invocation.background || counts_slot {
                match self.spawn_background_monitor_gated(handle) {
                    Ok(release) => Some(release),
                    Err(error) => {
                        self.mark_delegation_finished(invocation_id, SessionStatus::Cancelled)
                            .await?;
                        return Err(error);
                    }
                }
            } else {
                None
            };
            #[cfg(test)]
            if let Some(hook) = {
                self.inner
                    .test_hooks
                    .resume_admission_hook
                    .lock()
                    .expect("resume admission hook lock poisoned")
                    .clone()
            } {
                if let Some(reached) = hook
                    .reached
                    .lock()
                    .expect("resume admission reached lock poisoned")
                    .take()
                {
                    let _ = reached.send(());
                }
                hook.release.notified().await;
            }
            let child_session_id = child.session_id;
            let input = entry.request.prompt.clone();
            let admission = match self
                .on_actor(child_session_id, move |engine| {
                    engine.active_run_in(child_session_id, child_run_id)?;
                    if !engine.run_is_running(child_session_id, child_run_id)? {
                        return Ok(DelegatedResumeAdmission {
                            accepted: false,
                            admission_seq: None,
                        });
                    }
                    engine.append_direct(
                        child_session_id,
                        Some(child_run_id),
                        super::event_origin("engine:delegation"),
                        Event::UserInputAdmitted {
                            content: input.into(),
                            client_input_id: None,
                        },
                    )?;
                    engine.clear_skill_turn_state(child_session_id);
                    let admission_seq = engine
                        .inner
                        .store
                        .get(child_session_id)?
                        .meta
                        .last_event_seq;
                    Ok(DelegatedResumeAdmission {
                        accepted: true,
                        admission_seq: Some(admission_seq),
                    })
                })
                .await
            {
                Ok(admission) => admission,
                Err(error) => {
                    self.mark_delegation_finished(invocation_id, SessionStatus::Cancelled)
                        .await?;
                    return Err(error);
                }
            };
            if !admission.accepted {
                self.mark_delegation_finished(invocation_id, SessionStatus::Cancelled)
                    .await?;
                return Err(EngineError::ToolFailed(
                    "resume session stopped before its prompt was admitted".into(),
                ));
            }
            let Some(admission_seq) = admission.admission_seq else {
                self.mark_delegation_finished(invocation_id, SessionStatus::Cancelled)
                    .await?;
                let _ = self.cancel_run_durably(
                    child_run_id,
                    Some("resume admission sequence was not published".into()),
                );
                return Err(EngineError::ToolFailed(
                    "resume admission sequence is missing".into(),
                ));
            };
            if let Err(error) =
                self.publish_resume_admission_seq(invocation_id, generation, admission_seq)
            {
                drop(monitor_release);
                self.rollback_running_resume(
                    invocation_id,
                    child.session_id,
                    child_run_id,
                    admission_seq,
                    previous_record,
                    SessionStatus::Cancelled,
                )
                .await?;
                return Err(error);
            }
            #[cfg(test)]
            self.wait_for_resume_test_hook(&self.inner.test_hooks.resume_rollback_hook)
                .await;
            if !self.admission_generation_live(invocation_id, generation) {
                drop(monitor_release);
                self.rollback_running_resume(
                    invocation_id,
                    child.session_id,
                    child_run_id,
                    admission_seq,
                    previous_record,
                    SessionStatus::Cancelled,
                )
                .await?;
                return Err(EngineError::ToolFailed(
                    "delegate admission was abandoned".into(),
                ));
            }
            let registry_failed = {
                match self.inner.delegation.by_session.lock() {
                    Ok(mut records) => {
                        let record = DelegationRecord {
                            parent_session_id: invocation.parent_session_id,
                            parent_run_id: invocation.parent_run_id,
                            parent_tool_call_id: invocation.parent_tool_call_id,
                            invocation_id,
                            root_session_id,
                            child_run_id: Some(child_run_id),
                            state: DelegationState::Running,
                            background: invocation.background,
                            counts_slot,
                            notification_sent: false,
                            producer_id: producer_guard.as_ref().map(|guard| guard.producer_id),
                            monitor_started: monitor_release.is_some(),
                            foreground_waiting: !invocation.background,
                        };
                        debug_assert!(record.background || record.producer_id.is_none());
                        records.insert(child.session_id, record);
                        false
                    }
                    Err(_) => true,
                }
            };
            if registry_failed {
                drop(monitor_release);
                self.rollback_running_resume(
                    invocation_id,
                    child.session_id,
                    child_run_id,
                    admission_seq,
                    previous_record,
                    SessionStatus::Cancelled,
                )
                .await?;
                return Err(EngineError::ActorStopped);
            }
            if let Some(release) = monitor_release
                && release.send(()).is_err()
            {
                self.rollback_running_resume(
                    invocation_id,
                    child.session_id,
                    child_run_id,
                    admission_seq,
                    previous_record,
                    SessionStatus::Cancelled,
                )
                .await?;
                return Err(EngineError::ActorStopped);
            }
            if !self.admission_generation_live(invocation_id, generation) {
                self.rollback_running_resume(
                    invocation_id,
                    child.session_id,
                    child_run_id,
                    admission_seq,
                    previous_record,
                    SessionStatus::Cancelled,
                )
                .await?;
                return Err(EngineError::ToolFailed(
                    "delegate admission was abandoned".into(),
                ));
            }
            if let Some(guard) = producer_guard.as_mut() {
                guard.handoff();
            }
            return Ok(handle);
        }
        let record = DelegationRecord {
            parent_session_id: invocation.parent_session_id,
            parent_run_id: invocation.parent_run_id,
            parent_tool_call_id: invocation.parent_tool_call_id,
            invocation_id,
            root_session_id,
            child_run_id: None,
            state: if queued {
                DelegationState::Queued
            } else {
                DelegationState::Starting
            },
            background: invocation.background,
            counts_slot,
            notification_sent: false,
            producer_id: producer_guard.as_ref().map(|guard| guard.producer_id),
            monitor_started: false,
            foreground_waiting: !invocation.background,
        };
        debug_assert!(record.background || record.producer_id.is_none());
        self.inner
            .delegation
            .by_session
            .lock()
            .map_err(|_| EngineError::ActorStopped)?
            .insert(child.session_id, record);
        if let Some(guard) = producer_guard.as_mut() {
            guard.handoff();
        }
        if queued {
            let position = {
                let mut queue = self
                    .inner
                    .delegation
                    .queue
                    .lock()
                    .map_err(|_| EngineError::ActorStopped)?;
                queue.push_back(child.session_id);
                u32::try_from(queue.len()).ok()
            };
            if let Err(error) = self
                .append(
                    invocation.parent_session_id,
                    Some(invocation.parent_run_id),
                    super::event_origin("engine:delegation"),
                    Event::delegation_progressed(
                        invocation_id,
                        cookie_agent_protocol::DelegationStage::Queued { position },
                    ),
                )
                .await
            {
                self.inner
                    .delegation
                    .queue
                    .lock()
                    .map_err(|_| EngineError::ActorStopped)?
                    .retain(|session_id| *session_id != child.session_id);
                self.fail_child_before_run(
                    admission_guard,
                    FailedChild {
                        child_session_id: child.session_id,
                        invocation_id,
                        root_session_id,
                        background: true,
                    },
                    "delegate queue event append failed",
                )
                .await?;
                return Err(error);
            }
            return Ok(DelegateHandle {
                invocation_id,
                child_session_id: child.session_id,
                child_run_id: None,
            });
        }
        let child_run_id = match self
            .ensure_delegate_run(&entry, Some((invocation_id, generation)))
            .await
        {
            Ok(run_id) => run_id,
            Err(error) => {
                if is_delegation_event_append_failure(&error) {
                    let result = delegate_failure_result(
                        Some(entry.reservation.child_session_id),
                        child.short_id.as_deref(),
                        "delegate run event confirmation failed",
                    );
                    let _ = self
                        .resolve_delegate_failure_if_pending(
                            entry.reservation.parent_session_id,
                            entry.reservation.parent_run_id,
                            entry.reservation.parent_tool_call_id,
                            result,
                        )
                        .await;
                }
                self.fail_child_before_run(
                    admission_guard,
                    FailedChild {
                        child_session_id: child.session_id,
                        invocation_id,
                        root_session_id,
                        background: invocation.background,
                    },
                    "delegate child startup failed",
                )
                .await?;
                return Err(error);
            }
        };
        #[cfg(test)]
        if let Some(hook) = {
            self.inner
                .test_hooks
                .delegate_run_unrecorded_hook
                .lock()
                .expect("delegate run hook lock")
                .take()
        } {
            if let Some(reached) = hook.reached.lock().expect("reached lock").take() {
                let _ = reached.send(());
            }
            hook.release.notified().await;
        }
        if let Some(record) = self
            .inner
            .delegation
            .by_session
            .lock()
            .map_err(|_| EngineError::ActorStopped)?
            .get_mut(&child.session_id)
        {
            record.child_run_id = Some(child_run_id);
            record.state = DelegationState::Running;
            record.monitor_started = invocation.background;
        }
        let handle = DelegateHandle {
            invocation_id,
            child_session_id: child.session_id,
            child_run_id: Some(child_run_id),
        };
        if invocation.background
            && let Err(error) = self.spawn_background_monitor(handle, None)
        {
            self.release_recovered_monitor(child.session_id, invocation_id);
            let _ = self.cancel_run_durably(
                child_run_id,
                Some("background delegate monitor failed to start".into()),
            );
            drop(admission_guard);
            self.finish_background_or_retry(child.session_id, invocation_id)
                .await;
            return Err(error);
        }
        Ok(handle)
    }

    /// Waits for a child terminal state and returns the bounded model-visible
    /// delegate result. Cancellation retains the child session identity.
    pub fn await_delegate(&self, handle: DelegateHandle) -> DelegateAwait {
        let engine = self.clone();
        DelegateAwait {
            future: Box::pin(async move { engine.await_delegate_inner(handle).await }),
            engine: self.clone(),
            handle,
            completed: false,
        }
    }

    pub(super) async fn await_delegate_inner(
        &self,
        handle: DelegateHandle,
    ) -> Result<ToolResult, EngineError> {
        let mut changes = self.watch_subagent(handle.child_session_id);
        let mut handle = handle;
        loop {
            #[cfg(test)]
            self.inner
                .test_hooks
                .subagent_wait_checks
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            // A queued delegation's handle has no run: the run it waits for
            // is the one the queue starts later, which its record learns.
            if handle.child_run_id.is_none() {
                match self.delegation_start(handle) {
                    DelegationStart::Started(run) => handle.child_run_id = Some(run),
                    DelegationStart::Pending => {
                        subagent_changed_or_recheck(&mut changes).await;
                        continue;
                    }
                    DelegationStart::Never => {}
                }
            }
            let child = match self.inner.store.get(handle.child_session_id) {
                Ok(child) => child,
                Err(_) => {
                    return Ok(delegate_failure_result(
                        Some(handle.child_session_id),
                        None,
                        "child session is missing",
                    ));
                }
            };
            let run_status = match handle.child_run_id {
                Some(run_id) => child.run_outcome(run_id)?.map(|run| run.status),
                None => None,
            };
            let status = match run_status.unwrap_or(child.status) {
                // A status a newer build wrote: the child is not running
                // here, so its delegation ends as interrupted.
                SessionStatus::Unknown => SessionStatus::Interrupted,
                status => status,
            };
            match status {
                SessionStatus::Running | SessionStatus::Idle => {
                    // Classified: a recovered child that runs here holds its
                    // slot rightly, however long it runs, and one whose run is
                    // neither live nor terminal after the recovery's attempt
                    // to close it waits on its owner, which no resume can
                    // hurry. Only a run that died (handled below) still
                    // changes the root's count.
                    self.settle_recovered_monitor(handle.child_session_id, handle.invocation_id);
                    let active = handle.child_run_id.and_then(|run| {
                        self.inner
                            .sessions
                            .active
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .get(&run)
                            .cloned()
                    });
                    if let Some(active) = active {
                        // The child's run ending signals `changes`. Once
                        // cancelled, the token is always ready, so the wait
                        // goes on on `changes` alone while the child winds
                        // down.
                        tokio::select! {
                            () = active.cancellation.cancelled(),
                                if !active.cancellation.is_cancelled() => {},
                            () = subagent_changed_or_recheck(&mut changes) => {},
                        }
                    } else {
                        subagent_changed_or_recheck(&mut changes).await;
                    }
                }
                SessionStatus::Completed
                | SessionStatus::Cancelled
                | SessionStatus::Failed
                | SessionStatus::Interrupted
                | SessionStatus::Unknown => {
                    self.mark_delegation_finished(handle.invocation_id, status)
                        .await?;
                    let result = terminal_delegate_result(
                        &child,
                        handle.child_run_id,
                        status,
                        self.subagent_preview_limits(),
                    );
                    let mut records = self
                        .inner
                        .delegation
                        .by_session
                        .lock()
                        .map_err(|_| EngineError::ActorStopped)?;
                    if let Some(record) = records
                        .get_mut(&handle.child_session_id)
                        .filter(|record| record.invocation_id == handle.invocation_id)
                    {
                        record.state = DelegationState::Finished(status);
                    }
                    drop(records);
                    self.clear_delegate_admissions(handle.invocation_id);
                    return Ok(result);
                }
            }
        }
    }

    /// Whether the delegation behind `handle` has started its child run.
    /// A queued delegation is pending until the queue starts it; one that
    /// ended first (stopped while queued, failed to start) never does.
    fn delegation_start(&self, handle: DelegateHandle) -> DelegationStart {
        let record = self
            .inner
            .delegation
            .by_session
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&handle.child_session_id)
            .copied()
            .filter(|record| record.invocation_id == handle.invocation_id);
        let Some(record) = record else {
            return DelegationStart::Never;
        };
        if let Some(run) = record.child_run_id {
            return DelegationStart::Started(run);
        }
        let finished = self
            .inner
            .delegation_events
            .get(handle.invocation_id)
            .is_some_and(|entry| entry.terminal_status.is_some());
        if !finished
            && matches!(
                record.state,
                DelegationState::Queued | DelegationState::Starting
            )
        {
            DelegationStart::Pending
        } else {
            DelegationStart::Never
        }
    }

    /// The parent stopped waiting for a foreground delegation: its call moved
    /// to the background, or the parent's run was cancelled. The child keeps
    /// running and reports its turns itself; from now on it counts toward
    /// the concurrency limit like a background delegation, and a monitor
    /// finishes its bookkeeping.
    pub(crate) fn release_foreground_delegate(&self, handle: DelegateHandle) {
        let released = {
            let mut records = self
                .inner
                .delegation
                .by_session
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            records
                .get_mut(&handle.child_session_id)
                .filter(|record| {
                    record.invocation_id == handle.invocation_id && record.foreground_waiting
                })
                .map(|record| {
                    record.foreground_waiting = false;
                    record.background = true;
                    record.counts_slot = record.root_session_id == record.parent_session_id;
                    record.monitor_started = true;
                    record.parent_session_id
                })
        };
        let Some(parent) = released else {
            return;
        };
        // The child's running turn now lists among the parent's background
        // calls.
        self.notify_background_changed(parent);
        let engine = self.clone();
        let _ = self.spawn_background_delegation_task(async move {
            let _ = engine.await_delegate_inner(handle).await;
            if let Some(run) = handle.child_run_id {
                engine
                    .deliver_subagent_report_until_done(handle.child_session_id, run)
                    .await;
            }
            engine
                .finish_background_until_done(handle.child_session_id, handle.invocation_id)
                .await;
        });
    }

    /// Whether `child`'s delegation has not started its run yet: it waits
    /// in the delegation queue for a slot, or is starting. Nothing else may
    /// start a run of `child` meanwhile: a message sent to it waits, and the
    /// run that starts with its brief reads it.
    pub(in crate::runtime) fn delegation_not_started(&self, child: SessionId) -> bool {
        self.inner
            .delegation
            .by_session
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&child)
            .is_some_and(|record| {
                record.child_run_id.is_none()
                    && matches!(
                        record.state,
                        DelegationState::Queued | DelegationState::Starting
                    )
            })
    }

    /// Whether a foreground call still waits for `run` of `child`. Until
    /// the delegation records the run it started, a run of a child it is
    /// still starting is that run: the child's turn is live (its
    /// `RunStarted` is out and it is among the active runs) a moment before
    /// the delegation learns its id, and in that moment it must not read
    /// as a turn the child runs on its own.
    pub(super) fn foreground_waits_for(&self, child: SessionId, run: RunId) -> bool {
        self.inner
            .delegation
            .by_session
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&child)
            .is_some_and(|record| {
                record.foreground_waiting
                    && match record.child_run_id {
                        Some(recorded) => recorded == run,
                        None => matches!(
                            record.state,
                            DelegationState::Queued | DelegationState::Starting
                        ),
                    }
            })
    }

    /// Cancels the child run and returns the structured delegate cancellation
    /// result used by the parent tool invocation.
    pub async fn cancel_delegate(&self, handle: DelegateHandle) -> Result<ToolResult, EngineError> {
        let child = match self.inner.store.get(handle.child_session_id) {
            Ok(child) => child,
            Err(_) => {
                return Ok(delegate_failure_result(
                    Some(handle.child_session_id),
                    None,
                    "child session is missing",
                ));
            }
        };
        if !matches!(child.status, SessionStatus::Running | SessionStatus::Idle) {
            return self.await_delegate(handle).await;
        }
        let Some(child_run_id) = handle.child_run_id else {
            return Ok(cancelled_delegate_result(
                handle.child_session_id,
                child.meta.short_id.as_deref(),
                None,
            ));
        };
        let _ = self
            .cancel_run(child_run_id, super::event_origin("engine:delegation"))
            .await;
        self.await_delegate(handle).await
    }

    pub(super) async fn delegation_event_get(
        &self,
        invocation_id: InvocationId,
    ) -> Result<Option<delegation_events::DelegationEntry>, EngineError> {
        let delegation_events = self.inner.delegation_events.clone();
        self.spawn_admission_blocking(move || {
            Ok::<_, EngineError>(delegation_events.get(invocation_id))
        })
        .await
    }

    pub(super) fn clear_delegate_admissions(&self, invocation_id: InvocationId) {
        self.inner
            .delegation
            .inflight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&invocation_id);
    }

    pub(super) async fn resolve_delegate_failure_if_pending(
        &self,
        session_id: SessionId,
        run_id: RunId,
        tool_call_id: ToolCallId,
        result: ToolResult,
    ) -> Result<bool, EngineError> {
        self.on_actor(session_id, move |engine| {
            engine.resolve_delegate_failure_if_pending_direct(
                session_id,
                run_id,
                tool_call_id,
                result,
            )
        })
        .await
    }

    pub(super) fn resolve_delegate_failure_if_pending_direct(
        &self,
        session_id: SessionId,
        run_id: RunId,
        tool_call_id: ToolCallId,
        result: ToolResult,
    ) -> Result<bool, EngineError> {
        let pending = self
            .inner
            .store
            .get(session_id)?
            .runs
            .get(&run_id)
            .is_some_and(|run| {
                run.pending_calls
                    .get(&tool_call_id)
                    .is_some_and(|tool| super::cron::run::is_delegating_tool(tool))
            });
        if !pending {
            return Ok(false);
        }
        self.append_direct(
            session_id,
            Some(run_id),
            super::event_origin("engine:tool-result"),
            Event::ToolCallTerminated {
                termination: ToolCallTermination {
                    tool_call_id,
                    owner: self.tool_call_owner(session_id, run_id, tool_call_id)?,
                    outcome: ToolTerminationOutcome::Failed,
                    result: Some(result),
                    error: Some(SafeToolError {
                        code: safe_code("delegate_failed"),
                        message: safe_error("delegated run failed"),
                    }),
                    presentation: None,
                },
            },
        )?;
        Ok(true)
    }

    pub(super) fn resolve_abandoned_delegate_failure_if_pending_direct(
        &self,
        invocation_id: InvocationId,
        generation: u64,
        session_id: SessionId,
        run_id: RunId,
        tool_call_id: ToolCallId,
        result: ToolResult,
    ) -> Result<bool, EngineError> {
        let mut admissions = self
            .inner
            .delegation
            .inflight
            .lock()
            .map_err(|_| EngineError::ActorStopped)?;
        let still_abandoned = admissions.get(&invocation_id).is_some_and(|entries| {
            entries
                .get(&generation)
                .is_some_and(|entry| entry.cancelled)
                && entries.values().all(|entry| entry.cancelled)
        });
        if !still_abandoned {
            return Ok(false);
        }
        let resolved = self.resolve_delegate_failure_if_pending_direct(
            session_id,
            run_id,
            tool_call_id,
            result,
        )?;
        admissions.remove(&invocation_id);
        Ok(resolved)
    }

    /// The input a delegated child starts with. A task an agent gave with
    /// `delegate_subagent` reads as its parent's first message, in the
    /// `<agent_message>` envelope every later one comes in; the task a
    /// `cron_run` child starts with is the job the engine rendered, which no
    /// agent wrote, so it stays as it is. The parent's call is still pending
    /// whenever the child has yet to start, after a restart too. Should a
    /// session not load, the task goes as it is rather than fail the start.
    fn delegate_input(&self, entry: &delegation_events::DelegationEntry) -> String {
        let reservation = &entry.reservation;
        let from_agent = self
            .inner
            .store
            .get(reservation.parent_session_id)
            .ok()
            .and_then(|parent| {
                parent
                    .runs
                    .get(&reservation.parent_run_id)?
                    .pending_calls
                    .get(&reservation.parent_tool_call_id)
                    .cloned()
            })
            .is_some_and(|tool| tool == "delegate_subagent");
        if !from_agent {
            return entry.request.prompt.clone();
        }
        self.agent_message_envelope(
            reservation.parent_session_id,
            reservation.child_session_id,
            &entry.request.prompt,
        )
        .unwrap_or_else(|_| entry.request.prompt.clone())
    }

    pub(super) async fn ensure_delegate_run(
        &self,
        entry: &delegation_events::DelegationEntry,
        admission: Option<(InvocationId, u64)>,
    ) -> Result<RunId, EngineError> {
        if entry.terminal_status.is_some() {
            return Err(EngineError::ToolFailed(
                "delegate invocation was cancelled before startup".into(),
            ));
        }
        #[cfg(test)]
        if crate::runtime::take_injected_failure(&self.inner.test_hooks.delegate_start_failures) {
            self.inner
                .test_hooks
                .delegate_start_failure_observed
                .notify_one();
            return Err(EngineError::ToolFailed(
                "injected delegate startup failure".into(),
            ));
        }
        if admission.is_some_and(|(invocation_id, generation)| {
            !self.admission_generation_live(invocation_id, generation)
        }) {
            return Err(EngineError::ToolFailed(
                "delegate cancelled before child start".into(),
            ));
        }
        let child = self.inner.store.get(entry.reservation.child_session_id)?;
        if let Some(staged_skill) = &entry.request.staged_skill {
            self.stage_child_skill_from_event(entry.reservation.child_session_id, staged_skill);
        }
        if let Some((invocation_id, generation)) = admission {
            self.mark_admission_starting(invocation_id, generation)?;
        }
        if let Some(run_id) = entry.child_run_id
            && child.run_outcome(run_id)?.is_some()
        {
            if let Some((invocation_id, generation)) = admission {
                self.publish_admission_run(
                    invocation_id,
                    generation,
                    entry.reservation.child_session_id,
                    run_id,
                )?;
                if !self.admission_generation_live(invocation_id, generation) {
                    self.sweep_abandoned_admission(invocation_id, generation)
                        .await?;
                    return Err(EngineError::ToolFailed(
                        "delegate cancelled before child start".into(),
                    ));
                }
            }
            return Ok(run_id);
        }
        let client_run_id = delegate_client_run_id(entry.reservation.invocation_id);
        let existing_run = child
            .runs
            .values()
            .find(|run| run.client_run_id == client_run_id)
            .map(|run| run.id);
        let run_id = match existing_run {
            Some(run_id) => run_id,
            None => match self
                .request(entry.reservation.child_session_id, |reply| {
                    SessionCommand::Start {
                        params: RunStartParams {
                            reset_fallback: false,
                            session: entry.reservation.child_session_id,
                            client_run_id: client_run_id.clone(),
                            selection: child.meta.creation_selection.clone(),
                            content: self.delegate_input(entry).into(),
                        },
                        origin: super::event_origin(cookie_agent_protocol::DELEGATION_ORIGIN),
                        queued_seq: None,
                        admission,
                        reply,
                    }
                })
                .await
            {
                Ok(started) => started.run_id,
                Err(error) => {
                    if let Some((invocation_id, generation)) = admission {
                        self.clear_admission_starting(invocation_id, generation);
                        if !self.admission_generation_live(invocation_id, generation) {
                            self.sweep_abandoned_admission(invocation_id, generation)
                                .await?;
                        }
                    }
                    return Err(error);
                }
            },
        };
        let cancelled = if let Some((invocation_id, generation)) = admission {
            // The Start actor published a newly-created run before delivering
            // its reply. Existing local runs reach the same state here.
            self.publish_admission_run(
                invocation_id,
                generation,
                entry.reservation.child_session_id,
                run_id,
            )?;
            !self.admission_generation_live(invocation_id, generation)
        } else {
            false
        };
        // The actor-owned confirmation must run even after its observer drops:
        // the start reply may already have created the child run.
        #[cfg(test)]
        let confirmation_hook = self
            .inner
            .test_hooks
            .admission_confirmation_hook
            .lock()
            .expect("admission confirmation hook lock poisoned")
            .clone();
        #[cfg(test)]
        if let Some(hook) = confirmation_hook {
            let _ = hook.reached.send(());
            hook.release.wait().await;
        }
        let delegation_events = self.inner.delegation_events.clone();
        let invocation_id = entry.reservation.invocation_id;
        let confirmation = self
            .spawn_admission_blocking(move || {
                delegation_events.mark_run_started(invocation_id, run_id)
            })
            .await;
        if let Err(error) = confirmation {
            // The child already has an active run, so terminally cancel it before
            // the caller resolves the parent through its actor.
            let _ = self.cancel_run_durably(
                run_id,
                Some("delegate run event confirmation failed".into()),
            );
            return Err(error);
        }
        if cancelled {
            if let Some((invocation_id, generation)) = admission {
                self.sweep_abandoned_admission(invocation_id, generation)
                    .await?;
            }
            return Err(EngineError::ToolFailed(
                "delegate cancelled during child start".into(),
            ));
        }
        Ok(run_id)
    }

    fn background_slot_unavailable(&self, root_session_id: SessionId) -> Result<bool, EngineError> {
        let Some(limit) = self.inner.config.load().runtime.delegation.max_concurrency else {
            return Ok(false);
        };
        let running = self
            .inner
            .delegation
            .by_session
            .lock()
            .map_err(|_| EngineError::ActorStopped)?
            .values()
            .filter(|record| {
                record.root_session_id == root_session_id
                    && record.counts_slot
                    && record.state == DelegationState::Running
            })
            .count() as u32;
        Ok(running >= limit)
    }

    pub(super) fn interrupt_delegation_accounting(
        &self,
        parent_session_id: SessionId,
        interrupted_runs: &[RunId],
    ) -> Result<(), EngineError> {
        let mut records = self
            .inner
            .delegation
            .by_session
            .lock()
            .map_err(|_| EngineError::ActorStopped)?;
        for record in records.values_mut() {
            if record.parent_session_id == parent_session_id
                && interrupted_runs.contains(&record.parent_run_id)
                && record.state == DelegationState::Running
            {
                record.state = DelegationState::Finished(SessionStatus::Interrupted);
            }
        }
        Ok(())
    }

    fn background_queue_full(&self, root_session_id: SessionId) -> Result<bool, EngineError> {
        let Some(limit) = self.inner.config.load().runtime.delegation.max_concurrency else {
            return Ok(false);
        };
        let queued = self
            .inner
            .delegation
            .by_session
            .lock()
            .map_err(|_| EngineError::ActorStopped)?
            .values()
            .filter(|record| {
                record.root_session_id == root_session_id && record.state == DelegationState::Queued
            })
            .count() as u32;
        Ok(background_queue_limit_reached(limit, queued))
    }

    /// Spawns the completion monitor for one background delegate.
    ///
    /// `recovery` carries the settling ticket when this monitor was claimed by
    /// startup or adoption recovery; the task holds it until the record is
    /// resolved so `resume` can wait for exactly that work.
    fn spawn_background_monitor(
        &self,
        handle: DelegateHandle,
        recovery: Option<RecoveryMonitorTicket>,
    ) -> Result<(), EngineError> {
        self.spawn_background_monitor_after(handle, recovery, None)
    }

    /// Spawns the completion monitor for one background delegate once `gate`
    /// (when given) is released; a gate dropped unreleased cancels the
    /// monitor.
    fn spawn_background_monitor_after(
        &self,
        handle: DelegateHandle,
        recovery: Option<RecoveryMonitorTicket>,
        gate: Option<tokio::sync::oneshot::Receiver<()>>,
    ) -> Result<(), EngineError> {
        let monitor = self.clone();
        self.spawn_background_delegation_task(async move {
            let _recovery = recovery;
            if let Some(gate) = gate
                && gate.await.is_err()
            {
                return;
            }
            let _ = monitor.await_delegate_inner(handle).await;
            monitor
                .finish_background_until_done(handle.child_session_id, handle.invocation_id)
                .await;
        })
    }

    /// Spawns `task` as an admission task on the engine runtime.
    fn spawn_background_delegation_task(
        &self,
        task: impl std::future::Future<Output = ()> + Send + 'static,
    ) -> Result<(), EngineError> {
        let runtime = self
            .inner
            .runtime
            .clone()
            .or_else(|| tokio::runtime::Handle::try_current().ok())
            .ok_or(EngineError::ActorStopped)?;
        if self.spawn_admission_task(&runtime, task) {
            Ok(())
        } else {
            Err(EngineError::ActorStopped)
        }
    }

    /// Retries finishing a background delegate until it succeeds or the
    /// engine starts shutting down.
    ///
    /// A completion that fails because a session it must start is still
    /// running (a queued delegate whose child is busy with another run)
    /// waits for that session's next run change instead of polling; any
    /// other failure backs off exponentially up to
    /// [`BACKGROUND_COMPLETION_RETRY_CAP`]. Each distinct failure is logged
    /// once, not once per attempt: a 100 ms fixed retry once logged ten lines
    /// a second for 37 minutes while a queued child finished another run.
    async fn finish_background_until_done(
        &self,
        child_session_id: SessionId,
        invocation_id: InvocationId,
    ) {
        let mut pauses = background_completion_backoff().delays();
        let mut retries = 0_u64;
        let mut last_logged: Option<String> = None;
        loop {
            let error = match self
                .finish_background_delegate(child_session_id, invocation_id)
                .await
            {
                Ok(()) => break,
                Err(error) => error,
            };
            if self
                .inner
                .delegation
                .admission_tasks_closing
                .load(Ordering::Acquire)
            {
                return;
            }
            retries += 1;
            #[cfg(test)]
            self.inner
                .test_hooks
                .background_completion_retries
                .fetch_add(1, Ordering::AcqRel);
            let message = error.to_string();
            if last_logged.as_deref() != Some(message.as_str()) {
                eprintln!(
                    "background delegate completion of {child_session_id} retrying: {message}"
                );
                last_logged = Some(message);
            }
            if let EngineError::SessionRunning(busy) = error {
                // Subscribe before reading the status so a run ending in
                // between still wakes the wait.
                let mut changes = self.watch_subagent(busy);
                let running = self
                    .inner
                    .store
                    .get(busy)
                    .is_ok_and(|session| session.status == SessionStatus::Running);
                if running {
                    subagent_changed_or_recheck(&mut changes).await;
                    pauses.reset();
                    continue;
                }
            }
            tokio::time::sleep(pauses.next_delay()).await;
        }
        if last_logged.is_some() {
            eprintln!(
                "background delegate completion of {child_session_id} went through after {retries} retries"
            );
        }
    }

    pub(super) async fn register_background_delegation_producer(
        &self,
        parent_session_id: SessionId,
        invocation_id: InvocationId,
    ) -> Result<BackgroundProducerGuard, EngineError> {
        let producer_id = self
            .register_producer(
                parent_session_id,
                delegation_producer_authority(invocation_id),
            )
            .await?;
        Ok(BackgroundProducerGuard {
            engine: self.clone(),
            runtime: self.inner.runtime.clone(),
            parent_session_id,
            invocation_id,
            producer_id,
            active: true,
        })
    }

    fn spawn_background_monitor_gated(
        &self,
        handle: DelegateHandle,
    ) -> Result<tokio::sync::oneshot::Sender<()>, EngineError> {
        #[cfg(test)]
        if crate::runtime::take_injected_failure(&self.inner.test_hooks.resume_monitor_failures) {
            return Err(EngineError::ActorStopped);
        }
        let (release, admitted) = tokio::sync::oneshot::channel();
        self.spawn_background_monitor_after(handle, None, Some(admitted))?;
        Ok(release)
    }

    pub(super) async fn rollback_running_resume(
        &self,
        invocation_id: InvocationId,
        child_session_id: SessionId,
        child_run_id: RunId,
        admission_seq: u64,
        previous_record: DelegationRecord,
        status: SessionStatus,
    ) -> Result<(), EngineError> {
        let recalled = self
            .on_actor(child_session_id, move |engine| {
                let projection = engine.inner.store.get(child_session_id)?;
                if projection.run_outcome(child_run_id)?.is_none() {
                    return Err(EngineError::MissingRun(child_run_id));
                }
                let recalled = pending_inputs(&projection.log.state(), child_run_id)
                    .into_iter()
                    .find(|pending| pending.admission_seq == admission_seq);
                let Some(pending) = recalled else {
                    return Ok(false);
                };
                engine.append_direct(
                    child_session_id,
                    Some(child_run_id),
                    super::event_origin("engine:delegation"),
                    Event::UserInputRecalled {
                        user_input_seq: admission_seq,
                        content: pending.content,
                    },
                )?;
                Ok(true)
            })
            .await
            .unwrap_or(false);
        self.mark_delegation_finished(invocation_id, status).await?;
        if let Ok(mut records) = self.inner.delegation.by_session.lock()
            && records
                .get(&child_session_id)
                .is_some_and(|record| record.invocation_id == invocation_id)
        {
            records.insert(child_session_id, previous_record);
        }
        if !recalled {
            let child = self.inner.store.get(child_session_id)?;
            if child
                .runs
                .get(&child_run_id)
                .is_some_and(|run| run.status == SessionStatus::Running)
            {
                let _ = self.cancel_run_durably(
                    child_run_id,
                    Some("abandoned resume prompt could not be recalled".into()),
                );
            }
        }
        Ok(())
    }

    /// Fails a delegated child that never got a run: records the invocation
    /// failed, terminalizes the child session, and marks its registry record
    /// finished. The admission lock is released before a background child's
    /// completion is delivered, or, when the child could not be terminalized,
    /// before the root's queue is given a chance to start the next child.
    async fn fail_child_before_run(
        &self,
        admission_guard: tokio::sync::MutexGuard<'_, ()>,
        child: FailedChild,
        reason: &str,
    ) -> Result<(), EngineError> {
        let _ = self
            .mark_delegation_finished(child.invocation_id, SessionStatus::Failed)
            .await;
        let terminalized = self
            .terminalize_child_without_run(child.child_session_id, SessionStatus::Failed, reason)
            .await;
        if let Some(record) = self
            .inner
            .delegation
            .by_session
            .lock()
            .map_err(|_| EngineError::ActorStopped)?
            .get_mut(&child.child_session_id)
        {
            record.state = DelegationState::Finished(SessionStatus::Failed);
        }
        drop(admission_guard);
        // Messages that waited for the task now wake the child as they
        // would any subagent whose turn ended.
        let _ = self.reconcile_producers(child.child_session_id).await;
        if child.background {
            if terminalized.is_ok() {
                self.finish_background_or_retry(child.child_session_id, child.invocation_id)
                    .await;
            } else {
                let _ = self.start_queued_delegation(child.root_session_id).await;
            }
        }
        Ok(())
    }

    /// Records `invocation_id` finished with `status` in the delegation event
    /// log, off the async runtime.
    pub(super) async fn mark_delegation_finished(
        &self,
        invocation_id: InvocationId,
        status: SessionStatus,
    ) -> Result<(), EngineError> {
        let engine = self.clone();
        self.spawn_admission_blocking(move || {
            let teaser = engine.finished_teaser(invocation_id, status);
            engine
                .inner
                .delegation_events
                .mark_finished(invocation_id, status, teaser)
        })
        .await
    }

    /// The teaser the `delegation_finished` of `invocation_id` records when
    /// it ends with `status`: the child run's report, or nothing when no run
    /// started or the child session is gone.
    pub(super) fn finished_teaser(
        &self,
        invocation_id: InvocationId,
        status: SessionStatus,
    ) -> delegation_events::FinishedTeaser {
        let Some(entry) = self.inner.delegation_events.get(invocation_id) else {
            return delegation_events::FinishedTeaser::default();
        };
        let child_session_id = entry.reservation.child_session_id;
        let Ok(child) = self.inner.store.get(child_session_id) else {
            return delegation_events::FinishedTeaser::default();
        };
        if entry.child_run_id.is_none() {
            return delegation_events::FinishedTeaser {
                short_id: child.meta.short_id.clone(),
                ..delegation_events::FinishedTeaser::default()
            };
        }
        let teaser = delegate_teaser(
            &child,
            child_session_id,
            status,
            entry.child_run_id,
            self.subagent_preview_limits(),
        );
        // The record keeps a result only: a run that did not complete
        // records none, whatever it last said.
        if teaser.ending.is_some() {
            return delegation_events::FinishedTeaser {
                short_id: child.meta.short_id.clone(),
                ..delegation_events::FinishedTeaser::default()
            };
        }
        delegation_events::FinishedTeaser {
            short_id: child.meta.short_id.clone(),
            preview: teaser.preview,
            total_lines: teaser.total_lines,
        }
    }

    async fn finish_background_or_retry(
        &self,
        child_session_id: SessionId,
        invocation_id: InvocationId,
    ) {
        if self
            .finish_background_delegate(child_session_id, invocation_id)
            .await
            .is_err()
        {
            let _ = self.spawn_background_finish_retry(child_session_id, invocation_id);
        }
    }

    fn spawn_background_finish_retry(
        &self,
        child_session_id: SessionId,
        invocation_id: InvocationId,
    ) -> Result<(), EngineError> {
        let retry = self.clone();
        self.spawn_background_delegation_task(async move {
            retry
                .finish_background_until_done(child_session_id, invocation_id)
                .await;
        })
    }

    async fn finish_background_delegate(
        &self,
        child_session_id: SessionId,
        invocation_id: InvocationId,
    ) -> Result<(), EngineError> {
        let child = self.inner.store.get(child_session_id)?;
        // A revert can remove the reservation while its child monitor finishes.
        let Some(entry) = self.delegation_event_get(invocation_id).await? else {
            return Ok(());
        };
        if entry.reservation.child_session_id != child_session_id {
            return Err(EngineError::ToolFailed(
                "delegate reservation child does not match completion monitor".into(),
            ));
        }
        let parent_session_id = entry.reservation.parent_session_id;
        let parent = self.inner.store.get(parent_session_id)?;
        let root_session_id = match parent.meta.origin {
            SessionOrigin::Delegated {
                root_session_id, ..
            } => root_session_id,
            _ => parent_session_id,
        };
        let outcome = entry
            .child_run_id
            .map(|run| child.run_outcome(run))
            .transpose()?
            .flatten();
        let exact_status = if let Some(status) = entry.terminal_status {
            status
        } else if entry.child_run_id.is_some() {
            outcome
                .as_ref()
                .map(|run| run.status)
                .ok_or_else(|| EngineError::ToolFailed("delegate child run is missing".into()))?
        } else {
            child.status
        };
        if !matches!(
            exact_status,
            SessionStatus::Completed
                | SessionStatus::Failed
                | SessionStatus::Interrupted
                | SessionStatus::Cancelled
        ) {
            return Err(EngineError::ToolFailed(
                "delegate child run is not terminal".into(),
            ));
        }
        let (owns_registry, mut producer_id) = {
            let mut records = self
                .inner
                .delegation
                .by_session
                .lock()
                .map_err(|_| EngineError::ActorStopped)?;
            if let Some(record) = records
                .get_mut(&child_session_id)
                .filter(|record| record.invocation_id == invocation_id)
            {
                record.state = DelegationState::Finished(exact_status);
                (true, record.producer_id)
            } else {
                (false, None)
            }
        };
        // The record holds no slot any more; delivering the report below may
        // wait on the parent for long, which no resume has to.
        self.settle_recovered_monitor(child_session_id, invocation_id);
        let background = entry.request.background;
        // Like a silent follow-up, the first turn owes no report. Check
        // the full reply, not the teaser, which may have been shortened.
        let silent = background
            && exact_status == SessionStatus::Completed
            && outcome
                .and_then(|run| run.final_text)
                .is_some_and(|text| cookie_agent_protocol::no_reply::parse(&text).is_some());
        let mut settled = silent
            || parent
                .log
                .state()
                .delegation_completion_accepted(invocation_id);
        let teaser = if entry.terminal_status.is_some() && entry.child_run_id.is_none() {
            DelegateTeaser {
                session_id: child_session_id,
                short_id: child
                    .meta
                    .short_id
                    .clone()
                    .unwrap_or_else(|| child_session_id.to_string()),
                status: SessionStatus::Cancelled,
                preview: String::new(),
                total_lines: 0,
                ending: ended::RunEnding::bare(SessionStatus::Cancelled),
            }
        } else {
            delegate_teaser(
                &child,
                child_session_id,
                exact_status,
                entry.child_run_id,
                self.subagent_preview_limits(),
            )
        };
        // A background completion reaches the parent's model as one accepted
        // producer message.
        let mut transient_guard = None;
        if background && !settled && producer_id.is_none() {
            let mut guard = self
                .register_background_delegation_producer(parent_session_id, invocation_id)
                .await?;
            let registered_id = guard.producer_id;
            producer_id = Some(registered_id);
            if owns_registry {
                let mut records = self
                    .inner
                    .delegation
                    .by_session
                    .lock()
                    .map_err(|_| EngineError::ActorStopped)?;
                if let Some(record) = records
                    .get_mut(&child_session_id)
                    .filter(|record| record.invocation_id == invocation_id)
                {
                    if record.producer_id.is_none() {
                        record.producer_id = Some(registered_id);
                        guard.handoff();
                    }
                    producer_id = record.producer_id;
                }
            }
            transient_guard = Some(guard);
        }
        if background && !settled {
            let send = self
                .commit_background_delegation_completion(
                    entry.reservation.clone(),
                    producer_id,
                    teaser.clone(),
                )
                .await;
            let committed = if let Err(EngineError::Producer(_)) = send {
                let failed_id = producer_id;
                let mut guard = self
                    .register_background_delegation_producer(parent_session_id, invocation_id)
                    .await?;
                let registered_id = guard.producer_id;
                producer_id = Some(registered_id);
                if owns_registry {
                    let mut records = self
                        .inner
                        .delegation
                        .by_session
                        .lock()
                        .map_err(|_| EngineError::ActorStopped)?;
                    if let Some(record) = records
                        .get_mut(&child_session_id)
                        .filter(|record| record.invocation_id == invocation_id)
                    {
                        if record.producer_id.is_none() || record.producer_id == failed_id {
                            record.producer_id = Some(registered_id);
                            guard.handoff();
                        }
                        producer_id = record.producer_id;
                    }
                }
                transient_guard = Some(guard);
                self.commit_background_delegation_completion(
                    entry.reservation.clone(),
                    producer_id,
                    teaser,
                )
                .await?
            } else {
                send?
            };
            if !committed {
                return Ok(());
            }
            settled = true;
        }
        if owns_registry
            && settled
            && let Some(record) = self
                .inner
                .delegation
                .by_session
                .lock()
                .map_err(|_| EngineError::ActorStopped)?
                .get_mut(&child_session_id)
        {
            record.notification_sent = true;
        }
        if let Some(id) = producer_id {
            match self
                .unregister_producer(
                    parent_session_id,
                    delegation_producer_authority(invocation_id),
                    id,
                )
                .await
            {
                Ok(()) | Err(EngineError::Producer(_)) => {
                    if let Some(guard) = transient_guard.as_mut() {
                        guard.handoff();
                    }
                    if owns_registry
                        && let Some(record) = self
                            .inner
                            .delegation
                            .by_session
                            .lock()
                            .map_err(|_| EngineError::ActorStopped)?
                            .get_mut(&child_session_id)
                    {
                        record.producer_id = None;
                    }
                }
                Err(error) => return Err(error),
            }
        }
        let drain_result = if owns_registry {
            self.start_queued_delegation(root_session_id).await
        } else {
            Ok(())
        };
        let completion = drain_result;
        if completion.is_ok()
            && let Err(error) = self.evict_idle_subagents().await
        {
            eprintln!("subagent session completion eviction failed: {error}");
        }
        completion
    }

    async fn commit_background_delegation_completion(
        &self,
        reservation: cookie_agent_protocol::DelegationReservation,
        producer_id: Option<ProducerId>,
        teaser: DelegateTeaser,
    ) -> Result<bool, EngineError> {
        let parent_session_id = reservation.parent_session_id;
        self.on_actor(parent_session_id, move |engine| {
            engine.commit_delegation_completion_direct(
                parent_session_id,
                &reservation,
                producer_id,
                teaser,
            )
        })
        .await
    }

    async fn terminalize_child_without_run(
        &self,
        child_session_id: SessionId,
        status: SessionStatus,
        reason: &str,
    ) -> Result<(), EngineError> {
        #[cfg(test)]
        if crate::runtime::take_injected_failure(
            &self.inner.test_hooks.delegate_terminal_append_failures,
        ) {
            return Err(EngineError::ToolFailed(
                "injected delegate terminal append failure".into(),
            ));
        }
        let child = self.inner.store.get(child_session_id)?;
        if child.status == SessionStatus::Idle {
            self.append(
                child_session_id,
                None,
                super::event_origin("engine:delegation"),
                Event::DelegateChildTerminated {
                    status,
                    reason: Some(safe_error(reason)),
                },
            )
            .await?;
        }
        Ok(())
    }

    async fn void_runless_pending_inputs(
        &self,
        child_session_id: SessionId,
    ) -> Result<(), EngineError> {
        let pending = self
            .inner
            .store
            .log(child_session_id)?
            .state()
            .runless_pending_inputs()
            .iter()
            .filter_map(|event| match &event.payload {
                Event::UserInputAdmitted { content, .. } => Some((event.seq, content.clone())),
                _ => None,
            })
            .collect::<Vec<_>>();
        for (user_input_seq, content) in pending.into_iter().rev() {
            self.append(
                child_session_id,
                None,
                super::event_origin("engine:delegation"),
                Event::UserInputRecalled {
                    user_input_seq,
                    content,
                },
            )
            .await?;
        }
        Ok(())
    }

    async fn start_queued_delegation(&self, root_session_id: SessionId) -> Result<(), EngineError> {
        let admission_guard = self.inner.delegation.admission.lock().await;
        if self.background_slot_unavailable(root_session_id)? {
            return Ok(());
        }
        let child_session_id = {
            let records = self
                .inner
                .delegation
                .by_session
                .lock()
                .map_err(|_| EngineError::ActorStopped)?;
            let queue = self
                .inner
                .delegation
                .queue
                .lock()
                .map_err(|_| EngineError::ActorStopped)?;
            let position = queue.iter().position(|session_id| {
                records.get(session_id).is_some_and(|record| {
                    record.root_session_id == root_session_id
                        && record.state == DelegationState::Queued
                })
            });
            position.and_then(|position| queue.get(position).copied())
        };
        let Some(child_session_id) = child_session_id else {
            return Ok(());
        };
        let invocation_id = self
            .inner
            .delegation
            .by_session
            .lock()
            .map_err(|_| EngineError::ActorStopped)?
            .get(&child_session_id)
            .map(|record| record.invocation_id)
            .ok_or_else(|| {
                EngineError::ToolFailed("queued subagent registry entry is missing".into())
            })?;
        let entry = self
            .delegation_event_get(invocation_id)
            .await?
            .ok_or_else(|| {
                EngineError::ToolFailed("queued subagent reservation is missing".into())
            })?;
        let child_run_id = self.ensure_delegate_run(&entry, None).await?;
        let removed = {
            let mut records = self
                .inner
                .delegation
                .by_session
                .lock()
                .map_err(|_| EngineError::ActorStopped)?;
            let record = records.get_mut(&child_session_id).ok_or_else(|| {
                EngineError::ToolFailed("queued subagent registry entry is missing".into())
            })?;
            record.child_run_id = Some(child_run_id);
            record.state = DelegationState::Running;
            record.monitor_started = true;
            let mut queue = self
                .inner
                .delegation
                .queue
                .lock()
                .map_err(|_| EngineError::ActorStopped)?;
            queue
                .iter()
                .position(|session_id| *session_id == child_session_id)
                .is_some_and(|position| queue.remove(position).is_some())
        };
        if !removed {
            let error =
                EngineError::ToolFailed("queued subagent disappeared during startup".into());
            let _ = self.cancel_run_durably(
                child_run_id,
                Some("queued subagent disappeared during startup".into()),
            );
            drop(admission_guard);
            let _ = self.spawn_background_finish_retry(child_session_id, invocation_id);
            return Err(error);
        }
        let handle = DelegateHandle {
            invocation_id,
            child_session_id,
            child_run_id: Some(child_run_id),
        };
        // A promotion starts fresh work rather than recovering an abandoned
        // record, so it carries no settling ticket: `resume` has no reason to
        // wait for a delegate it just started.
        if let Err(error) = self.spawn_background_monitor(handle, None) {
            self.release_recovered_monitor(child_session_id, invocation_id);
            let _ = self.cancel_run_durably(
                child_run_id,
                Some("background delegate monitor failed to start".into()),
            );
            drop(admission_guard);
            let _ = self.spawn_background_finish_retry(child_session_id, invocation_id);
            return Err(error);
        }
        Ok(())
    }

    pub fn subagent_agent_type(
        &self,
        caller_session_id: SessionId,
        child_session_id: SessionId,
    ) -> Result<cookie_agent_protocol::AgentId, EngineError> {
        let child = self.inner.store.get(child_session_id)?;
        match child.meta.origin {
            SessionOrigin::Delegated {
                parent_session_id, ..
            } if parent_session_id == caller_session_id => {
                Ok(child.meta.creation_selection.agent.clone())
            }
            _ => Err(EngineError::ToolFailed(
                "subagent session is not owned by the caller".into(),
            )),
        }
    }

    /// Whether `session` was delegated from another session.
    #[must_use]
    pub fn is_delegated(&self, session: SessionId) -> bool {
        self.inner.store.get(session).is_ok_and(|projection| {
            matches!(projection.meta.origin, SessionOrigin::Delegated { .. })
        })
    }

    async fn ensure_subagent_owned(
        &self,
        caller_session_id: SessionId,
        child_session_id: SessionId,
    ) -> Result<DelegateHandle, EngineError> {
        self.subagent_agent_type(caller_session_id, child_session_id)?;
        let child = self.inner.store.get(child_session_id)?;
        let SessionOrigin::Delegated {
            parent_run_id,
            parent_tool_call_id,
            invocation_id,
            ..
        } = child.meta.origin
        else {
            unreachable!("ownership check requires a delegated origin");
        };
        let registry_record = self
            .inner
            .delegation
            .by_session
            .lock()
            .map_err(|_| EngineError::ActorStopped)?
            .get(&child_session_id)
            .copied();
        if registry_record.is_some_and(|record| record.parent_session_id != caller_session_id) {
            return Err(EngineError::ToolFailed(
                "subagent registry ownership does not match its parent link".into(),
            ));
        }
        let (parent_run_id, parent_tool_call_id, invocation_id) = registry_record.map_or(
            (parent_run_id, parent_tool_call_id, invocation_id),
            |record| {
                (
                    record.parent_run_id,
                    record.parent_tool_call_id,
                    record.invocation_id,
                )
            },
        );
        self.ensure_parent_link(
            caller_session_id,
            parent_run_id,
            parent_tool_call_id,
            child_session_id,
        )
        .await?;
        let child_run_id = registry_record
            .and_then(|record| record.child_run_id)
            .or_else(|| {
                self.inner
                    .delegation_events
                    .get(invocation_id)
                    .and_then(|entry| entry.child_run_id)
            });
        Ok(DelegateHandle {
            invocation_id,
            child_session_id,
            child_run_id,
        })
    }

    /// Reports **session liveness**, not delegation lifecycle. A running
    /// (including queued/starting, or finished-then-woken) subagent reports
    /// "running"; once it ends, the result is the last assistant message of its
    /// most recent turn, the lines `request` asks for, numbered from 1 as `read`
    /// numbers a file's, after why that turn ended when it did not complete.
    pub async fn get_subagent_result(
        &self,
        caller_session_id: SessionId,
        reference: impl std::fmt::Display,
        wait: bool,
        request: cookie_agent_runtime_api::text_tools::LineRequest,
        cancellation: CancellationToken,
    ) -> Result<ToolResult, EngineError> {
        // Any session of the caller's tree but its own, not only its own
        // children: the tree's agents work together.
        let child_session_id =
            self.resolve_subagent_target(caller_session_id, reference, SubagentScope::TreePeers)?;
        let mut changes = self.watch_subagent(child_session_id);
        loop {
            #[cfg(test)]
            self.inner
                .test_hooks
                .subagent_wait_checks
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            // An archived subagent answers from its tree index, staying
            // archived (`docs/site/specs/large-sessions.md` section 3.4).
            if let Some(member) = self.archived_member(child_session_id) {
                return paginated_subagent_result(
                    (child_session_id, member.summary.meta.short_id.as_deref()),
                    &format!(
                        "{}, archived",
                        session_status_name(member.summary.meta.status)
                    ),
                    None,
                    member.result.as_deref().unwrap_or_default(),
                    request,
                )
                .map_err(|error| EngineError::ToolFailed(error.message()));
            }
            let child = self.inner.store.get(child_session_id)?;
            // Liveness is the session's own state *plus* an owed producer wake.
            // A `send_message` to a finished child is durably accepted before it
            // replies, but its `RunStarted` is appended asynchronously: pending
            // mail (and an in-flight/scheduled wake) covers that gap so a
            // same-turn read cannot return the previous turn's text.
            let running = matches!(child.status, SessionStatus::Running | SessionStatus::Idle)
                || self
                    .goal_producer_projection(child_session_id)?
                    .messages
                    .iter()
                    .any(super::messaging::producers::pending)
                || self.producer_wake_in_flight(child_session_id);
            if !running {
                // The latest run's last message; for one that did not
                // complete, why it ended goes beside it, not into the paged text.
                let end = ended::run_end(&child.log, None)?;
                let reason = end.ending.and_then(|ending| ending.reason);
                return paginated_subagent_result(
                    (child_session_id, child.meta.short_id.as_deref()),
                    session_status_name(child.status),
                    reason.as_deref(),
                    &end.text,
                    request,
                )
                .map_err(|error| EngineError::ToolFailed(error.message()));
            }
            if !wait {
                return paginated_subagent_result(
                    (child_session_id, child.meta.short_id.as_deref()),
                    "running",
                    None,
                    "",
                    request,
                )
                .map_err(|error| EngineError::ToolFailed(error.message()));
            }
            tokio::select! {
                () = cancellation.cancelled() => {
                    return Err(EngineError::ToolFailed("subagent result wait cancelled".into()));
                }
                () = subagent_changed_or_recheck(&mut changes) => {}
            }
        }
    }

    /// Stops the subagent `reference` of `caller_session_id`, a direct child:
    /// a queued delegation is dropped before it starts, and a running child's
    /// current turn is cancelled, whatever started it. Returns once the child
    /// is no longer running; its report follows. The child can still be
    /// resumed or messaged afterwards.
    pub async fn stop_subagent(
        &self,
        caller_session_id: SessionId,
        reference: impl std::fmt::Display,
        reason: Option<String>,
    ) -> Result<(), EngineError> {
        let child_session_id = self.resolve_subagent_target(
            caller_session_id,
            reference,
            SubagentScope::DirectChildren,
        )?;
        // An ACP agent's own subagent came from no delegation of cookie's:
        // no call links it and no queue holds it, so only its turn stops.
        let child = self.inner.store.get(child_session_id)?;
        if child.log.is_acp_subagent() {
            return self.stop_child_turn(child_session_id, reason).await;
        }
        self.ensure_subagent_owned(caller_session_id, child_session_id)
            .await?;
        let admission_guard = self.inner.delegation.admission.lock().await;
        let queued = self
            .inner
            .delegation
            .by_session
            .lock()
            .map_err(|_| EngineError::ActorStopped)?
            .get(&child_session_id)
            .copied()
            .filter(|record| record.state == DelegationState::Queued);
        if let Some(record) = queued {
            let cancellation_reason = reason
                .as_deref()
                .unwrap_or("queued subagent stopped before startup");
            self.mark_delegation_finished(record.invocation_id, SessionStatus::Cancelled)
                .await?;
            self.void_runless_pending_inputs(child_session_id).await?;
            self.terminalize_child_without_run(
                child_session_id,
                SessionStatus::Cancelled,
                cancellation_reason,
            )
            .await?;
            self.inner
                .delegation
                .queue
                .lock()
                .map_err(|_| EngineError::ActorStopped)?
                .retain(|session_id| *session_id != child_session_id);
            if let Some(record) = self
                .inner
                .delegation
                .by_session
                .lock()
                .map_err(|_| EngineError::ActorStopped)?
                .get_mut(&child_session_id)
            {
                record.state = DelegationState::Finished(SessionStatus::Cancelled);
            }
            drop(admission_guard);
            self.finish_background_or_retry(child_session_id, record.invocation_id)
                .await;
            // Messages that waited for the task now wake the child as they
            // would any subagent whose turn ended.
            let _ = self.reconcile_producers(child_session_id).await;
            return Ok(());
        }
        drop(admission_guard);
        self.stop_child_turn(child_session_id, reason).await
    }

    /// Cancels the turn subagent `child_session_id` is running, and returns
    /// once it has ended.
    async fn stop_child_turn(
        &self,
        child_session_id: SessionId,
        reason: Option<String>,
    ) -> Result<(), EngineError> {
        let current_run = self
            .inner
            .sessions
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .find(|(_, active)| active.session == child_session_id)
            .map(|(run, _)| *run);
        let Some(run) = current_run else {
            return Err(EngineError::ToolFailed(format!(
                "subagent {} has no turn running",
                self.session_short_id(child_session_id)
                    .unwrap_or_else(|| child_session_id.to_string())
            )));
        };
        // Subscribed before the check, so a run leaving between the check
        // and the wait still wakes it.
        let mut released = self.inner.sessions.active.subscribe_released();
        self.cancel_run_durably(run, reason)?;
        while self
            .inner
            .sessions
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(&run)
        {
            subagent_changed_or_recheck(&mut released).await;
        }
        Ok(())
    }

    /// Rebuilds the registry records of one root's tree from that tree's loaded
    /// delegation entries. Records of every other tree are left exactly as they
    /// are (tree-local C3, C9).
    pub(super) fn rebuild_delegation_registry(
        &self,
        root: SessionId,
        recover: bool,
    ) -> Result<(), EngineError> {
        let entries = self.inner.delegation_events.entries();
        let mut latest = std::collections::HashMap::new();
        for entry in &entries {
            latest.insert(entry.reservation.child_session_id, entry);
        }
        let mut stale_producers = {
            let mut records = self
                .inner
                .delegation
                .by_session
                .lock()
                .map_err(|_| EngineError::ActorStopped)?;
            let stale = records
                .iter()
                .filter(|(child_session_id, record)| {
                    record.root_session_id == root
                        && latest.get(child_session_id).is_none_or(|entry| {
                            entry.reservation.invocation_id != record.invocation_id
                        })
                })
                .filter_map(|(_, record)| {
                    record.producer_id.map(|producer_id| {
                        (record.parent_session_id, record.invocation_id, producer_id)
                    })
                })
                .collect::<Vec<_>>();
            records.retain(|child_session_id, record| {
                record.root_session_id != root
                    || latest.get(child_session_id).is_some_and(|entry| {
                        entry.reservation.invocation_id == record.invocation_id
                    })
            });
            stale
        };
        self.inner
            .delegation
            .queue
            .lock()
            .map_err(|_| EngineError::ActorStopped)?
            .retain(|child_session_id| latest.contains_key(child_session_id));
        for entry in latest.into_values() {
            let child_id = entry.reservation.child_session_id;
            // No child event log is read to rebuild the registry (§4.1.3):
            // existence comes from placement, run status from the tree's
            // terminal-run cache. An unknown child stays unregistered, as before.
            if !self.inner.store.session_exists(child_id) {
                continue;
            }
            // Facts about the parent as a delegation *parent*, taken from the
            // parent's own log the one time it was read: by this load pass for a
            // child, by the startup fold for a root. Reopening a child log here
            // would fold a second time what the bulk pass already produced
            // (§4.1.3).
            //
            // `None` means the parent is a child whose tree is still unloaded.
            // Registering it on guesses would be the wrong direction to be wrong
            // in, so the entry is left out and this rebuild runs again when that
            // tree's load delivers its `parent_facts`: the registry is a fold
            // over all known entries that preserves each matching record's
            // producer and monitor state, so a later pass resolves this entry
            // without disturbing any other one.
            let Some(facts) = self
                .inner
                .store
                .parent_run_facts(entry.reservation.parent_session_id)?
            else {
                continue;
            };
            let root_session_id = facts.root_session_id;
            if root_session_id != root {
                continue;
            }
            let queued_event = facts.queued.iter().any(|(run_id, session)| {
                *run_id == entry.reservation.parent_run_id && *session == child_id
            });
            let accepted = facts
                .producer_accepted
                .contains(&entry.reservation.invocation_id);
            let background = entry.request.background;
            // A cache miss means "not terminal", the conservative reading that
            // startup recovery then corrects — never the other way round.
            let exact_run_status = entry
                .child_run_id
                .and_then(|run_id| self.inner.store.terminal_run_status(child_id, run_id));
            let parent_interrupted = facts
                .interrupted_runs
                .contains(&entry.reservation.parent_run_id);
            let state = if let Some(status) = entry.terminal_status {
                DelegationState::Finished(status)
            } else if entry.child_run_id.is_none() && queued_event {
                DelegationState::Queued
            } else if parent_interrupted {
                DelegationState::Finished(SessionStatus::Interrupted)
            } else if exact_run_status.is_some_and(|status| {
                matches!(
                    status,
                    SessionStatus::Completed
                        | SessionStatus::Failed
                        | SessionStatus::Interrupted
                        | SessionStatus::Cancelled
                )
            }) {
                DelegationState::Finished(exact_run_status.expect("checked terminal status"))
            } else {
                DelegationState::Running
            };
            let counts_slot = background && !facts.delegated;
            // A silent completion owes no report, so the parent's log never
            // records it accepted: the record that settled it says so.
            let (mut producer_id, mut monitor_started, settled) = self
                .inner
                .delegation
                .by_session
                .lock()
                .map_err(|_| EngineError::ActorStopped)?
                .get(&child_id)
                .filter(|record| record.invocation_id == entry.reservation.invocation_id)
                .map_or((None, false, false), |record| {
                    (
                        record.producer_id,
                        record.monitor_started,
                        record.notification_sent,
                    )
                });
            let notification_sent = accepted || settled;
            // A foreground delegation must never own a background producer
            // registration. If a preserved record carries one anyway, drop it and
            // route the registration through the stale sweep so the normal
            // unregister path retires it instead of leaving it orphaned.
            let mut stale_foreground_producer = None;
            if !background && let Some(stale) = producer_id {
                stale_foreground_producer = Some(stale);
                producer_id = None;
                monitor_started = false;
            }
            let parent_session_id = entry.reservation.parent_session_id;
            let invocation_id = entry.reservation.invocation_id;
            self.inner
                .delegation
                .by_session
                .lock()
                .map_err(|_| EngineError::ActorStopped)?
                .insert(
                    child_id,
                    DelegationRecord {
                        parent_session_id,
                        parent_run_id: entry.reservation.parent_run_id,
                        parent_tool_call_id: entry.reservation.parent_tool_call_id,
                        invocation_id,
                        root_session_id,
                        child_run_id: entry.child_run_id,
                        state,
                        background,
                        counts_slot,
                        notification_sent,
                        producer_id,
                        monitor_started,
                        // After a restart nothing waits in the foreground.
                        foreground_waiting: false,
                    },
                );
            if let Some(stale) = stale_foreground_producer {
                stale_producers.push((parent_session_id, invocation_id, stale));
            }
            if state == DelegationState::Queued {
                let mut queue = self
                    .inner
                    .delegation
                    .queue
                    .lock()
                    .map_err(|_| EngineError::ActorStopped)?;
                if !queue.contains(&child_id) {
                    queue.push_back(child_id);
                }
            }
        }
        if recover
            && let Some(runtime) = self
                .inner
                .runtime
                .clone()
                .or_else(|| tokio::runtime::Handle::try_current().ok())
        {
            self.schedule_delegation_reconciliation(&runtime, root, stale_producers)?;
        }
        Ok(())
    }

    fn schedule_delegation_reconciliation(
        &self,
        runtime: &tokio::runtime::Handle,
        root: SessionId,
        stale_producers: Vec<(SessionId, InvocationId, ProducerId)>,
    ) -> Result<(), EngineError> {
        self.inner
            .delegation
            .recovery_stale_producers
            .lock()
            .map_err(|_| EngineError::ActorStopped)?
            .extend(stale_producers);
        self.recovery_roots().requested.insert(root);
        self.inner
            .delegation
            .reconciliation_requested
            .store(true, Ordering::Release);
        if self
            .inner
            .delegation
            .reconciliation_running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Ok(());
        }
        let engine = self.clone();
        let reconcile = engine.clone();
        if !self.spawn_admission_task(runtime, async move {
            reconcile.run_delegation_reconciliation().await;
        }) {
            self.inner
                .delegation
                .reconciliation_running
                .store(false, Ordering::Release);
            // Nothing will go through the roots asked for, so nobody waits on
            // them.
            self.recovery_roots().requested.clear();
            self.inner.delegation.recovery_settled.notify_waiters();
            return Err(EngineError::ActorStopped);
        }
        Ok(())
    }

    fn recovery_roots(&self) -> std::sync::MutexGuard<'_, RecoveryRoots> {
        self.inner
            .delegation
            .recovery_roots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    async fn run_delegation_reconciliation(&self) {
        loop {
            self.inner
                .delegation
                .reconciliation_requested
                .store(false, Ordering::Release);
            let stale_producers = std::mem::take(
                &mut *self
                    .inner
                    .delegation
                    .recovery_stale_producers
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
            );
            // Move the asked-for roots to `running` in one step, so a settling
            // waiter never sees a root in neither set while its pass is due.
            let roots = {
                let mut roots = self.recovery_roots();
                let requested = std::mem::take(&mut roots.requested);
                roots.running = requested;
                let mut all = roots.running.clone();
                all.extend(roots.deferred.drain());
                all
            };
            if let Err(error) = self
                .reconcile_delegation_producers(stale_producers, &roots)
                .await
            {
                eprintln!("delegation producer recovery deferred: {error}");
                self.recovery_roots().deferred.extend(roots);
            }
            // This pass has gone through its roots; their resumes need not
            // wait for any later pass, only for the claims it made.
            self.recovery_roots().running.clear();
            self.inner.delegation.recovery_settled.notify_waiters();
            if self
                .inner
                .delegation
                .reconciliation_requested
                .load(Ordering::Acquire)
            {
                continue;
            }
            self.inner
                .delegation
                .reconciliation_running
                .store(false, Ordering::Release);
            if !self
                .inner
                .delegation
                .reconciliation_requested
                .load(Ordering::Acquire)
                || self
                    .inner
                    .delegation
                    .reconciliation_running
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
            {
                // Every claim this pass made is now owned by its monitor, so a
                // settling waiter can make progress.
                self.inner.delegation.recovery_settled.notify_waiters();
                break;
            }
        }
    }

    /// Recreates volatile delegation registrations before recovered work is
    /// monitored or dequeued.
    ///
    /// Only records under `roots`, the trees whose adoption asked for this
    /// pass, are gone through: every other tree's records were by the pass
    /// its own adoption asked for.
    async fn reconcile_delegation_producers(
        &self,
        stale_producers: Vec<(SessionId, InvocationId, ProducerId)>,
        roots: &HashSet<SessionId>,
    ) -> Result<(), EngineError> {
        for (parent_session_id, invocation_id, producer_id) in stale_producers {
            if !self.inner.store.is_owned(parent_session_id) {
                continue;
            }
            match self
                .unregister_producer(
                    parent_session_id,
                    delegation_producer_authority(invocation_id),
                    producer_id,
                )
                .await
            {
                Ok(()) | Err(EngineError::Producer(_)) => {}
                Err(error) => return Err(error),
            }
        }
        let records = self
            .inner
            .delegation
            .by_session
            .lock()
            .map_err(|_| EngineError::ActorStopped)?
            .iter()
            .map(|(session_id, record)| (*session_id, *record))
            .collect::<Vec<_>>();

        for (child_session_id, record) in &records {
            if !record.background
                || !roots.contains(&record.root_session_id)
                || record.notification_sent
                || record.producer_id.is_some()
                || !self.inner.store.is_owned(record.parent_session_id)
            {
                continue;
            }
            let mut guard = self
                .register_background_delegation_producer(
                    record.parent_session_id,
                    record.invocation_id,
                )
                .await?;
            let mut current = self
                .inner
                .delegation
                .by_session
                .lock()
                .map_err(|_| EngineError::ActorStopped)?;
            if let Some(current_record) = current.get_mut(child_session_id).filter(|current| {
                current.invocation_id == record.invocation_id && current.producer_id.is_none()
            }) {
                current_record.producer_id = Some(guard.producer_id);
                guard.handoff();
            }
        }

        let records = self
            .inner
            .delegation
            .by_session
            .lock()
            .map_err(|_| EngineError::ActorStopped)?
            .iter()
            .map(|(session_id, record)| (*session_id, *record))
            .collect::<Vec<_>>();
        let mut queued_roots = Vec::new();
        let mut finished = Vec::new();
        for (child_session_id, record) in records {
            if !record.background
                || !roots.contains(&record.root_session_id)
                || !self.inner.store.is_owned(record.parent_session_id)
            {
                continue;
            }
            match record.state {
                // A report the parent took, with no registration left to
                // retire, leaves nothing to finish: finishing again would
                // read the child's whole log on every adoption in its tree.
                DelegationState::Finished(_)
                    if record.notification_sent && record.producer_id.is_none() => {}
                DelegationState::Finished(_) => {
                    finished.push((child_session_id, record.invocation_id));
                }
                DelegationState::Queued => queued_roots.push(record.root_session_id),
                DelegationState::Running if record.child_run_id.is_some() => {
                    let Some(ticket) =
                        self.claim_recovered_monitor(child_session_id, record.invocation_id)?
                    else {
                        continue;
                    };
                    self.terminalize_abandoned_delegate_run(
                        child_session_id,
                        record.child_run_id.expect("checked child run"),
                    )
                    .await;
                    if let Err(error) = self.spawn_background_monitor(
                        DelegateHandle {
                            invocation_id: record.invocation_id,
                            child_session_id,
                            child_run_id: record.child_run_id,
                        },
                        Some(ticket),
                    ) {
                        self.release_recovered_monitor(child_session_id, record.invocation_id);
                        return Err(error);
                    }
                }
                DelegationState::Running | DelegationState::Starting => {
                    let Some(ticket) =
                        self.claim_recovered_monitor(child_session_id, record.invocation_id)?
                    else {
                        continue;
                    };
                    let entry = self
                        .delegation_event_get(record.invocation_id)
                        .await
                        .inspect_err(|_| {
                            self.release_recovered_monitor(child_session_id, record.invocation_id);
                        })?
                        .ok_or_else(|| {
                            self.release_recovered_monitor(child_session_id, record.invocation_id);
                            EngineError::ToolFailed(
                                "recovered subagent reservation is missing".into(),
                            )
                        })?;
                    let child_run_id =
                        self.ensure_delegate_run(&entry, None)
                            .await
                            .inspect_err(|_| {
                                self.release_recovered_monitor(
                                    child_session_id,
                                    record.invocation_id,
                                );
                            })?;
                    if let Some(current) = self
                        .inner
                        .delegation
                        .by_session
                        .lock()
                        .map_err(|_| EngineError::ActorStopped)?
                        .get_mut(&child_session_id)
                        .filter(|current| current.invocation_id == record.invocation_id)
                    {
                        current.child_run_id = Some(child_run_id);
                        current.state = DelegationState::Running;
                    }
                    if let Err(error) = self.spawn_background_monitor(
                        DelegateHandle {
                            invocation_id: record.invocation_id,
                            child_session_id,
                            child_run_id: Some(child_run_id),
                        },
                        Some(ticket),
                    ) {
                        self.release_recovered_monitor(child_session_id, record.invocation_id);
                        return Err(error);
                    }
                }
            }
        }
        for (child_session_id, invocation_id) in finished {
            self.finish_background_or_retry(child_session_id, invocation_id)
                .await;
        }
        queued_roots.sort_unstable();
        queued_roots.dedup();
        for root_session_id in queued_roots {
            self.start_queued_delegation(root_session_id).await?;
        }
        Ok(())
    }

    /// Adopts a recovered background delegate whose run is not live here.
    ///
    /// A record the rebuild read as `Running` from durable facts alone may
    /// belong to a run that died with the previous process: the child log has a
    /// `RunStarted` and no terminal event, and nothing in this process is going
    /// to append one. Adopting the child runs its own reconciliation, which
    /// terminalizes the run as interrupted, so the monitor spawned next
    /// observes a terminal state instead of waiting forever and leaking the
    /// parent's background-delegation slot.
    ///
    /// Best-effort by design: a child owned by another process, or one this
    /// process already adopted, is left to that owner.
    async fn terminalize_abandoned_delegate_run(
        &self,
        child_session_id: SessionId,
        child_run_id: RunId,
    ) {
        let live = self
            .inner
            .sessions
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(&child_run_id);
        if live {
            return;
        }
        let _residency = self
            .lock_residency("recovering delegated", child_session_id)
            .await;
        if let Err(error) = self.ensure_session_owned(child_session_id) {
            eprintln!("session {child_session_id} delegate recovery deferred: {error}");
        }
    }

    /// Claims the one recovered monitor for `child_session_id`.
    ///
    /// The claim keeps the record's root marked as still settling until the
    /// record is accounted for ([`Engine::settle_recovered_monitor`]) or the
    /// returned ticket is dropped, which is what lets [`Engine::resume`]
    /// return only once the root's capacity reads true: not over-counted by
    /// a record whose run died with the previous process, and not waiting
    /// for a recovered subagent that is really running to finish.
    fn claim_recovered_monitor(
        &self,
        child_session_id: SessionId,
        invocation_id: InvocationId,
    ) -> Result<Option<RecoveryMonitorTicket>, EngineError> {
        let mut records = self
            .inner
            .delegation
            .by_session
            .lock()
            .map_err(|_| EngineError::ActorStopped)?;
        let Some(record) = records
            .get_mut(&child_session_id)
            .filter(|record| record.invocation_id == invocation_id)
        else {
            return Ok(None);
        };
        if record.monitor_started
            || !matches!(
                record.state,
                DelegationState::Running | DelegationState::Starting
            )
        {
            return Ok(None);
        }
        record.monitor_started = true;
        let root_session_id = record.root_session_id;
        drop(records);
        self.inner
            .delegation
            .recovery_pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert((child_session_id, invocation_id), root_session_id);
        Ok(Some(RecoveryMonitorTicket {
            engine: self.clone(),
            child_session_id,
            invocation_id,
        }))
    }

    /// Releases the recovery claim on `child_session_id`'s record, if one is
    /// still held: its record no longer over-counts the root's capacity.
    ///
    /// Called when the monitor sees the child's run live in this process (it
    /// rightly holds a slot, however long it runs) and when the record is
    /// marked finished (delivering the report may wait much longer, for
    /// example on a root a restart holds). Cheap and idempotent.
    pub(super) fn settle_recovered_monitor(
        &self,
        child_session_id: SessionId,
        invocation_id: InvocationId,
    ) {
        let released = self
            .inner
            .delegation
            .recovery_pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&(child_session_id, invocation_id))
            .is_some();
        if released {
            self.inner.delegation.recovery_settled.notify_waiters();
        }
    }

    fn delegation_recovery_settled(&self, root_session_id: SessionId) -> bool {
        {
            let roots = self.recovery_roots();
            if roots.requested.contains(&root_session_id)
                || roots.running.contains(&root_session_id)
            {
                return false;
            }
        }
        !self
            .inner
            .delegation
            .recovery_pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .any(|root| *root == root_session_id)
    }

    /// Waits until the delegation recovery scheduled for `root_session_id` has
    /// settled, or `bound` expires.
    ///
    /// Returns `false` when the bound expired, which leaves the caller with the
    /// pre-existing eventually-consistent behaviour rather than a failure.
    ///
    /// This must never be awaited from inside a session actor: resolving a
    /// recovered delegation goes through its parent session's mailbox.
    pub(crate) async fn await_delegation_recovery(
        &self,
        root_session_id: SessionId,
        bound: std::time::Duration,
    ) -> bool {
        let settle = async {
            while !self.delegation_recovery_settled(root_session_id) {
                // A bounded wait on the notification, so a wakeup that lands
                // between the check and the registration costs a short delay
                // rather than the whole deadline.
                let _ = tokio::time::timeout(
                    std::time::Duration::from_millis(10),
                    self.inner.delegation.recovery_settled.notified(),
                )
                .await;
            }
        };
        tokio::time::timeout(bound, settle).await.is_ok()
    }

    fn release_recovered_monitor(&self, child_session_id: SessionId, invocation_id: InvocationId) {
        if let Ok(mut records) = self.inner.delegation.by_session.lock()
            && let Some(record) = records
                .get_mut(&child_session_id)
                .filter(|record| record.invocation_id == invocation_id)
        {
            record.monitor_started = false;
        }
    }
}

/// Keeps a root marked as "recovery still settling" until one recovered
/// background monitor's record is accounted for.
///
/// [`Engine::settle_recovered_monitor`] releases the claim as soon as the
/// record no longer over-counts; dropping the ticket releases it at the
/// latest: the monitor task owns the ticket for as long as it runs, and
/// every early-return path in the reconciliation drops it on the spot.
pub(super) struct RecoveryMonitorTicket {
    engine: Engine,
    child_session_id: SessionId,
    invocation_id: InvocationId,
}

impl Drop for RecoveryMonitorTicket {
    fn drop(&mut self) {
        self.engine
            .settle_recovered_monitor(self.child_session_id, self.invocation_id);
    }
}

/// See [`Engine::delegation_start`].
enum DelegationStart {
    Started(RunId),
    Pending,
    Never,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DelegationState {
    Queued,
    Starting,
    Running,
    Finished(SessionStatus),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct DelegationRecord {
    pub(super) parent_session_id: SessionId,
    pub(super) parent_run_id: RunId,
    pub(super) parent_tool_call_id: ToolCallId,
    pub(super) invocation_id: InvocationId,
    pub(super) root_session_id: SessionId,
    pub(super) child_run_id: Option<RunId>,
    pub(super) state: DelegationState,
    pub(super) background: bool,
    pub(super) counts_slot: bool,
    pub(super) notification_sent: bool,
    pub(super) producer_id: Option<ProducerId>,
    pub(super) monitor_started: bool,
    /// A foreground `delegate_subagent` call is still waiting for the
    /// child's first turn, whose report is then its tool result.
    pub(super) foreground_waiting: bool,
}

pub(super) struct BackgroundProducerGuard {
    engine: Engine,
    runtime: Option<tokio::runtime::Handle>,
    parent_session_id: SessionId,
    invocation_id: InvocationId,
    pub(super) producer_id: ProducerId,
    active: bool,
}

impl BackgroundProducerGuard {
    pub(super) fn handoff(&mut self) {
        self.active = false;
    }
}

impl Drop for BackgroundProducerGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let Some(runtime) = self
            .runtime
            .clone()
            .or_else(|| tokio::runtime::Handle::try_current().ok())
        else {
            return;
        };
        let engine = self.engine.clone();
        let unregister_engine = engine.clone();
        let session_id = self.parent_session_id;
        let authority = delegation_producer_authority(self.invocation_id);
        let producer_id = self.producer_id;
        let _ = engine.spawn_admission_task(&runtime, async move {
            let _ = unregister_engine
                .unregister_producer(session_id, authority, producer_id)
                .await;
        });
    }
}

fn delegation_producer_authority(invocation_id: InvocationId) -> ProducerAuthority {
    ProducerAuthority {
        owner: ProducerOwner::Delegation { invocation_id },
        connection_epoch: None,
    }
}

impl Engine {
    /// How subagent reports are previewed, per `[subagent_output]`.
    pub(super) fn subagent_preview_limits(&self) -> PreviewLimits {
        (&self.inner.config.load().runtime.subagent_output).into()
    }
}

/// The completion body shared by the foreground `delegate_subagent` result and
/// the pushed `<subagent_notification>`. Both the runtime renderer
/// ([`render_background_completion`]) and the history-replay renderer
/// (`model_history`) call this so the stored-body dedup comparison always sees
/// byte-identical text.
pub(in crate::runtime) fn render_delegate_teaser_body(
    preview: &str,
    status: SessionStatus,
    total_lines: u64,
    handle: &str,
    ending: Option<&ended::RunEnding>,
) -> String {
    // A cut preview's marker already says where the rest is; a complete one
    // says so, so the model does not re-read what it already has.
    let cut = preview.lines().any(is_omission_marker);
    let more = if cut {
        String::new()
    } else if preview_line_count(preview) < total_lines {
        format!("; use `read_subagent_result(subagent=\"{handle}\")` for the full output")
    } else if ending.is_some() {
        String::new()
    } else {
        "; full output shown".to_owned()
    };
    // Line breaks and tabs survive so lists, tables, and code in the report
    // keep their shape; every other control character is folded away.
    let preview = cookie_agent_runtime_api::sanitize_tool_display(
        preview,
        cookie_agent_protocol::MAX_DELEGATE_PREVIEW_BYTES,
    );
    let status_name = session_status_name(status);
    // A run that ended without completing says how, then what it last said,
    // which is not a result, and that a message starts it again.
    if let Some(ending) = ending {
        let mut body = ending.sentence();
        if !preview.trim().is_empty() {
            body.push_str("\n\n");
            body.push_str(ending.last_message_label());
            body.push('\n');
            body.push_str(&preview);
        }
        let lines = match total_lines {
            0 => String::new(),
            1 => "; 1 line".to_owned(),
            _ => format!("; {total_lines} lines"),
        };
        body.push_str(&format!(
            "\n\n[subagent session {handle}; {status_name}{lines}{more}; send_message to it to \
             start a new turn]"
        ));
        return body;
    }
    let preview = if preview.trim().is_empty() {
        "(no output)"
    } else {
        preview.as_str()
    };
    format!("{preview}\n\n[subagent session {handle}; {status_name}; {total_lines} lines{more}]")
}

/// Whether `line` is the marker [`preview_text`] puts where it cut a report.
fn is_omission_marker(line: &str) -> bool {
    line.starts_with("[… ") && line.contains(" omitted. Read more: `read_subagent_result(")
}

fn preview_line_count(preview: &str) -> u64 {
    if preview.is_empty() {
        0
    } else {
        // Counted by separator, not `lines()`, which drops a trailing empty
        // line the full count kept.
        preview.split('\n').count() as u64
    }
}

/// The report a background delegation's first turn sends, as every later
/// turn's (`self::reports`). History renders recorded
/// `<subagent_notification>` messages as they were.
pub(super) fn render_background_completion(teaser: &DelegateTeaser) -> String {
    self::reports::render_subagent_report(teaser)
}

pub(crate) fn freeze_delegated_child_policy(
    child_agent: &crate::runtime_snapshot::ResolvedAgent,
    parent_policy: &FrozenRunPolicy,
    child_selection: &cookie_agent_protocol::ModelSelection,
    inherited_suffix: &[cookie_agent_protocol::FrozenModelBinding],
    inherited_depth_ceiling: u32,
    result_limits: policy::ResultLimits,
    memory: &crate::permissions::MemoryVariables,
) -> Result<FrozenRunPolicy, EngineError> {
    freeze_delegated_agent_policy(
        child_agent,
        Arc::clone(&parent_policy.registry),
        Arc::clone(&parent_policy.runtime),
        child_selection,
        inherited_suffix,
        None,
        inherited_depth_ceiling,
        policy::FreezeOptions {
            result_limits,
            model_retry: parent_policy.model_retry,
            inherited_authored_caches: Some(
                inherited_suffix
                    .iter()
                    .map(|binding| parent_policy.authored_cache(binding))
                    .collect(),
            ),
        },
        memory,
    )
}

/// A child's policy on the chain its call's `model` and `effort` chose
/// (`chain`, first model first, each at its level): an agent with models of
/// its own freezes it over them, one that inherits its parent's takes it as
/// its inherited models.
pub(crate) fn freeze_delegated_chain_policy(
    child_agent: &crate::runtime_snapshot::ResolvedAgent,
    parent_policy: &FrozenRunPolicy,
    inherited_suffix: &[cookie_agent_protocol::FrozenModelBinding],
    chain: &[cookie_agent_protocol::ModelSelection],
    inherited_depth_ceiling: u32,
    result_limits: policy::ResultLimits,
    memory: &crate::permissions::MemoryVariables,
) -> Result<FrozenRunPolicy, EngineError> {
    let first = chain.first().ok_or(EngineError::NoRunnableModel)?;
    let inheriting = child_agent.resolved_fallback.is_empty();
    let bindings = if inheriting {
        chain
            .iter()
            .map(|selection| {
                crate::model_snapshots::binding_for_selection(
                    &parent_policy.runtime.current_manifest,
                    &parent_policy.runtime.models,
                    selection,
                )
            })
            .collect::<Result<Vec<_>, _>>()?
    } else {
        Vec::new()
    };
    // A model keeps the cache its parent resolved for it, at whatever level.
    let parent_cache = |binding: &cookie_agent_protocol::FrozenModelBinding| {
        parent_policy.authored_cache(binding).or_else(|| {
            inherited_suffix
                .iter()
                .find(|candidate| candidate.selection.model == binding.selection.model)
                .and_then(|candidate| parent_policy.authored_cache(candidate))
        })
    };
    freeze_delegated_agent_policy(
        child_agent,
        Arc::clone(&parent_policy.registry),
        Arc::clone(&parent_policy.runtime),
        first,
        if inheriting {
            &bindings
        } else {
            inherited_suffix
        },
        (!inheriting).then_some(chain),
        inherited_depth_ceiling,
        policy::FreezeOptions {
            result_limits,
            model_retry: parent_policy.model_retry,
            inherited_authored_caches: inheriting
                .then(|| bindings.iter().map(&parent_cache).collect()),
        },
        memory,
    )
}

pub(super) fn delegate_client_run_id(
    invocation_id: InvocationId,
) -> cookie_agent_protocol::ClientRunId {
    cookie_agent_protocol::ClientRunId::new(format!("delegate:{invocation_id}"))
        .expect("bounded delegate client run id")
}

const DELEGATED_CONTEXT_MAX_BYTES: usize = 64 * 1024;

fn context_seed_from_history(history: Vec<oven_sdk::HistoryTurn>) -> Vec<DelegatedContextTurn> {
    let mut turns = history
        .into_iter()
        .filter_map(|turn| match turn {
            oven_sdk::HistoryTurn::User(message) => {
                let text = message
                    .content
                    .into_iter()
                    .filter_map(|part| match part {
                        oven_sdk::InputPart::Text(text) => Some(text.text),
                        _ => None,
                    })
                    .collect::<String>();
                (!text.is_empty()).then_some(DelegatedContextTurn {
                    role: DelegatedContextRole::User,
                    text,
                })
            }
            oven_sdk::HistoryTurn::Assistant(turn) => {
                let text = turn
                    .message
                    .content
                    .into_iter()
                    .filter_map(|part| match part {
                        oven_sdk::AssistantPart::Text(text) => Some(text.text),
                        _ => None,
                    })
                    .collect::<String>();
                (!text.is_empty()).then_some(DelegatedContextTurn {
                    role: DelegatedContextRole::Assistant,
                    text,
                })
            }
            oven_sdk::HistoryTurn::System(_) | oven_sdk::HistoryTurn::Tool(_) => None,
        })
        .collect::<Vec<_>>();
    let mut excess = turns
        .iter()
        .map(|turn| turn.text.len())
        .sum::<usize>()
        .saturating_sub(DELEGATED_CONTEXT_MAX_BYTES);
    let mut retained_from = 0;
    while retained_from < turns.len() && turns[retained_from].text.len() <= excess {
        excess -= turns[retained_from].text.len();
        retained_from += 1;
    }
    turns.drain(..retained_from);
    if excess > 0
        && let Some(turn) = turns.first_mut()
    {
        let mut boundary = excess;
        while !turn.text.is_char_boundary(boundary) {
            boundary += 1;
        }
        turn.text.drain(..boundary);
    }
    turns
}

#[derive(Clone)]
pub(super) struct DelegateTeaser {
    pub(super) session_id: SessionId,
    /// Model-facing handle; falls back to the UUID for pre-handle sessions.
    pub(super) short_id: String,
    pub(super) status: SessionStatus,
    pub(super) preview: String,
    pub(super) total_lines: u64,
    /// How the run ended when it did not complete; `preview` is then its
    /// last message, not a result.
    pub(super) ending: Option<ended::RunEnding>,
}

pub(super) fn delegate_teaser(
    child: &session::SessionProjection,
    child_session_id: SessionId,
    status: SessionStatus,
    child_run_id: Option<RunId>,
    limits: PreviewLimits,
) -> DelegateTeaser {
    let (text, ending) = delegate_report_text(child, status, child_run_id);
    let short_id = child
        .meta
        .short_id
        .clone()
        .unwrap_or_else(|| child_session_id.to_string());
    DelegateTeaser {
        session_id: child_session_id,
        preview: preview_text(&text, &short_id, limits),
        short_id,
        status,
        total_lines: text.lines().count() as u64,
        ending,
    }
}

/// What a subagent's run reports: a completed run's final text, or the last
/// message of a run that ended without completing, and how it ended.
fn delegate_report_text(
    child: &session::SessionProjection,
    status: SessionStatus,
    child_run_id: Option<RunId>,
) -> (String, Option<ended::RunEnding>) {
    let outcome = child_run_id.and_then(|run_id| child.run_outcome(run_id).ok().flatten());
    let ran = outcome.as_ref().map(|run| run.status);
    if let Some(
        ran @ (SessionStatus::Failed | SessionStatus::Cancelled | SessionStatus::Interrupted),
    ) = ran
        && let Ok(end) = ended::run_end(&child.log, child_run_id)
    {
        return (end.text, end.ending.or_else(|| ended::RunEnding::bare(ran)));
    }
    // A run that never started, or one the log let go of, still says how
    // it ended when it did not complete.
    let ending = if ran == Some(SessionStatus::Completed) {
        None
    } else {
        ended::RunEnding::bare(status)
    };
    (
        outcome.and_then(|run| run.final_text).unwrap_or_default(),
        ending,
    )
}

fn delegate_final_text(child: &session::SessionProjection, child_run_id: Option<RunId>) -> String {
    child_run_id
        .and_then(|run_id| child.run_outcome(run_id).ok().flatten())
        .and_then(|run| run.final_text)
        .unwrap_or_default()
}

/// The last assistant message of `log`'s most recent turn: a completed
/// run's final text, else that run's last model turn's text.
pub(in crate::runtime) fn last_assistant_text(
    log: &crate::events::EventLog,
) -> Result<String, EngineError> {
    Ok(ended::run_end(log, None)?.text)
}

/// A subagent report within `limits`, or its first and last lines around a
/// marker that pages the rest through `read_subagent_result`.
fn preview_text(text: &str, handle: &str, limits: PreviewLimits) -> String {
    let limits = limits.with_byte_ceiling(cookie_agent_config::SUBAGENT_OUTPUT_MAX_BYTES);
    let whole = text.lines().collect::<Vec<_>>().join("\n");
    if text.lines().count() <= limits.max_lines && whole.len() <= limits.max_bytes {
        return whole;
    }
    let (head, tail) = preview::split(text, text, true, text.len() as u64, limits);
    let marker = preview::marker(
        &preview::omitted(preview::newlines(text), text.len() as u64, head, tail),
        &format!(
            "`read_subagent_result(subagent=\"{handle}\", offset={})`",
            // The 1-based number of the first line the preview left out.
            preview::newlines(head) + 1
        ),
    );
    preview::render(head, &marker, tail.trim_end_matches('\n'))
}

pub(super) const fn session_status_name(status: SessionStatus) -> &'static str {
    match status {
        SessionStatus::Idle => "running",
        SessionStatus::Running => "running",
        SessionStatus::Completed => "completed",
        SessionStatus::Failed => "failed",
        SessionStatus::Cancelled => "stopped",
        SessionStatus::Interrupted => "interrupted",
        SessionStatus::Unknown => "unknown",
    }
}

const fn background_queue_limit_reached(limit: u32, queued: u32) -> bool {
    queued >= limit.saturating_mul(4)
}

/// The page `request` asks for of a subagent's latest result `text`, numbered from 1
/// as `read` numbers a file's lines, with `read`'s line cut, page cap, and
/// continuation marker. A running subagent has no result to page yet; for a
/// finished one, a window past its last line is an error.
fn paginated_subagent_result(
    child: (SessionId, Option<&str>),
    status: &str,
    reason: Option<&str>,
    text: &str,
    request: cookie_agent_runtime_api::text_tools::LineRequest,
) -> Result<ToolResult, cookie_agent_runtime_api::ToolError> {
    use cookie_agent_runtime_api::text_tools;
    let mut output = format!("<status>{status}</status>\n");
    // Why a run that did not complete ended, outside the paged text.
    if let Some(reason) = reason {
        output.push_str(&format!(
            "<reason>{}</reason>\n",
            cookie_agent_runtime_api::sanitize_tool_display(reason, 1024)
        ));
    }
    output.push_str("<content>\n");
    let page = text_tools::page_text(
        text,
        request.resolve_text(text),
        text_tools::MAX_PAGE_BYTES.saturating_sub(output.len()),
    );
    if status != "running" {
        let label = reference_label(Some(child.0), child.1).unwrap_or_default();
        page.check_in_range(&format!("the result of {label}"))?;
    }
    output.push_str(&page.text);
    output.push_str("</content>");
    if let Some(marker) = page.continuation() {
        output.push('\n');
        output.push_str(&marker);
    }
    let shown = page.excerpt.join("\n");
    Ok(ToolResult {
        display: delegate_display(
            Some(session_display(child.0, child.1, status.to_owned())),
            (!shown.is_empty()).then(|| report_markdown(&shown)),
        ),
        background: None,
        retained_output: None,
        title: safe_display("Read subagent result"),
        output,
        metadata: serde_json::json!({
            "offset": page.start_line,
            "limit": request.limit(),
            "total_lines": page.total_lines,
            "next_offset": page.next_offset,
        }),
        attachments: Vec::new(),
        additional_messages: Vec::new(),
        loaded_tools: Vec::new(),
    })
}

/// The model-facing reference for a session: its handle when one exists, else
/// the full UUID.
fn reference_label(session_id: Option<SessionId>, short_id: Option<&str>) -> Option<String> {
    short_id
        .map(str::to_owned)
        .or_else(|| session_id.map(|id| id.to_string()))
}

pub(crate) fn completed_delegate_result(
    child: &session::SessionProjection,
    child_run_id: Option<RunId>,
    limits: PreviewLimits,
) -> ToolResult {
    terminal_delegate_result(child, child_run_id, SessionStatus::Completed, limits)
}

fn terminal_delegate_result(
    child: &session::SessionProjection,
    child_run_id: Option<RunId>,
    status: SessionStatus,
    limits: PreviewLimits,
) -> ToolResult {
    let teaser = delegate_teaser(child, child.meta.session_id, status, child_run_id, limits);
    let output = render_delegate_teaser_body(
        &teaser.preview,
        teaser.status,
        teaser.total_lines,
        &teaser.short_id,
        teaser.ending.as_ref(),
    );
    let metadata = serde_json::json!({
        "session_id": teaser.session_id,
        "handle": teaser.short_id,
        "status": session_status_name(teaser.status),
        "total_lines": teaser.total_lines,
    });
    // Clients see the subagent's whole report, not the model's preview.
    let report = delegate_final_text(child, child_run_id);
    let display = delegate_display(
        Some(session_display(
            teaser.session_id,
            child.meta.short_id.as_deref(),
            format!(
                "{} · {}",
                child.meta.creation_selection.agent,
                session_status_name(teaser.status)
            ),
        )),
        (!report.trim().is_empty()).then(|| report_markdown(&report)),
    );
    structured_delegate_result("Subagent finished", output, metadata, Some(display))
}

/// A subagent's session as a delegate result shows it, labeled `label`.
fn session_display(session_id: SessionId, short_id: Option<&str>, label: String) -> DisplayBlock {
    DisplayBlock::SessionRef {
        session_id,
        short_id: short_id.map(str::to_owned),
        label: Some(label),
    }
}

/// The longest subagent report a display holds before the budget cuts it.
const MAX_REPORT_DISPLAY_BYTES: usize = 48 * 1024;

/// A subagent's report as a `markdown` block.
fn report_markdown(report: &str) -> DisplayBlock {
    let (head, omitted_lines) =
        cookie_agent_runtime_api::text_head(report, MAX_REPORT_DISPLAY_BYTES);
    DisplayBlock::Markdown {
        text: head.to_owned(),
        omitted_lines,
    }
}

/// A delegate result's display: the subagent's session, then `body`.
fn delegate_display(
    session: Option<DisplayBlock>,
    body: Option<DisplayBlock>,
) -> Vec<cookie_agent_protocol::Open<DisplayBlock>> {
    cookie_agent_protocol::fit_result_display(
        session
            .into_iter()
            .chain(body)
            .map(cookie_agent_protocol::Open::Known)
            .collect(),
    )
}

/// A delegate result. Without `display` it shows its output, after the
/// subagent's session when it names one.
fn structured_delegate_result(
    title: &str,
    output: String,
    metadata: Value,
    display: Option<Vec<cookie_agent_protocol::Open<DisplayBlock>>>,
) -> ToolResult {
    let display = display.unwrap_or_else(|| {
        let session = metadata["session_id"]
            .as_str()
            .and_then(|id| id.parse::<SessionId>().ok())
            .map(|id| {
                session_display(
                    id,
                    metadata["handle"].as_str(),
                    metadata["status"].as_str().unwrap_or("unknown").to_owned(),
                )
            });
        delegate_display(session, Some(DisplayBlock::text(output.clone())))
    });
    ToolResult {
        display,
        background: None,
        retained_output: None,
        title: safe_display(title),
        output,
        metadata,
        attachments: Vec::new(),
        additional_messages: Vec::new(),
        loaded_tools: Vec::new(),
    }
}

pub(super) fn cancelled_delegate_result(
    child_session_id: SessionId,
    short_id: Option<&str>,
    partial_report: Option<String>,
) -> ToolResult {
    let label = reference_label(Some(child_session_id), short_id)
        .expect("cancel result has a session reference");
    let mut output = format!("Delegate cancelled. [subagent session {label}]");
    if let Some(report) = &partial_report {
        output.push_str(&format!(" Partial report: {}", safe_display(report)));
    }
    structured_delegate_result(
        "Delegate cancelled",
        output,
        serde_json::json!({
            "status": "cancelled",
            "session_id": child_session_id,
            "handle": short_id,
            "partial_report": partial_report,
        }),
        None,
    )
}

pub(super) fn cancelled_delegate_result_with_reason(
    child_session_id: Option<SessionId>,
    short_id: Option<&str>,
    reason: &str,
) -> ToolResult {
    let mut output = format!("Delegate cancelled: {}.", safe_display(reason));
    if let Some(label) = reference_label(child_session_id, short_id) {
        output.push_str(&format!(" [subagent session {label}]"));
    }
    structured_delegate_result(
        "Delegate cancelled",
        output,
        serde_json::json!({
            "status": "cancelled",
            "session_id": child_session_id,
            "handle": short_id,
            "reason": reason,
        }),
        None,
    )
}

pub(super) fn delegate_failure_result(
    child_session_id: Option<SessionId>,
    short_id: Option<&str>,
    reason: &str,
) -> ToolResult {
    let mut output = format!("Delegate failed: {}.", safe_display(reason));
    if let Some(label) = reference_label(child_session_id, short_id) {
        output.push_str(&format!(" [subagent session {label}]"));
    }
    structured_delegate_result(
        "Delegate failed",
        output,
        serde_json::json!({
            "status": "failed",
            "session_id": child_session_id,
            "handle": short_id,
            "reason": reason,
        }),
        None,
    )
}

fn validate_redelivery_mode(
    durable_background: bool,
    redelivery_background: bool,
) -> Result<(), EngineError> {
    if durable_background != redelivery_background {
        let durable = if durable_background {
            "background"
        } else {
            "foreground"
        };
        let redelivery = if redelivery_background {
            "background"
        } else {
            "foreground"
        };
        return Err(EngineError::ToolFailed(format!(
            "delegate redelivery execution mode conflict: durable invocation is {durable}, redelivery requested {redelivery}"
        )));
    }
    Ok(())
}

pub(super) fn is_delegation_event_append_failure(error: &EngineError) -> bool {
    matches!(
        error,
        EngineError::DelegationEvents(DelegationEventError::Session(
            crate::session::SessionError::Event(_)
        )) | EngineError::ActorStopped
    )
}

/// A delegated child whose admission failed before it got a run.
struct FailedChild {
    child_session_id: SessionId,
    invocation_id: InvocationId,
    root_session_id: SessionId,
    background: bool,
}

#[cfg(test)]
mod concurrency_tests {
    use super::{
        DELEGATED_CONTEXT_MAX_BYTES, DelegateTeaser, background_queue_limit_reached,
        cancelled_delegate_result, cancelled_delegate_result_with_reason,
        context_seed_from_history, delegate_failure_result, paginated_subagent_result,
        preview_text, render_background_completion, render_delegate_teaser_body,
        validate_redelivery_mode,
    };
    use crate::runtime::delegation::ended::RunEnding;

    #[test]
    fn delegate_outputs_are_concise_and_preserve_metadata() {
        let session_id = cookie_agent_protocol::SessionId::new_v7();
        let cases = [
            (
                cancelled_delegate_result(session_id, None, Some("Work so far".into())),
                format!(
                    "Delegate cancelled. [subagent session {session_id}] Partial report: Work so far"
                ),
                serde_json::json!({"session_id": session_id, "handle": null, "status": "cancelled", "partial_report": "Work so far"}),
            ),
            (
                cancelled_delegate_result(session_id, None, None),
                format!("Delegate cancelled. [subagent session {session_id}]"),
                serde_json::json!({"session_id": session_id, "handle": null, "status": "cancelled", "partial_report": null}),
            ),
            (
                cancelled_delegate_result_with_reason(Some(session_id), None, "Parent stopped"),
                format!("Delegate cancelled: Parent stopped. [subagent session {session_id}]"),
                serde_json::json!({"session_id": session_id, "handle": null, "status": "cancelled", "reason": "Parent stopped"}),
            ),
            (
                cancelled_delegate_result_with_reason(None, None, "Parent stopped"),
                "Delegate cancelled: Parent stopped.".into(),
                serde_json::json!({"session_id": null, "handle": null, "status": "cancelled", "reason": "Parent stopped"}),
            ),
            (
                delegate_failure_result(Some(session_id), None, "Child unavailable"),
                format!("Delegate failed: Child unavailable. [subagent session {session_id}]"),
                serde_json::json!({"session_id": session_id, "handle": null, "status": "failed", "reason": "Child unavailable"}),
            ),
            (
                delegate_failure_result(None, None, "Child unavailable"),
                "Delegate failed: Child unavailable.".into(),
                serde_json::json!({"session_id": null, "handle": null, "status": "failed", "reason": "Child unavailable"}),
            ),
        ];
        for (result, output, metadata) in cases {
            assert_eq!(result.output, output);
            assert_eq!(result.metadata, metadata);
            assert!(serde_json::from_str::<serde_json::Value>(&result.output).is_err());
            assert!(result.attachments.is_empty());
            assert!(result.additional_messages.is_empty());
        }
    }

    #[test]
    fn delegate_outputs_surface_the_handle_in_place_of_the_uuid() {
        let session_id = cookie_agent_protocol::SessionId::new_v7();
        let handle = "explore_1a2b3c4d";
        let cancelled = cancelled_delegate_result(session_id, Some(handle), None);
        assert_eq!(
            cancelled.output,
            "Delegate cancelled. [subagent session explore_1a2b3c4d]"
        );
        assert_eq!(
            cancelled.metadata["session_id"],
            serde_json::json!(session_id)
        );
        assert_eq!(cancelled.metadata["handle"], serde_json::json!(handle));
        let failed = delegate_failure_result(Some(session_id), Some(handle), "Child unavailable");
        assert_eq!(
            failed.output,
            "Delegate failed: Child unavailable. [subagent session explore_1a2b3c4d]"
        );
        assert!(!failed.output.contains(&session_id.to_string()));
    }

    #[test]
    fn background_notification_snapshot_matches_the_foreground_teaser_body() {
        let teaser = DelegateTeaser {
            session_id: cookie_agent_protocol::SessionId::new_v7(),
            short_id: "explore_1a2b3c4d".into(),
            status: cookie_agent_protocol::SessionStatus::Completed,
            preview: "first line\nsecond line".into(),
            total_lines: 79,
            ending: None,
        };
        // Line breaks survive, exactly as in the foreground result.
        insta::assert_snapshot!(
            render_background_completion(&teaser),
            @r###"
<subagent_report session_id="explore_1a2b3c4d" status="completed">
first line
second line

[subagent session explore_1a2b3c4d; completed; 79 lines; use `read_subagent_result(subagent="explore_1a2b3c4d")` for the full output]
</subagent_report>
"###
        );
    }

    #[test]
    fn foreground_tool_result_text_snapshot_matches_the_shared_teaser_body() {
        // `terminal_delegate_result` renders exactly this body, so this is the
        // foreground `delegate_subagent` tool-result text.
        insta::assert_snapshot!(
            render_delegate_teaser_body(
                "first line\nsecond line",
                cookie_agent_protocol::SessionStatus::Completed,
                79,
                "explore_1a2b3c4d",
                None,
            ),
            @r###"
first line
second line

[subagent session explore_1a2b3c4d; completed; 79 lines; use `read_subagent_result(subagent="explore_1a2b3c4d")` for the full output]
"###
        );
    }

    fn ended(status: cookie_agent_protocol::SessionStatus, reason: Option<&str>) -> RunEnding {
        RunEnding {
            status,
            reason: reason.map(str::to_owned),
        }
    }

    #[test]
    fn a_run_that_did_not_complete_reports_why_and_its_last_message_apart() {
        use cookie_agent_protocol::SessionStatus;

        let failed = ended(
            SessionStatus::Failed,
            Some("model error (rate limited): 429"),
        );
        let body = render_delegate_teaser_body(
            "fixed two tests\nnow running the suite",
            SessionStatus::Failed,
            2,
            "worker_1a2b3c4d",
            Some(&failed),
        );
        // Why first, then the last message under its own label, then the
        // footer with the status and how to start a new turn.
        let (why, rest) = body.split_once("\n\n").expect("paragraphs");
        assert_eq!(why, failed.sentence());
        assert!(why.contains("model error (rate limited): 429"));
        let (label, rest) = rest.split_once('\n').expect("label line");
        assert_eq!(label, failed.last_message_label());
        assert!(rest.starts_with("fixed two tests\nnow running the suite\n\n["));
        let footer = rest.lines().last().unwrap();
        assert!(footer.contains("; failed; 2 lines"), "{footer}");
        assert!(footer.contains("send_message"), "{footer}");
        assert!(!footer.contains("full output"), "{footer}");
        assert!(!body.contains("(no output)"));

        // No text: no label; no reason: only the status.
        let cancelled = ended(SessionStatus::Cancelled, None);
        let body = render_delegate_teaser_body(
            "",
            SessionStatus::Cancelled,
            0,
            "worker_1a2b3c4d",
            Some(&cancelled),
        );
        assert!(
            body.starts_with(&format!("{}\n\n[", cancelled.sentence())),
            "{body}"
        );
        assert!(!body.contains(cancelled.last_message_label()));
        assert!(!body.contains("(no output)"));
        assert!(body.contains("; stopped;"));

        // A long last message is cut like a result, its marker pointing at
        // the rest.
        let long = (1..=150)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let preview = preview_text(&long, "worker_1a2b3c4d", report_limits());
        let body = render_delegate_teaser_body(
            &preview,
            SessionStatus::Interrupted,
            150,
            "worker_1a2b3c4d",
            Some(&ended(
                SessionStatus::Interrupted,
                Some("the daemon restarted"),
            )),
        );
        assert!(body.contains("read_subagent_result(subagent=\"worker_1a2b3c4d\", offset=21)"));
        assert!(
            body.lines()
                .last()
                .unwrap()
                .contains("; interrupted; 150 lines;")
        );
    }

    #[test]
    fn a_report_names_its_status_and_carries_the_ending() {
        use cookie_agent_protocol::SessionStatus;

        for (status, word, why) in [
            (
                SessionStatus::Failed,
                "failed",
                "model error (rate limited): provider returned 429 after 3 retries",
            ),
            (SessionStatus::Cancelled, "stopped", "stopped by the user"),
            (
                SessionStatus::Interrupted,
                "interrupted",
                "the daemon restarted during the run",
            ),
        ] {
            let ending = ended(status, Some(why));
            let said = "I've fixed the two parser tests; now running the full engine suite…";
            let teaser = DelegateTeaser {
                session_id: cookie_agent_protocol::SessionId::new_v7(),
                short_id: "worker_1a2b3c4d".into(),
                status,
                preview: said.into(),
                total_lines: 1,
                ending: Some(ending.clone()),
            };
            let report = render_background_completion(&teaser);
            assert!(report.starts_with(&format!(
                "<subagent_report session_id=\"worker_1a2b3c4d\" status=\"{word}\">\n{}",
                ending.sentence()
            )));
            assert!(report.contains(why));
            assert!(report.contains(said));
        }
    }

    #[test]
    fn delegate_display_fields_are_bounded_and_control_free_without_changing_metadata() {
        let session_id = cookie_agent_protocol::SessionId::new_v7();
        let text = format!("\x1b\n\t{}", "é".repeat(2048));
        for (result, key) in [
            (
                cancelled_delegate_result(session_id, None, Some(text.clone())),
                "partial_report",
            ),
            (
                cancelled_delegate_result_with_reason(Some(session_id), None, &text),
                "reason",
            ),
            (
                delegate_failure_result(Some(session_id), None, &text),
                "reason",
            ),
        ] {
            assert_eq!(result.metadata[key], text);
            assert!(result.output.len() < 1200);
            assert!(!result.output.chars().any(char::is_control));
            assert_eq!(result.output.matches(&session_id.to_string()).count(), 1);
        }
    }

    #[test]
    fn background_queue_rejects_only_at_four_times_concurrency() {
        assert!(!background_queue_limit_reached(4, 15));
        assert!(background_queue_limit_reached(4, 16));
        assert!(background_queue_limit_reached(4, 17));
    }

    #[test]
    fn redelivery_execution_mode_must_match_in_both_directions() {
        assert!(validate_redelivery_mode(false, false).is_ok());
        assert!(validate_redelivery_mode(true, true).is_ok());
        let foreground_to_background = validate_redelivery_mode(false, true)
            .expect_err("foreground to background must fail")
            .to_string();
        assert!(foreground_to_background.contains("durable invocation is foreground"));
        assert!(foreground_to_background.contains("requested background"));
        let background_to_foreground = validate_redelivery_mode(true, false)
            .expect_err("background to foreground must fail")
            .to_string();
        assert!(background_to_foreground.contains("durable invocation is background"));
        assert!(background_to_foreground.contains("requested foreground"));
    }

    #[test]
    fn complete_preview_drops_the_full_output_hint() {
        insta::assert_snapshot!(
            render_delegate_teaser_body(
                "first line\nsecond line",
                cookie_agent_protocol::SessionStatus::Completed,
                2,
                "explore_1a2b3c4d",
                None,
            ),
            @r###"
first line
second line

[subagent session explore_1a2b3c4d; completed; 2 lines; full output shown]
"###
        );
    }

    #[test]
    fn preview_keeps_its_shape_but_not_other_control_characters() {
        let body = render_delegate_teaser_body(
            "- item\n\tindented\x1b[31m red\x07",
            cookie_agent_protocol::SessionStatus::Completed,
            2,
            "explore_1a2b3c4d",
            None,
        );
        assert!(body.starts_with("- item\n\tindented [31m red \n\n[subagent session"));
        let empty = render_delegate_teaser_body(
            "",
            cookie_agent_protocol::SessionStatus::Completed,
            0,
            "explore_1a2b3c4d",
            None,
        );
        assert!(empty.starts_with("(no output)\n\n[subagent session"));
    }

    fn report_limits() -> crate::preview::PreviewLimits {
        crate::preview::PreviewLimits {
            max_lines: 100,
            max_bytes: 10 * 1024,
            head_lines: 20,
            tail_lines: 20,
        }
    }

    #[test]
    fn long_reports_show_their_first_and_last_lines_around_a_marker() {
        let limits = report_limits();
        let report = (1..=150)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let preview = preview_text(&report, "explore_1a2b3c4d", limits);
        let mut expected = (1..=20)
            .map(|line| format!("line {line}\n"))
            .collect::<String>();
        expected.push_str(
            "[… 110 lines omitted. Read more: `read_subagent_result(subagent=\"explore_1a2b3c4d\", \
             offset=21)`]\n",
        );
        expected.push_str(
            &(131..=150)
                .map(|line| format!("line {line}"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        assert_eq!(preview, expected);
        // The marker replaces the footer's hint.
        let body = render_delegate_teaser_body(
            &preview,
            cookie_agent_protocol::SessionStatus::Completed,
            150,
            "explore_1a2b3c4d",
            None,
        );
        assert!(body.ends_with("\n\n[subagent session explore_1a2b3c4d; completed; 150 lines]"));

        // Within both limits the report is whole and says so.
        for report in ["", "one line", "trailing blank\n\n", "two\nlines"] {
            let preview = preview_text(report, "h", limits);
            assert!(!preview.contains("omitted"), "{preview:?}");
            let body = render_delegate_teaser_body(
                &preview,
                cookie_agent_protocol::SessionStatus::Completed,
                report.lines().count() as u64,
                "h",
                None,
            );
            assert!(body.ends_with("full output shown]"), "{body:?}");
        }
    }

    #[test]
    fn preview_is_line_and_utf8_bounded() {
        let limits = report_limits();
        let text = (0..30)
            .map(|index| format!("{index}: {}", "é".repeat(200)))
            .collect::<Vec<_>>()
            .join("\n");
        let preview = preview_text(&text, "h", limits);
        // At most twenty lines from each end, the marker, and 10 KiB of report.
        assert!(preview.lines().count() <= 41);
        let marker = preview
            .lines()
            .find(|line| line.starts_with("[… "))
            .expect("marker");
        assert!(preview.len() - marker.len() <= 10 * 1024 + 2);
        assert!(std::str::from_utf8(preview.as_bytes()).is_ok());
    }

    #[test]
    fn result_pages_match_read_line_numbering_and_empty_running_shape() {
        use cookie_agent_protocol::{DisplayBlock, SessionId};

        let child = SessionId::new_v7();
        let session = |label: &str| {
            cookie_agent_protocol::Open::Known(DisplayBlock::SessionRef {
                session_id: child,
                short_id: Some("explore_1a2b3c4d".into()),
                label: Some(label.into()),
            })
        };
        let window = |offset, limit| {
            cookie_agent_runtime_api::text_tools::LineRequest::new(Some(offset), Some(limit))
                .unwrap()
        };
        let page = paginated_subagent_result(
            (child, Some("explore_1a2b3c4d")),
            "completed",
            None,
            "one\ntwo\nthree",
            window(2, 1),
        )
        .unwrap();
        // Line 2, numbered from 1, and where to continue.
        assert_eq!(
            page.output,
            "<status>completed</status>\n<content>\n2: two\n</content>\n[1 more line; continue with offset=3]"
        );
        assert_eq!(page.metadata["total_lines"], 3);
        assert_eq!(page.metadata["next_offset"], 3);
        // The last page ends without a marker; past it is an error.
        let last = paginated_subagent_result(
            (child, Some("explore_1a2b3c4d")),
            "completed",
            None,
            "one\ntwo\nthree",
            window(3, 5),
        )
        .unwrap();
        assert_eq!(
            last.output,
            "<status>completed</status>\n<content>\n3: three\n</content>"
        );
        assert_eq!(
            paginated_subagent_result(
                (child, Some("explore_1a2b3c4d")),
                "completed",
                None,
                "one\ntwo\nthree",
                window(4, 5),
            )
            .unwrap_err()
            .message(),
            "offset=4 is past the end of the result of explore_1a2b3c4d, which has 3 lines"
        );
        // Clients see the subagent and the page's own text.
        assert_eq!(
            page.display,
            [
                session("completed"),
                cookie_agent_protocol::Open::Known(DisplayBlock::markdown("two")),
            ]
        );

        let running = paginated_subagent_result(
            (child, Some("explore_1a2b3c4d")),
            "running",
            None,
            "",
            window(1, 20),
        )
        .unwrap();
        assert_eq!(
            running.output,
            "<status>running</status>\n<content>\n</content>"
        );
        assert_eq!(running.metadata["total_lines"], 0);
        assert_eq!(running.display, [session("running")]);

        // Why a run ended stands outside the paged text.
        let failed = paginated_subagent_result(
            (child, Some("explore_1a2b3c4d")),
            "failed",
            Some("model error (rate limited): 429"),
            "one\ntwo",
            window(2, 5),
        )
        .unwrap();
        let (head, content) = failed.output.split_once("<content>\n").unwrap();
        assert!(head.contains("<reason>model error (rate limited): 429</reason>"));
        assert!(content.starts_with("2: two\n</content>"));
        assert_eq!(failed.metadata["total_lines"], 2);
    }

    #[test]
    fn inherited_context_is_text_only_and_truncates_oldest_bytes_first() {
        let history = vec![
            oven_sdk::HistoryTurn::system(oven_sdk::SystemMessage::new(vec![
                oven_sdk::SystemPart::Text(oven_sdk::TextPart::new("private system prompt")),
            ])),
            oven_sdk::HistoryTurn::user(oven_sdk::UserMessage::new(vec![
                oven_sdk::InputPart::Text(oven_sdk::TextPart::new("old-user".repeat(125))),
            ])),
            oven_sdk::HistoryTurn::tool(oven_sdk::ToolMessage::new(vec![
                oven_sdk::ToolResultPart::new(
                    "call",
                    oven_sdk::ToolContent::Text("secret tool output".into()),
                ),
            ])),
            oven_sdk::HistoryTurn::assistant(oven_sdk::CompletedTurn::new(
                oven_sdk::AssistantMessage::new(vec![
                    oven_sdk::AssistantPart::Text(oven_sdk::TextPart::new("n".repeat(70_000))),
                    oven_sdk::AssistantPart::ToolResult(oven_sdk::ToolResultPart::new(
                        "hosted",
                        oven_sdk::ToolContent::Text("hosted output".into()),
                    )),
                ]),
                oven_sdk::Finish::new(oven_sdk::Usage::default(), oven_sdk::FinishReason::Stop),
            )),
        ];
        let seed = context_seed_from_history(history);
        assert_eq!(seed.len(), 1);
        assert_eq!(
            seed[0].role,
            cookie_agent_protocol::DelegatedContextRole::Assistant
        );
        assert_eq!(seed[0].text.len(), DELEGATED_CONTEXT_MAX_BYTES);
        assert!(!seed[0].text.contains("old-user"));
        assert!(!seed[0].text.contains("tool output"));
    }
}

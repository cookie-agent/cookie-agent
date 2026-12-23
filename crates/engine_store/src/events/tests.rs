use std::{collections::BTreeMap, fs, path::Path, sync::Arc, thread};

use cookie_agent_protocol::{
    AgentId, AgentMode, AgentRevision, ApprovalReasonCode, ApprovalTrigger, ArtifactReference,
    AssistantToolCallRef, AttemptId, CatalogRevision, ClientRunId, CwdIdentity,
    DelegateRequestPayload, DelegationReservation, EventPayload, FrozenModelBinding,
    InternalAgentBackend, InternalAgentFailure, InternalAgentInvocationId, InternalAgentKind,
    InternalAgentRunId, InvocationId, ModelCallId, ModelErrorKind, ModelErrorStage,
    ModelErrorSummary, ModelFinishReason, ModelKey, ModelRevision, OutputStream, PermissionAction,
    PermissionEffect, PersistedAssistantPart, PersistedModelTurn, PreparedPresentation,
    ProviderStateRevision, RecipeRegistryRevision, RunId, RunSelection, RuntimeRevision, SafeCode,
    SafeDisplayText, SafeErrorMessage, SafeInternalAgentCall, SafeToolError, SessionId,
    SessionOrigin, SessionStatus, SessionTitle, Sha256Digest, StoredEvent, ToolCallId,
    ToolCallStart, ToolCallTermination, ToolTerminationOutcome, Usage, VariantId,
};
use serde_json::Value;
use tempfile::tempdir;
use uuid::Uuid;

use super::*;
use crate::{
    bindings::wire_resolved,
    test_support::{agent_snapshot, model_binding_named, run_selection},
};

fn runtime_revision() -> RuntimeRevision {
    RuntimeRevision::new(format!("sha256:{}", "1".repeat(64))).expect("runtime revision")
}

fn catalog_revision() -> CatalogRevision {
    CatalogRevision::new(format!("sha256:{}", "2".repeat(64))).expect("catalog revision")
}

fn provider_revision() -> ProviderStateRevision {
    ProviderStateRevision::new(format!("sha256:{}", "3".repeat(64))).expect("provider revision")
}

fn model_revision() -> ModelRevision {
    ModelRevision::new(format!("sha256:{}", "4".repeat(64))).expect("model revision")
}

fn agent_revision() -> AgentRevision {
    AgentRevision::new(format!("sha256:{}", "5".repeat(64))).expect("agent revision")
}

fn registry_revision() -> RecipeRegistryRevision {
    RecipeRegistryRevision::new(format!("sha256:{}", "6".repeat(64))).expect("registry revision")
}

fn stored_event() -> StoredEvent {
    let session_id = SessionId(Uuid::from_u128(99));
    let agent = agent_snapshot("test", AgentMode::Primary);
    StoredEvent {
        engine_version: None,
        origin: None,
        session_id,
        run_id: None,
        seq: 1,
        timestamp: jiff::Timestamp::new(1, 0).expect("timestamp"),
        payload: EventPayload::SessionCreated {
            delegation_ceiling: None,
            inherited_models: Vec::new(),
            cron: None,
            webhook: None,
            history_format: cookie_agent_protocol::HISTORY_FORMAT,
            short_id: "test_00000000".into(),
            origin: SessionOrigin::Root,
            cwd_identity: CwdIdentity::new("workspace:test").expect("cwd identity"),
            creation_selection: run_selection("test"),
            revisions: revisions(crate::test_support::manifest_of(&agent.fallback_chain[0])),
            creation_agent: Some(Box::new(agent)),
        },
    }
}

/// The test runtime's revisions with the model snapshot `manifest_revision`.
fn revisions(
    manifest_revision: cookie_agent_protocol::ModelSnapshotRevision,
) -> cookie_agent_protocol::RuntimeRevisions {
    cookie_agent_protocol::RuntimeRevisions {
        runtime_revision: runtime_revision(),
        catalog_revision: catalog_revision(),
        provider_state_revision: provider_revision(),
        model_revision: model_revision(),
        agent_revision: agent_revision(),
        recipe_registry_revision: registry_revision(),
        manifest_revision,
    }
}

fn event(
    session_id: SessionId,
    run_id: Option<RunId>,
    seq: u64,
    payload: EventPayload,
) -> StoredEvent {
    StoredEvent {
        engine_version: None,
        origin: None,
        session_id,
        run_id,
        seq,
        timestamp: jiff::Timestamp::new(seq as i64, 0).expect("timestamp"),
        payload,
    }
}

fn fallback_binding(model_id: &str) -> FrozenModelBinding {
    model_binding_named(model_id)
}

fn fallback_error() -> ModelErrorSummary {
    ModelErrorSummary {
        response_body: None,
        kind: ModelErrorKind::RateLimited,
        message: SafeErrorMessage::new("rate limited").expect("safe error"),
        retryable: true,
        stage: ModelErrorStage::ResponseHeaders,
        http_status: Some(429),
        bytes_received: 0,
        vendor_code: None,
        request_id: None,
        retry_after_ms: Some(100),
    }
}

fn orphan_termination(tool_call_id: ToolCallId) -> EventPayload {
    EventPayload::ToolCallTerminated {
        termination: ToolCallTermination {
            tool_call_id,
            owner: AssistantToolCallRef {
                model_turn_seq: 999,
                content_index: 0,
                model_call_id: ModelCallId::new("orphan").expect("model call id"),
                provider_item_id: None,
            },
            outcome: ToolTerminationOutcome::Failed,
            result: None,
            error: Some(SafeToolError {
                code: SafeCode::new("orphan").expect("safe code"),
                message: SafeErrorMessage::new("orphan termination").expect("safe error"),
            }),
            presentation: None,
        },
    }
}

fn write_event_values(path: &Path, values: &[Value]) {
    let contents = values
        .iter()
        .map(|value| serde_json::to_string(value).expect("event value"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(path, contents).expect("write event values");
}

fn push_run_event(
    records: &mut Vec<StoredEvent>,
    session_id: SessionId,
    run_id: RunId,
    payload: EventPayload,
) {
    let seq = records.len() as u64 + 1;
    records.push(event(session_id, Some(run_id), seq, payload));
}

fn push_abandoned_attempt(
    records: &mut Vec<StoredEvent>,
    session_id: SessionId,
    run_id: RunId,
    suffix: &[FrozenModelBinding],
    prompt_fingerprint: &Sha256Digest,
    attempt: (u128, u32, usize, u32),
) {
    let (id, attempt_ordinal, fallback_index, retry_ordinal) = attempt;
    let attempt_id = AttemptId(Uuid::from_u128(id));
    push_run_event(
        records,
        session_id,
        run_id,
        EventPayload::ModelAttemptStarted {
            attempt_id,
            attempt_ordinal,
            fallback_index: fallback_index as u32,
            retry_ordinal,
            resolved_model: wire_resolved(&suffix[fallback_index]),
            prompt_fingerprint: prompt_fingerprint.clone(),
        },
    );
    push_run_event(
        records,
        session_id,
        run_id,
        EventPayload::AttemptAbandoned {
            attempt_id,
            model_error: None,
        },
    );
}

fn attribution_records() -> Vec<StoredEvent> {
    let creation = stored_event();
    let session_id = creation.session_id;
    let run_id = RunId(Uuid::from_u128(200));
    let suffix = [
        fallback_binding("fallback-zero"),
        fallback_binding("fallback-one"),
        fallback_binding("fallback-two"),
    ];
    let mut agent = agent_snapshot("test", AgentMode::Primary);
    agent.fallback_chain = suffix.iter().map(crate::test_support::persisted).collect();
    let selection = RunSelection {
        agent: agent.agent.clone(),
        model: suffix[0].selection.clone(),
        preset: None,
        acp_runtime: None,
    };
    let prompt_fingerprint = agent.prompt_fingerprint.clone();
    let mut records = vec![
        creation,
        event(
            session_id,
            Some(run_id),
            2,
            EventPayload::RunStarted {
                client_run_id: ClientRunId::new("strict-attribution").expect("client run id"),
                selection,
                agent: Some(Box::new(agent)),
                // Frozen against the revisions the session was created with.
                revisions: None,
                internal_agents: crate::test_support::internal_agent_definitions(),
                input_through_seq: 1,
            },
        ),
    ];
    push_abandoned_attempt(
        &mut records,
        session_id,
        run_id,
        &suffix,
        &prompt_fingerprint,
        (1, 1, 0, 0),
    );
    push_abandoned_attempt(
        &mut records,
        session_id,
        run_id,
        &suffix,
        &prompt_fingerprint,
        (2, 2, 0, 1),
    );
    push_run_event(
        &mut records,
        session_id,
        run_id,
        EventPayload::ModelFallback {
            from: wire_resolved(&suffix[0]),
            to: wire_resolved(&suffix[1]),
            from_fallback_index: 0,
            to_fallback_index: 1,
            attempts_on_from: 2,
            error: fallback_error(),
        },
    );
    push_abandoned_attempt(
        &mut records,
        session_id,
        run_id,
        &suffix,
        &prompt_fingerprint,
        (3, 3, 1, 0),
    );
    push_abandoned_attempt(
        &mut records,
        session_id,
        run_id,
        &suffix,
        &prompt_fingerprint,
        (4, 4, 1, 1),
    );
    push_run_event(
        &mut records,
        session_id,
        run_id,
        EventPayload::ModelFallback {
            from: wire_resolved(&suffix[1]),
            to: wire_resolved(&suffix[2]),
            from_fallback_index: 1,
            to_fallback_index: 2,
            attempts_on_from: 2,
            error: fallback_error(),
        },
    );
    push_abandoned_attempt(
        &mut records,
        session_id,
        run_id,
        &suffix,
        &prompt_fingerprint,
        (5, 5, 2, 0),
    );
    records
}

/// The tool-owner check against whole committed turns, as validation did
/// before it kept only their call identities.
fn reference_validate_tool_owner(
    path: &Path,
    run_id: RunId,
    turns: &HashMap<u64, (RunId, cookie_agent_protocol::PersistedModelTurn)>,
    model_call_owners: &HashMap<(RunId, ModelCallId), AssistantToolCallRef>,
    provider_item_owners: &HashMap<(RunId, ProviderItemId), AssistantToolCallRef>,
    owner: &AssistantToolCallRef,
) -> Result<(), EventLogError> {
    let Some((turn_run, turn)) = turns.get(&owner.model_turn_seq) else {
        return corrupt(
            path,
            "tool owner references an unknown committed model turn",
        );
    };
    let Some(cookie_agent_protocol::PersistedAssistantPart::ToolCall {
        id,
        provider_item_id,
        ..
    }) = turn.content.get(owner.content_index as usize)
    else {
        return corrupt(
            path,
            "tool owner content index is not a committed tool call",
        );
    };
    if *turn_run != run_id
        || id != &owner.model_call_id
        || provider_item_id != &owner.provider_item_id
        || model_call_owners.get(&(run_id, id.clone())) != Some(owner)
        || provider_item_id.as_ref().is_some_and(|provider_id| {
            provider_item_owners.get(&(run_id, provider_id.clone())) != Some(owner)
        })
    {
        return corrupt(
            path,
            "tool owner does not match the committed model content",
        );
    }
    Ok(())
}

// Copied from 0384899fe647c26aa54932b1ca92fc42b6d3668e, the parent of a05eedc9;
// only the function name and rustfmt layout differ from the historical validator.
fn reference_validate_records(
    path: &Path,
    session_id: SessionId,
    records: &[StoredEvent],
    initial_taint: &ValidationTaint,
    strict_from_seq: Option<u64>,
) -> Result<ValidationTaint, EventLogError> {
    validate_observed_duplicates(path, records)?;
    let mut taint = initial_taint.clone();
    let mut runs = HashMap::<RunId, RunAttribution>::new();
    let mut approval_owners = HashMap::new();
    let mut attempts = HashMap::<AttemptId, AttemptAttribution>::new();
    let mut turns = HashMap::<u64, (RunId, cookie_agent_protocol::PersistedModelTurn)>::new();
    let mut turn_models = HashMap::<u64, cookie_agent_protocol::ResolvedModelRef>::new();
    let mut usage_turns = HashSet::<u64>::new();
    let mut internal_runs =
        HashMap::<cookie_agent_protocol::InternalAgentRunId, InternalRunAttribution>::new();
    let mut delegations =
        HashMap::<cookie_agent_protocol::InvocationId, DelegationAttribution>::new();
    let mut model_call_owners = HashMap::<(RunId, ModelCallId), AssistantToolCallRef>::new();
    let mut provider_item_owners = HashMap::<(RunId, ProviderItemId), AssistantToolCallRef>::new();
    let mut tool_starts = HashMap::<ToolCallId, (RunId, ToolCallStart)>::new();
    let mut terminated_tools = HashSet::<ToolCallId>::new();
    let mut elided_tools = HashSet::<ToolCallId>::new();
    let mut next_model_turn_seq = 1_u64;
    let mut previous_timestamp = None;
    let mut active_run = None;
    for (index, record) in records.iter().enumerate() {
        if index > 0 && record.seq <= records[index - 1].seq {
            return corrupt(
                path,
                format!(
                    "event sequence {} is not strictly greater than {}",
                    record.seq,
                    records[index - 1].seq
                ),
            );
        }
        if record.session_id != session_id {
            return corrupt(
                path,
                "event envelope session ID does not match its directory",
            );
        }
        if previous_timestamp.is_some_and(|timestamp| record.timestamp < timestamp) {
            return corrupt(path, "event timestamps are not monotonic");
        }
        previous_timestamp = Some(record.timestamp);
        if index == 0 {
            let EventPayload::SessionCreated { .. } = &record.payload else {
                return Err(EventLogError::MissingCreation(path.to_owned()));
            };
            if record.run_id.is_some() {
                return corrupt(path, "invalid initial SessionCreated record");
            }
            continue;
        }
        if matches!(record.payload, EventPayload::SessionCreated { .. }) {
            return corrupt(path, "SessionCreated appeared after sequence 1");
        }
        validate_record_local(path, record)?;
        let strict = strict_from_seq.is_some_and(|from| record.seq >= from);
        let missing_admission =
            |user_input_seq: u64,
             run_id: Option<RunId>,
             input: &cookie_agent_protocol::UserContent| {
                !records[..index].iter().any(|prior| {
                prior.seq == user_input_seq
                    && prior.run_id == run_id
                    && matches!(
                        &prior.payload,
                        EventPayload::UserInputAdmitted { content: admitted, .. } if admitted == input
                    )
            })
            };
        let tainted_prerequisite = if strict {
            false
        } else {
            match &record.payload {
                EventPayload::SkillLoaded { .. } | EventPayload::SkillInvocationNoted { .. }
                    if record.run_id.is_some() =>
                {
                    record.run_id.is_some_and(|run_id| {
                        !runs.contains_key(&run_id) && taint.run_before(run_id, record.seq)
                    })
                }
                EventPayload::SessionTitleCommitted { .. } if record.run_id.is_some() => {
                    record.run_id.is_some_and(|run_id| {
                        !runs.contains_key(&run_id) && taint.run_before(run_id, record.seq)
                    })
                }
                EventPayload::UserInputRecalled {
                    user_input_seq,
                    content: input,
                } => {
                    missing_admission(*user_input_seq, record.run_id, input)
                        && taint.admission_before(*user_input_seq, record.seq)
                }
                EventPayload::ModelAttemptStarted { .. }
                | EventPayload::InternalAgentStarted { .. }
                | EventPayload::ModelFallback { .. }
                | EventPayload::ApprovalRequested { .. } => record.run_id.is_some_and(|run_id| {
                    !runs.contains_key(&run_id) && taint.run_before(run_id, record.seq)
                }),
                EventPayload::TextDelta { attempt_id, .. }
                | EventPayload::ReasoningDelta { attempt_id, .. }
                | EventPayload::ModelRequestPrepared { attempt_id, .. }
                | EventPayload::AttemptAbandoned { attempt_id, .. }
                | EventPayload::ModelReplayEvaluated { attempt_id, .. }
                | EventPayload::ModelTurnCommitted { attempt_id, .. } => {
                    (!attempts.contains_key(attempt_id)
                        && taint.attempt_before(*attempt_id, record.seq))
                        || record.run_id.is_some_and(|run_id| {
                            !runs.contains_key(&run_id) && taint.run_before(run_id, record.seq)
                        })
                }
                EventPayload::ModelUsageRecorded { model_turn_seq, .. } => {
                    (!turns.contains_key(model_turn_seq)
                        && taint.turn_before(*model_turn_seq, record.seq))
                        || record.run_id.is_some_and(|run_id| {
                            !runs.contains_key(&run_id) && taint.run_before(run_id, record.seq)
                        })
                }
                EventPayload::InternalAgentFallback {
                    internal_run_id, ..
                }
                | EventPayload::InternalAgentUsageRecorded {
                    internal_run_id, ..
                } => {
                    (!internal_runs.contains_key(internal_run_id)
                        && taint.internal_run_before(*internal_run_id, record.seq))
                        || record.run_id.is_some_and(|run_id| {
                            !runs.contains_key(&run_id) && taint.run_before(run_id, record.seq)
                        })
                }
                EventPayload::ToolCallStarted { start } => {
                    (!turns.contains_key(&start.owner.model_turn_seq)
                        && taint.turn_before(start.owner.model_turn_seq, record.seq))
                        || record.run_id.is_some_and(|run_id| {
                            !runs.contains_key(&run_id) && taint.run_before(run_id, record.seq)
                        })
                }
                EventPayload::ToolCallTerminated { termination } => {
                    !tool_starts.contains_key(&termination.tool_call_id)
                        && taint.tool_before(termination.tool_call_id, record.seq)
                }
                EventPayload::ToolOutputElided { tool_call_id, .. }
                | EventPayload::ToolCallProgress { tool_call_id, .. }
                | EventPayload::ToolCallLinked { tool_call_id, .. } => {
                    !tool_starts.contains_key(tool_call_id)
                        && taint.tool_before(*tool_call_id, record.seq)
                }
                EventPayload::ApprovalStep { approval_id, .. }
                | EventPayload::ApprovalFinalized { approval_id, .. } => {
                    !approval_owners.contains_key(approval_id)
                        && taint.approval_before(*approval_id, record.seq)
                }
                EventPayload::TreeApprovalGrantCommitted { grant } => {
                    !approval_owners.contains_key(&grant.approval_id)
                        && taint.approval_before(grant.approval_id, record.seq)
                }
                EventPayload::DelegationReserved { reservation, .. } => {
                    taint.delegation_before(reservation.invocation_id, record.seq)
                        || record.run_id.is_some_and(|run_id| {
                            !runs.contains_key(&run_id) && taint.run_before(run_id, record.seq)
                        })
                }
                EventPayload::DelegationProgressed { invocation_id, .. } => {
                    taint.delegation_before(*invocation_id, record.seq)
                        || record.run_id.is_some_and(|run_id| {
                            !runs.contains_key(&run_id) && taint.run_before(run_id, record.seq)
                        })
                }
                EventPayload::DelegationFinished {
                    invocation_id,
                    child_session_id,
                    child_run_id,
                    ..
                } => {
                    let repair_matches = delegations.get(invocation_id).is_some_and(|delegation| {
                        record.run_id == Some(delegation.parent_run_id)
                            && *child_session_id == delegation.child_session_id
                            && *child_run_id == delegation.child_run_id
                            && !delegation.finished
                    });
                    (taint.delegation_before(*invocation_id, record.seq) && !repair_matches)
                        || record.run_id.is_some_and(|run_id| {
                            !runs.contains_key(&run_id) && taint.run_before(run_id, record.seq)
                        })
                }
                _ => record.run_id.is_some_and(|run_id| {
                    !runs.contains_key(&run_id) && taint.run_before(run_id, record.seq)
                }),
            }
        };
        if tainted_prerequisite {
            taint
                .mark_event(record)
                .map_err(|message| EventLogError::Corrupt {
                    path: path.to_owned(),
                    message: message.into(),
                })?;
            continue;
        }
        match &record.payload {
            EventPayload::SessionPermissionOverlaySet { .. } => {
                if record.run_id.is_some() {
                    return corrupt(path, "SessionPermissionOverlaySet must not have run_id");
                }
            }
            EventPayload::DelegationReserved {
                reservation,
                request,
                ..
            } => {
                if record.run_id != Some(reservation.parent_run_id)
                    || record.session_id != reservation.parent_session_id
                    || !runs.contains_key(&reservation.parent_run_id)
                    || delegations
                        .insert(
                            reservation.invocation_id,
                            DelegationAttribution {
                                parent_run_id: reservation.parent_run_id,
                                child_session_id: reservation.child_session_id,
                                resume: request.resume_session_id.is_some(),
                                started: false,
                                child_run_id: None,
                                finished: false,
                                finished_seq: None,
                            },
                        )
                        .is_some()
                {
                    return corrupt(path, "delegation reservation ownership is invalid");
                }
            }
            EventPayload::DelegationProgressed {
                invocation_id,
                stage:
                    cookie_agent_protocol::Open::Known(
                        cookie_agent_protocol::DelegationStage::Started { child_session_id },
                    ),
            } => {
                let Some(delegation) = delegations.get_mut(invocation_id) else {
                    return corrupt(path, "delegation start appeared before its reservation");
                };
                if record.run_id != Some(delegation.parent_run_id)
                    || *child_session_id != delegation.child_session_id
                    || delegation.started
                    || delegation.finished
                {
                    return corrupt(path, "delegation start ownership is invalid");
                }
                delegation.started = true;
            }
            EventPayload::DelegationProgressed {
                invocation_id,
                stage:
                    cookie_agent_protocol::Open::Known(
                        stage @ (cookie_agent_protocol::DelegationStage::RunStarted {
                            child_run_id,
                        }
                        | cookie_agent_protocol::DelegationStage::RunAttached {
                            child_run_id,
                        }),
                    ),
            } => {
                let attached = matches!(
                    stage,
                    cookie_agent_protocol::DelegationStage::RunAttached { .. }
                );
                let Some(delegation) = delegations.get_mut(invocation_id) else {
                    return corrupt(path, "delegation run appeared before its reservation");
                };
                if record.run_id != Some(delegation.parent_run_id)
                    || delegation.child_run_id.is_some()
                    || delegation.finished
                    || (attached && !delegation.resume)
                {
                    return corrupt(path, "delegation run ownership is invalid");
                }
                delegation.child_run_id = Some(*child_run_id);
            }
            EventPayload::DelegationFinished {
                invocation_id,
                child_session_id,
                child_run_id,
                ..
            } => {
                let Some(delegation) = delegations.get_mut(invocation_id) else {
                    return corrupt(path, "delegation finish appeared before its reservation");
                };
                if record.run_id != Some(delegation.parent_run_id)
                    || *child_session_id != delegation.child_session_id
                    || *child_run_id != delegation.child_run_id
                    || delegation.finished
                {
                    return corrupt(path, "delegation finish ownership is invalid");
                }
                if taint.delegation_unrepaired_before(*invocation_id, record.seq) {
                    taint.delegation_repairs.insert(*invocation_id, record.seq);
                }
                delegation.finished = true;
            }
            EventPayload::SkillLoaded { .. } | EventPayload::SkillInvocationNoted { .. } => {
                if record.run_id.is_some() {
                    require_started_run(path, &runs, record.run_id)?;
                }
            }
            EventPayload::DelegateChildTerminated { .. } => {
                if record.run_id.is_some() {
                    return corrupt(path, "DelegateChildTerminated must not have run_id");
                }
            }
            EventPayload::UserInputAdmitted { .. } if record.run_id.is_none() => {
                if active_run.is_some() && !taint.active_run_ordering_before(record.seq) {
                    return corrupt(path, "runless UserInputAdmitted requires no active run");
                }
                if taint.active_run_ordering_before(record.seq) {
                    active_run = None;
                }
            }
            EventPayload::UserInputRecalled {
                user_input_seq,
                content: input,
            } => {
                if record.run_id.is_none()
                    && active_run.is_some()
                    && !taint.active_run_ordering_before(record.seq)
                {
                    return corrupt(path, "runless UserInputRecalled requires no active run");
                }
                if missing_admission(*user_input_seq, record.run_id, input) {
                    return corrupt(path, "UserInputRecalled target is not a prior admission");
                }
            }
            EventPayload::DelegatedContextSeeded { .. } => {
                if record.run_id.is_some() || !runs.is_empty() {
                    return corrupt(
                        path,
                        "DelegatedContextSeeded must be runless and precede the first run",
                    );
                }
            }
            EventPayload::RunStarted {
                agent,
                internal_agents,
                ..
            } => {
                let Some(run_id) = record.run_id else {
                    return corrupt(path, "RunStarted is missing run_id");
                };
                let attribution = RunAttribution {
                    start_seq: record.seq,
                    agent_id: agent.as_deref().expect("a format-8 snapshot").agent.clone(),
                    internal_agents: internal_agents
                        .iter()
                        .map(|definition| (definition.kind, definition.agent.clone()))
                        .collect(),
                    prompt_fingerprint: Some(
                        agent
                            .as_deref()
                            .expect("a format-8 snapshot")
                            .prompt_fingerprint
                            .clone(),
                    ),
                    selected_suffix: agent
                        .as_deref()
                        .expect("a format-8 snapshot")
                        .selected_suffix()
                        .iter()
                        .map(|binding| binding.resolved.clone())
                        .collect(),
                    start_model: None,
                    active_fallback_index: 0,
                    next_attempt_ordinal: 1,
                    attempts_on_active: 0,
                    active_attempt: None,
                    ordering_tainted: false,
                    ended_seq: None,
                    replay_base: None,
                };
                if runs.insert(run_id, attribution).is_some() {
                    return corrupt(path, "run_id has more than one RunStarted event");
                }
                active_run = Some(run_id);
            }
            // A checkpoint inside a running run composed its system prompt
            // afresh: its later attempts carry the new prompt's fingerprint.
            EventPayload::SystemPromptComposed {
                prompt_fingerprint, ..
            } => {
                let run_id = require_started_run(path, &runs, record.run_id)?;
                let run = runs.get_mut(&run_id).expect("started run is indexed");
                if run.ended_seq.is_some() {
                    return corrupt(path, "SystemPromptComposed after its run ended");
                }
                run.prompt_fingerprint = Some(prompt_fingerprint.clone());
            }
            EventPayload::SessionTitleCommitted { change, .. } => {
                let user = matches!(
                    change,
                    cookie_agent_protocol::SessionTitleChange::UserSet { .. }
                        | cookie_agent_protocol::SessionTitleChange::UserClear { .. }
                        | cookie_agent_protocol::SessionTitleChange::UserReset { .. }
                        | cookie_agent_protocol::SessionTitleChange::DelegatedSet { .. }
                );
                if user != record.run_id.is_none() {
                    return corrupt(path, "SessionTitleCommitted has inconsistent run ownership");
                }
                if let Some(run_id) = record.run_id
                    && !runs.contains_key(&run_id)
                {
                    return corrupt(path, "session title references a run before RunStarted");
                }
            }
            EventPayload::ModelAttemptStarted {
                attempt_id,
                attempt_ordinal,
                fallback_index,
                retry_ordinal,
                resolved_model,
                prompt_fingerprint,
            } => {
                let run_id = require_started_run(path, &runs, record.run_id)?;
                if attempts.contains_key(attempt_id) {
                    return corrupt(path, "attempt_id has more than one ModelAttemptStarted");
                }
                let run = runs.get_mut(&run_id).expect("started run is indexed");
                run.ordering_tainted |=
                    taint.run_ordering_between(run_id, run.start_seq, record.seq);
                if strict && run.ordering_tainted {
                    return corrupt(
                        path,
                        "cannot strictly append an attempt after missing run-order prerequisites",
                    );
                }
                if !run.ordering_tainted && run.active_attempt.is_some() {
                    return corrupt(
                        path,
                        "ModelAttemptStarted appeared before the prior attempt ended",
                    );
                }
                if !run.ordering_tainted && *attempt_ordinal != run.next_attempt_ordinal {
                    return corrupt(path, "attempt_ordinal is not contiguous within its run");
                }
                let Ok(fallback_index) = usize::try_from(*fallback_index) else {
                    return corrupt(path, "fallback_index does not index the frozen suffix");
                };
                if !run.ordering_tainted && fallback_index != run.active_fallback_index {
                    return corrupt(
                        path,
                        "attempt fallback_index is not the active frozen suffix entry",
                    );
                }
                let Some(expected_model) = run.selected_suffix.get(fallback_index) else {
                    return corrupt(path, "fallback_index does not index the frozen suffix");
                };
                if resolved_model != expected_model {
                    return corrupt(
                        path,
                        "attempt resolved model does not match its frozen suffix entry",
                    );
                }
                if run.prompt_fingerprint.as_ref() != Some(prompt_fingerprint) {
                    return corrupt(path, "attempt prompt fingerprint does not match RunStarted");
                }
                if !run.ordering_tainted && *retry_ordinal != run.attempts_on_active {
                    return corrupt(
                        path,
                        "retry_ordinal is not contiguous for the active fallback entry",
                    );
                }
                run.next_attempt_ordinal = attempt_ordinal.saturating_add(1);
                run.active_fallback_index = fallback_index;
                run.attempts_on_active = retry_ordinal.saturating_add(1);
                run.active_attempt = Some(*attempt_id);
                attempts.insert(
                    *attempt_id,
                    AttemptAttribution {
                        started_seq: record.seq,
                        run_id,
                        resolved_model: resolved_model.clone(),
                        finished: false,
                        committed: false,
                        abandoned: false,
                    },
                );
            }
            EventPayload::ModelRequestPrepared { attempt_id, .. }
            | EventPayload::TextDelta { attempt_id, .. }
            | EventPayload::ReasoningDelta { attempt_id, .. } => {
                validate_attempt_owner(path, &attempts, *attempt_id, record.run_id)?;
            }
            EventPayload::AttemptAbandoned { attempt_id, .. } => {
                let run_id =
                    validate_abandoned_attempt_owner(path, &attempts, *attempt_id, record.run_id)?;
                let run = runs.get_mut(&run_id).expect("started run is indexed");
                run.ordering_tainted |=
                    taint.run_ordering_between(run_id, run.start_seq, record.seq);
                if strict && run.ordering_tainted {
                    return corrupt(
                        path,
                        "cannot strictly append an attempt terminal after missing prerequisites",
                    );
                }
                finish_attempt(path, &mut runs, &mut attempts, run_id, *attempt_id, false)?;
            }
            EventPayload::ModelReplayEvaluated {
                attempt_id,
                resolved_model,
                base_attempt_id,
                ..
            } => {
                let run = validate_attempt_model(
                    path,
                    &attempts,
                    *attempt_id,
                    record.run_id,
                    resolved_model,
                )?;
                if let Some(base) = base_attempt_id {
                    validate_replay_base(path, &attempts, *attempt_id, *base, run, resolved_model)?;
                }
            }
            EventPayload::ModelTurnCommitted {
                attempt_id,
                model_turn_seq,
                resolved_model,
                turn,
                ..
            } => {
                let run_id = validate_attempt_model(
                    path,
                    &attempts,
                    *attempt_id,
                    record.run_id,
                    resolved_model,
                )?;
                let run = runs.get_mut(&run_id).expect("started run is indexed");
                run.ordering_tainted |=
                    taint.run_ordering_between(run_id, run.start_seq, record.seq);
                if strict && run.ordering_tainted {
                    return corrupt(
                        path,
                        "cannot strictly append a model turn after missing prerequisites",
                    );
                }
                finish_attempt(path, &mut runs, &mut attempts, run_id, *attempt_id, true)?;
                let turn_ordering_tainted = taint.turn_ordering_before(record.seq);
                if *model_turn_seq != next_model_turn_seq && (strict || !turn_ordering_tainted) {
                    return corrupt(path, "model_turn_seq is not contiguous");
                }
                next_model_turn_seq = model_turn_seq.saturating_add(1);
                for (content_index, part) in turn.content.iter().enumerate() {
                    if let cookie_agent_protocol::PersistedAssistantPart::ToolCall {
                        id,
                        provider_item_id,
                        ..
                    } = part
                    {
                        let owner = AssistantToolCallRef {
                            model_turn_seq: *model_turn_seq,
                            content_index: content_index as u32,
                            model_call_id: id.clone(),
                            provider_item_id: provider_item_id.clone(),
                        };
                        if model_call_owners
                            .insert((run_id, id.clone()), owner.clone())
                            .is_some()
                        {
                            return corrupt(path, "model call id is reused within a run");
                        }
                        if let Some(provider_item_id) = provider_item_id
                            && provider_item_owners
                                .insert((run_id, provider_item_id.clone()), owner)
                                .is_some()
                        {
                            return corrupt(path, "provider item id is reused within a run");
                        }
                    }
                }
                if turns
                    .insert(*model_turn_seq, (run_id, turn.clone()))
                    .is_some()
                {
                    return corrupt(path, "model turn sequence is duplicated");
                }
                turn_models.insert(*model_turn_seq, resolved_model.clone());
            }
            EventPayload::ModelUsageRecorded {
                model_turn_seq,
                agent_id,
                resolved_model,
                ..
            } => {
                let run_id = require_started_run(path, &runs, record.run_id)?;
                let Some((turn_run, _)) = turns.get(model_turn_seq) else {
                    return corrupt(path, "usage references an unknown committed model turn");
                };
                if *turn_run != run_id
                    || turn_models.get(model_turn_seq) != Some(resolved_model)
                    || runs.get(&run_id).map(|run| &run.agent_id) != Some(agent_id)
                    || !usage_turns.insert(*model_turn_seq)
                {
                    return corrupt(path, "usage ownership does not match its model turn");
                }
            }
            EventPayload::InternalAgentStarted {
                invocation_id,
                internal_run_id,
                kind,
                backend,
                ..
            } => {
                let run_id = require_started_run(path, &runs, record.run_id)?;
                let active_model = match backend {
                    cookie_agent_protocol::InternalAgentBackend::Model { resolved_model } => {
                        Some(resolved_model.clone())
                    }
                    cookie_agent_protocol::InternalAgentBackend::Builtin { .. } => None,
                };
                if internal_runs
                    .insert(
                        *internal_run_id,
                        InternalRunAttribution {
                            start_seq: record.seq,
                            invocation_id: *invocation_id,
                            kind: *kind,
                            run_id,
                            active_model,
                            usage_recorded_in_phase: false,
                            model_phase_taint_seen: 0,
                            usage_phase_taint_seen: 0,
                            finished_seq: None,
                        },
                    )
                    .is_some()
                {
                    return corrupt(path, "internal_run_id has more than one start");
                }
            }
            EventPayload::InternalAgentFallback {
                invocation_id,
                internal_run_id,
                kind,
                from,
                to,
                ..
            } => {
                let run_id = require_started_run(path, &runs, record.run_id)?;
                let Some(internal) = internal_runs.get_mut(internal_run_id) else {
                    return corrupt(path, "internal fallback appeared before its start");
                };
                let from_model = match from {
                    cookie_agent_protocol::InternalAgentBackend::Model { resolved_model } => {
                        Some(resolved_model)
                    }
                    cookie_agent_protocol::InternalAgentBackend::Builtin { .. } => None,
                };
                let model_phase_taint = taint
                    .internal_model_phase_taint_before(*internal_run_id, record.seq)
                    .filter(|tainted| {
                        *tainted > internal.start_seq && *tainted > internal.model_phase_taint_seen
                    });
                if strict && model_phase_taint.is_some() {
                    return corrupt(
                        path,
                        "cannot strictly append internal fallback after a missing phase transition",
                    );
                }
                if internal.invocation_id != *invocation_id
                    || internal.kind != *kind
                    || internal.run_id != run_id
                    || (model_phase_taint.is_none() && internal.active_model.as_ref() != from_model)
                {
                    return corrupt(path, "internal fallback ownership does not match its run");
                }
                internal.active_model = match to {
                    cookie_agent_protocol::InternalAgentBackend::Model { resolved_model } => {
                        Some(resolved_model.clone())
                    }
                    cookie_agent_protocol::InternalAgentBackend::Builtin { .. } => None,
                };
                internal.usage_recorded_in_phase = false;
                if let Some(tainted) = model_phase_taint {
                    internal.model_phase_taint_seen = tainted;
                }
                if let Some(tainted) = taint
                    .internal_usage_phase_taint_before(*internal_run_id, record.seq)
                    .filter(|tainted| *tainted > internal.start_seq)
                {
                    internal.usage_phase_taint_seen = tainted;
                }
            }
            EventPayload::InternalAgentUsageRecorded {
                internal_run_id,
                kind,
                agent_id,
                resolved_model,
                ..
            } => {
                let run_id = require_started_run(path, &runs, record.run_id)?;
                let Some(internal) = internal_runs.get_mut(internal_run_id) else {
                    return corrupt(path, "internal usage appeared before its start");
                };
                let model_phase_taint = taint
                    .internal_model_phase_taint_before(*internal_run_id, record.seq)
                    .filter(|tainted| {
                        *tainted > internal.start_seq && *tainted > internal.model_phase_taint_seen
                    });
                let usage_phase_taint = taint
                    .internal_usage_phase_taint_before(*internal_run_id, record.seq)
                    .filter(|tainted| {
                        *tainted > internal.start_seq && *tainted > internal.usage_phase_taint_seen
                    });
                if strict && (model_phase_taint.is_some() || usage_phase_taint.is_some()) {
                    return corrupt(
                        path,
                        "cannot strictly append internal usage after a missing phase transition",
                    );
                }
                if internal.kind != *kind
                    || internal.run_id != run_id
                    || (model_phase_taint.is_none()
                        && internal.active_model.as_ref() != Some(resolved_model))
                    || runs[&run_id]
                        .internal_agents
                        .iter()
                        .any(|(frozen, agent)| frozen == kind && agent != agent_id)
                    || (usage_phase_taint.is_none() && internal.usage_recorded_in_phase)
                {
                    return corrupt(path, "internal usage ownership does not match its run");
                }
                internal.active_model = Some(resolved_model.clone());
                internal.usage_recorded_in_phase = true;
                if let Some(tainted) = model_phase_taint {
                    internal.model_phase_taint_seen = tainted;
                }
                if let Some(tainted) = usage_phase_taint {
                    internal.usage_phase_taint_seen = tainted;
                }
            }
            EventPayload::ModelFallback {
                from,
                to,
                from_fallback_index,
                to_fallback_index,
                attempts_on_from,
                ..
            } => {
                let run_id = require_started_run(path, &runs, record.run_id)?;
                let run = runs.get_mut(&run_id).expect("started run is indexed");
                run.ordering_tainted |=
                    taint.run_ordering_between(run_id, run.start_seq, record.seq);
                if strict && run.ordering_tainted {
                    return corrupt(
                        path,
                        "cannot strictly append fallback after missing run-order prerequisites",
                    );
                }
                if !run.ordering_tainted && run.active_attempt.is_some() {
                    return corrupt(
                        path,
                        "ModelFallback appeared before the active attempt ended",
                    );
                }
                let Ok(from_index) = usize::try_from(*from_fallback_index) else {
                    return corrupt(path, "ModelFallback index does not index the frozen suffix");
                };
                let Ok(to_index) = usize::try_from(*to_fallback_index) else {
                    return corrupt(path, "ModelFallback index does not index the frozen suffix");
                };
                let Some(adjacent_index) = from_index.checked_add(1) else {
                    return corrupt(path, "ModelFallback source index cannot advance");
                };
                if (!run.ordering_tainted && from_index != run.active_fallback_index)
                    || to_index != adjacent_index
                {
                    return corrupt(
                        path,
                        "ModelFallback transition is not adjacent from the active entry",
                    );
                }
                let Some(expected_from) = run.selected_suffix.get(from_index) else {
                    return corrupt(
                        path,
                        "ModelFallback source does not index the frozen suffix",
                    );
                };
                let Some(expected_to) = run.selected_suffix.get(to_index) else {
                    return corrupt(
                        path,
                        "ModelFallback target does not index the frozen suffix",
                    );
                };
                if from != expected_from || to != expected_to {
                    return corrupt(
                        path,
                        "ModelFallback models do not match the frozen suffix transition",
                    );
                }
                if *attempts_on_from == 0
                    || (!run.ordering_tainted && *attempts_on_from != run.attempts_on_active)
                {
                    return corrupt(
                        path,
                        "ModelFallback attempt count does not match started attempts",
                    );
                }
                run.active_fallback_index = to_index;
                run.attempts_on_active = 0;
            }
            EventPayload::ToolCallStarted { start } => {
                let run_id = require_started_run(path, &runs, record.run_id)?;
                reference_validate_tool_owner(
                    path,
                    run_id,
                    &turns,
                    &model_call_owners,
                    &provider_item_owners,
                    &start.owner,
                )?;
                if tool_starts
                    .insert(start.tool_call_id, (run_id, start.clone()))
                    .is_some()
                {
                    return corrupt(path, "tool_call_id has more than one start");
                }
            }
            EventPayload::ToolCallTerminated { termination } => {
                let Some((run_id, start)) = tool_starts.get(&termination.tool_call_id) else {
                    return corrupt(path, "tool termination appeared before its start");
                };
                if record.run_id != Some(*run_id) || !termination.matches_start(start) {
                    return corrupt(path, "tool termination ownership does not match its start");
                }
                if strict && taint.tool_terminal_before(termination.tool_call_id, record.seq) {
                    return corrupt(
                        path,
                        "cannot strictly append tool termination after a missing terminal transition",
                    );
                }
                if !terminated_tools.insert(termination.tool_call_id) {
                    return corrupt(path, "tool call has more than one terminal event");
                }
            }
            EventPayload::ToolOutputElided { tool_call_id, .. } => {
                let Some((run_id, _)) = tool_starts.get(tool_call_id) else {
                    return corrupt(path, "tool elision appeared before its start");
                };
                let terminal_tainted = taint.tool_terminal_before(*tool_call_id, record.seq);
                if record.run_id != Some(*run_id)
                    || (!terminated_tools.contains(tool_call_id) && !terminal_tainted)
                    || (strict && terminal_tainted)
                    || !elided_tools.insert(*tool_call_id)
                {
                    return corrupt(path, "tool elision ownership or ordering is invalid");
                }
            }
            EventPayload::ToolCallProgress { tool_call_id, .. }
            | EventPayload::ToolCallLinked { tool_call_id, .. } => {
                let Some((run_id, _)) = tool_starts.get(tool_call_id) else {
                    return corrupt(path, "tool lifecycle event appeared before its start");
                };
                let terminal_tainted = taint.tool_terminal_before(*tool_call_id, record.seq);
                if record.run_id != Some(*run_id)
                    || terminated_tools.contains(tool_call_id)
                    || (strict && terminal_tainted)
                {
                    return corrupt(
                        path,
                        "tool lifecycle event has invalid ownership or ordering",
                    );
                }
            }
            EventPayload::ApprovalRequested { request } => {
                let Some(run_id) = record.run_id else {
                    return corrupt(path, "ApprovalRequested is missing run_id");
                };
                if !runs.contains_key(&run_id) {
                    return corrupt(path, "approval references a run before RunStarted");
                }
                if approval_owners
                    .insert(
                        request.approval_id(),
                        ApprovalOwner {
                            run: run_id,
                            settled_seq: None,
                        },
                    )
                    .is_some()
                {
                    return corrupt(
                        path,
                        "approval_id has more than one ApprovalRequested event",
                    );
                }
            }
            EventPayload::ApprovalStep { approval_id, .. }
            | EventPayload::ApprovalFinalized { approval_id, .. } => {
                validate_approval_owner(path, &approval_owners, *approval_id, record.run_id)?;
            }
            EventPayload::TreeApprovalGrantCommitted { grant } => {
                validate_approval_owner(path, &approval_owners, grant.approval_id, record.run_id)?;
            }
            EventPayload::Diagnostic { .. } | EventPayload::RecordOmitted { .. } => {
                if record.run_id.is_some() {
                    require_started_run(path, &runs, record.run_id)?;
                }
            }
            _ => {
                require_started_run(path, &runs, record.run_id)?;
            }
        }
        if matches!(record.payload, EventPayload::RunFinished { .. }) && record.run_id == active_run
        {
            active_run = None;
        }
    }
    Ok(taint)
}

fn assert_storage_matches_full_projection(storage: &mut EventStorage) {
    let expected = storage
        .all
        .iter()
        .map(|event| event.as_ref().clone())
        .collect::<Vec<_>>();
    let expected_run = expected
        .iter()
        .rev()
        .find_map(|event| match &event.payload {
            EventPayload::RunStarted { selection, .. } => event
                .run_id
                .map(|run| (event.seq, run, selection.model.clone())),
            _ => None,
        });
    let expected_checkpoint = expected
        .iter()
        .rev()
        .find_map(|event| match &event.payload {
            EventPayload::ContextCheckpointCommitted { commit } => {
                Some((event.seq, commit.boundaries.input_through_seq))
            }
            _ => None,
        });
    let expected_usage = expected
        .iter()
        .rev()
        .find_map(|event| match &event.payload {
            EventPayload::ModelUsageRecorded { usage, .. } => super::usage_total(event.seq, usage),
            _ => None,
        })
        .or_else(|| {
            expected
                .iter()
                .rev()
                .find_map(|event| match &event.payload {
                    EventPayload::ModelTurnCommitted { turn, .. } => {
                        super::usage_total(event.seq, &turn.usage)
                    }
                    _ => None,
                })
        });
    assert_eq!(storage.index.last_run_started, expected_run);
    assert_eq!(
        (
            storage.index.last_checkpoint_seq,
            storage.index.last_checkpoint_input_through_seq
        ),
        expected_checkpoint.unwrap_or_default()
    );
    assert_eq!(storage.index.latest_real_usage(), expected_usage);
    let first = storage.snapshot();
    let second = storage.snapshot();
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(
        first
            .iter()
            .map(|event| event.as_ref().clone())
            .collect::<Vec<_>>(),
        expected
    );
}

/// `records`, the first attempt of `attribution_records`' run, then a prompt
/// a checkpoint inside the run composed, an attempt carrying its fingerprint,
/// and one carrying the run's own again.
fn composed_prompt_records() -> (Vec<StoredEvent>, Sha256Digest) {
    let mut records = attribution_records()[..4].to_vec();
    let session_id = records[0].session_id;
    let run_id = records[1].run_id.expect("run id");
    let EventPayload::RunStarted { agent, .. } = &records[1].payload else {
        unreachable!("run started at index 1");
    };
    let started = agent
        .as_deref()
        .expect("a format-8 snapshot")
        .prompt_fingerprint
        .clone();
    let composed = Sha256Digest::of_bytes(b"composed at a checkpoint");
    push_run_event(
        &mut records,
        session_id,
        run_id,
        EventPayload::SystemPromptComposed {
            composed_prompt: "composed at a checkpoint".into(),
            prompt_fingerprint: composed.clone(),
            blocks: None,
        },
    );
    let suffix = [fallback_binding("fallback-zero")];
    push_abandoned_attempt(
        &mut records,
        session_id,
        run_id,
        &suffix,
        &composed,
        (11, 2, 0, 1),
    );
    push_abandoned_attempt(
        &mut records,
        session_id,
        run_id,
        &suffix,
        &started,
        (12, 3, 0, 2),
    );
    (records, composed)
}

/// A run of history format 9 (`docs/site/specs/session-setup.md` 5.1): a
/// `run_started` with its selection alone, the prompt its admission
/// composed, and two fallbacks.
fn lean_run_records() -> (Vec<StoredEvent>, [FrozenModelBinding; 3], Sha256Digest) {
    let creation = stored_event();
    let session_id = creation.session_id;
    let run_id = RunId(Uuid::from_u128(300));
    let suffix = [
        fallback_binding("fallback-zero"),
        fallback_binding("fallback-one"),
        fallback_binding("fallback-two"),
    ];
    let prompt = "Lean run prompt.";
    let fingerprint = Sha256Digest::of_bytes(prompt.as_bytes());
    let mut records = vec![
        creation,
        event(
            session_id,
            Some(run_id),
            2,
            EventPayload::RunStarted {
                client_run_id: ClientRunId::new("lean-run").expect("client run id"),
                selection: RunSelection {
                    agent: AgentId::new("test").expect("agent id"),
                    model: suffix[0].selection.clone(),
                    preset: None,
                    acp_runtime: None,
                },
                agent: None,
                revisions: None,
                internal_agents: Vec::new(),
                input_through_seq: 1,
            },
        ),
    ];
    push_run_event(
        &mut records,
        session_id,
        run_id,
        EventPayload::SystemPromptComposed {
            composed_prompt: prompt.into(),
            prompt_fingerprint: fingerprint.clone(),
            blocks: None,
        },
    );
    push_abandoned_attempt(
        &mut records,
        session_id,
        run_id,
        &suffix,
        &fingerprint,
        (1, 1, 0, 0),
    );
    for (index, attempt) in [(1_usize, 2_u128), (2, 3)] {
        push_run_event(
            &mut records,
            session_id,
            run_id,
            EventPayload::ModelFallback {
                from: wire_resolved(&suffix[index - 1]),
                to: wire_resolved(&suffix[index]),
                from_fallback_index: index as u32 - 1,
                to_fallback_index: index as u32,
                attempts_on_from: 1,
                error: fallback_error(),
            },
        );
        push_abandoned_attempt(
            &mut records,
            session_id,
            run_id,
            &suffix,
            &fingerprint,
            (attempt, attempt as u32, index, 0),
        );
    }
    (records, suffix, fingerprint)
}

fn validates_strictly(records: &[StoredEvent]) -> bool {
    let path = Path::new("lean-run.jsonl");
    let mut state = ValidationState::new(ValidationTaint::default());
    records.iter().all(|record| {
        validate_record_incremental(path, record.session_id, record, &mut state, true).is_ok()
    })
}

/// The validator of a format-9 run (setup spec 5.5) grows the run's models
/// from its own records: it accepts the fallbacks the run made, and refuses
/// an attempt on a model the run never moved to.
#[test]
fn a_lean_run_validates_its_fallbacks_and_refuses_a_model_it_never_moved_to() {
    let (records, suffix, fingerprint) = lean_run_records();
    assert!(validates_strictly(&records));
    let session_id = records[0].session_id;
    let run_id = records[1].run_id.expect("run id");

    // The first attempt on another model than the selection's.
    let mut first_elsewhere = records[..3].to_vec();
    push_abandoned_attempt(
        &mut first_elsewhere,
        session_id,
        run_id,
        &[suffix[1].clone()],
        &fingerprint,
        (1, 1, 0, 0),
    );
    assert!(!validates_strictly(&first_elsewhere));

    // An attempt at the active index on a model no fallback moved to.
    let mut elsewhere = records.clone();
    let attempt_id = AttemptId(Uuid::from_u128(9));
    push_run_event(
        &mut elsewhere,
        session_id,
        run_id,
        EventPayload::ModelAttemptStarted {
            attempt_id,
            attempt_ordinal: 4,
            fallback_index: 2,
            retry_ordinal: 1,
            resolved_model: wire_resolved(&fallback_binding("test")),
            prompt_fingerprint: fingerprint.clone(),
        },
    );
    assert!(!validates_strictly(&elsewhere));

    // A fallback back to a model the run already left.
    let mut back = records.clone();
    push_run_event(
        &mut back,
        session_id,
        run_id,
        EventPayload::ModelFallback {
            from: wire_resolved(&suffix[2]),
            to: wire_resolved(&suffix[0]),
            from_fallback_index: 2,
            to_fallback_index: 3,
            attempts_on_from: 1,
            error: fallback_error(),
        },
    );
    assert!(!validates_strictly(&back));

    // An attempt that does not carry the prompt in force.
    let mut other_prompt = records[..3].to_vec();
    push_abandoned_attempt(
        &mut other_prompt,
        session_id,
        run_id,
        &suffix,
        &Sha256Digest::of_bytes(b"another prompt"),
        (1, 1, 0, 0),
    );
    assert!(!validates_strictly(&other_prompt));
}

/// A format-9 `run_started` names no blob: its append is one record and one
/// log sync, and adds nothing to the owner journal or the blob directory
/// (setup spec 5.6).
#[test]
fn a_lean_run_start_appends_one_record_and_one_sync_and_nothing_else() {
    let (records, ..) = lean_run_records();
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    let origin = || EventOrigin::new("engine:test").expect("origin");
    let log = EventLog::create(
        path.clone(),
        records[0].session_id,
        origin(),
        records[0].payload.clone(),
    )
    .expect("create log");
    let files = || {
        let mut files = Vec::new();
        let mut pending = vec![directory.path().to_owned()];
        while let Some(directory) = pending.pop() {
            for entry in fs::read_dir(directory).expect("read directory") {
                let entry = entry.expect("directory entry");
                if entry.file_type().expect("file type").is_dir() {
                    pending.push(entry.path());
                } else if entry.path() != path {
                    let length = entry.metadata().expect("metadata").len();
                    files.push((entry.path(), length));
                }
            }
        }
        files.sort();
        files
    };
    let (before_files, before_syncs, before_length) = (
        files(),
        log.syncs_for_test(),
        fs::metadata(&path).expect("log").len(),
    );
    log.append(records[1].run_id, origin(), records[1].payload.clone())
        .expect("append the run start");
    assert_eq!(log.syncs_for_test() - before_syncs, 1);
    assert_eq!(files(), before_files);
    let appended =
        fs::read_to_string(&path).expect("log text")[before_length as usize..].to_owned();
    assert_eq!(appended.lines().count(), 1, "{appended}");
    assert!(!appended.contains("blob"), "{appended}");
}

/// A run's attempts after a prompt a checkpoint inside it composed carry that
/// prompt's fingerprint, not its `run_started` one; such a record names a
/// started run that has not ended.
#[test]
fn attempts_after_a_composed_prompt_carry_its_fingerprint() {
    let (records, _) = composed_prompt_records();
    let path = Path::new("composed-prompt.jsonl");
    let session_id = records[0].session_id;
    let mut state = ValidationState::new(ValidationTaint::default());
    let outcomes = records
        .iter()
        .map(|record| {
            validate_record_incremental(path, session_id, record, &mut state, true).is_ok()
        })
        .collect::<Vec<_>>();
    // The attempt with the run's own fingerprint, after the composed prompt,
    // is refused, and so its abandonment.
    assert_eq!(
        outcomes,
        [true, true, true, true, true, true, true, false, false]
    );

    let mut state = ValidationState::new(ValidationTaint::default());
    for record in &records[..2] {
        validate_record_incremental(path, session_id, record, &mut state, true).unwrap();
    }
    let run_id = records[1].run_id;
    let finished = event(
        session_id,
        run_id,
        3,
        EventPayload::run_finished(cookie_agent_protocol::RunOutcome::completed(None)),
    );
    validate_record_incremental(path, session_id, &finished, &mut state, true).unwrap();
    let late = event(session_id, run_id, 4, records[4].payload.clone());
    assert!(validate_record_incremental(path, session_id, &late, &mut state, true).is_err());
    let unknown_run = event(
        session_id,
        Some(RunId::new_v7()),
        4,
        records[4].payload.clone(),
    );
    assert!(validate_record_incremental(path, session_id, &unknown_run, &mut state, true).is_err());
}

#[test]
fn incremental_validation_matches_historical_reference_corpus() {
    let valid = attribution_records();
    let session_id = valid[0].session_id;
    let run_id = valid[1].run_id.expect("run id");
    let path = Path::new("differential-events.jsonl");

    let mut attempt_reordered = valid.clone();
    let first_payload = attempt_reordered[2].payload.clone();
    attempt_reordered[2].payload = attempt_reordered[3].payload.clone();
    attempt_reordered[3].payload = first_payload;

    let mut duplicate_attempt = valid.clone();
    let mut duplicate = duplicate_attempt[2].clone();
    duplicate.seq = duplicate_attempt.last().expect("last event").seq + 1;
    duplicate.timestamp = jiff::Timestamp::new(duplicate.seq as i64, 0).unwrap();
    duplicate_attempt.push(duplicate);

    let mut attempt_before_run = vec![valid[0].clone(), valid[2].clone()];
    attempt_before_run[1].seq = 2;
    attempt_before_run[1].timestamp = jiff::Timestamp::new(2, 0).unwrap();

    // An interrupted attempt commits its partial turn — which closes the attempt
    // — and only then records the abandonment. The reference validator must
    // accept the same relaxation the incremental one does.
    let mut commit_then_abandon = valid.clone();
    let prompt_fingerprint = match &valid[1].payload {
        EventPayload::RunStarted { agent, .. } => agent
            .as_deref()
            .expect("a format-8 snapshot")
            .prompt_fingerprint
            .clone(),
        _ => unreachable!("run started at index 1"),
    };
    let interrupted_attempt = AttemptId(Uuid::from_u128(901));
    let interrupted_model = wire_resolved(&fallback_binding("fallback-two"));
    push_run_event(
        &mut commit_then_abandon,
        session_id,
        run_id,
        EventPayload::ModelAttemptStarted {
            attempt_id: interrupted_attempt,
            attempt_ordinal: 6,
            fallback_index: 2,
            retry_ordinal: 1,
            resolved_model: interrupted_model.clone(),
            prompt_fingerprint,
        },
    );
    push_run_event(
        &mut commit_then_abandon,
        session_id,
        run_id,
        EventPayload::ModelTurnCommitted {
            attempt_id: interrupted_attempt,
            model_turn_seq: 1,
            resolved_model: interrupted_model,
            input_through_seq: 1,
            turn: PersistedModelTurn {
                content: vec![PersistedAssistantPart::Text {
                    text: "partial answer".into(),
                    metadata: None,
                }],
                provider_options: BTreeMap::new(),
                finish_reason: ModelFinishReason::Aborted,
                usage: Usage::default(),
                response_metadata: BTreeMap::new(),
                provider_metadata: BTreeMap::new(),
                native_replay: None,
            },
            warnings: Vec::new(),
            prefix_fingerprint: None,
        },
    );
    push_run_event(
        &mut commit_then_abandon,
        session_id,
        run_id,
        EventPayload::AttemptAbandoned {
            attempt_id: interrupted_attempt,
            model_error: None,
        },
    );

    let mut timestamp_reversal = valid.clone();
    timestamp_reversal[2].timestamp = jiff::Timestamp::new(1, 0).unwrap();

    let mut sequence_gap = valid.clone();
    for record in &mut sequence_gap[2..] {
        record.seq += 1;
        record.timestamp = jiff::Timestamp::new(record.seq as i64, 0).unwrap();
    }

    let admitted = event(
        session_id,
        Some(run_id),
        3,
        EventPayload::UserInputAdmitted {
            content: "admitted".into(),
            client_input_id: None,
        },
    );
    let recalled = event(
        session_id,
        Some(run_id),
        4,
        EventPayload::UserInputRecalled {
            user_input_seq: 3,
            content: "admitted".into(),
        },
    );
    let admission = vec![
        valid[0].clone(),
        valid[1].clone(),
        admitted,
        recalled.clone(),
    ];
    let missing_admission = vec![valid[0].clone(), valid[1].clone(), recalled];

    let mut broad_taint = ValidationTaint::default();
    broad_taint.mark_broad(3, 3);
    let mut tainted_attempt = valid[..3].to_vec();
    tainted_attempt[2].seq = 4;
    tainted_attempt[2].timestamp = jiff::Timestamp::new(4, 0).unwrap();

    let mut admission_taint = ValidationTaint::default();
    admission_taint.admissions.insert(3, 3);
    let tainted_recall = vec![
        valid[0].clone(),
        valid[1].clone(),
        event(
            session_id,
            Some(run_id),
            4,
            EventPayload::UserInputRecalled {
                user_input_seq: 3,
                content: "missing but tainted".into(),
            },
        ),
    ];

    let cases = vec![
        ("valid", valid, ValidationTaint::default(), true),
        (
            "attempt_reordered",
            attempt_reordered,
            ValidationTaint::default(),
            true,
        ),
        (
            "duplicate_attempt",
            duplicate_attempt,
            ValidationTaint::default(),
            true,
        ),
        (
            "attempt_before_run",
            attempt_before_run,
            ValidationTaint::default(),
            true,
        ),
        (
            "commit_then_abandon",
            commit_then_abandon,
            ValidationTaint::default(),
            true,
        ),
        (
            "timestamp_reversal",
            timestamp_reversal,
            ValidationTaint::default(),
            true,
        ),
        (
            "sequence_gap",
            sequence_gap,
            ValidationTaint::default(),
            true,
        ),
        ("admission", admission, ValidationTaint::default(), true),
        (
            "composed_prompt",
            composed_prompt_records().0,
            ValidationTaint::default(),
            true,
        ),
        (
            "missing_admission",
            missing_admission,
            ValidationTaint::default(),
            true,
        ),
        ("broad_taint", tainted_attempt, broad_taint, false),
        ("admission_taint", tainted_recall, admission_taint, false),
    ];

    for (label, records, initial_taint, strict) in cases {
        let mut accepted = Vec::new();
        let mut incremental = ValidationState::new(initial_taint.clone());
        let mut storage = EventStorage::new(Vec::new());
        for record in records {
            let snapshot_before = storage.snapshot();
            let mut full_candidate = accepted.clone();
            full_candidate.push(record.clone());
            let reference = reference_validate_records(
                path,
                session_id,
                &full_candidate,
                &initial_taint,
                strict.then_some(record.seq),
            );
            let mut incremental_candidate = incremental.clone();
            let one = validate_record_incremental(
                path,
                session_id,
                &record,
                &mut incremental_candidate,
                strict,
            );
            assert_eq!(
                one.is_ok(),
                reference.is_ok(),
                "{label} diverged at sequence {}: incremental={one:?}, reference={reference:?}",
                record.seq
            );
            if let (Ok(()), Ok(reference_taint)) = (one, reference) {
                assert_eq!(
                    incremental_candidate.taint, reference_taint,
                    "{label} taint"
                );
                incremental = incremental_candidate;
                accepted.push(record.clone());
                storage.push(record);
                assert_storage_matches_full_projection(&mut storage);
            } else {
                assert_eq!(storage.snapshot(), snapshot_before, "{label} snapshot");
                let retained_reference = reference_validate_records(
                    path,
                    session_id,
                    &accepted,
                    &initial_taint,
                    if strict {
                        accepted.last().map(|event| event.seq)
                    } else {
                        None
                    },
                )
                .expect("retained prefix remains valid");
                assert_eq!(
                    incremental.taint, retained_reference,
                    "{label} retained taint"
                );
                assert_storage_matches_full_projection(&mut storage);
            }
        }
    }
}

fn assert_log_rebuilt_against_reference(log: &EventLog) {
    let records = log
        .event_snapshot()
        .iter()
        .map(|event| event.as_ref().clone())
        .collect::<Vec<_>>();
    let reference = reference_validate_records(
        log.path(),
        log.session_id,
        &records,
        &log.initial_taint(),
        None,
    )
    .expect("reference accepts retained log");
    assert_eq!(
        log.validation.lock().unwrap().taint,
        reference,
        "rebuilt taint"
    );
    let mut events = log.events.lock().unwrap();
    assert_storage_matches_full_projection(&mut events);
}

#[test]
fn rejected_append_and_persistence_failure_rebuild_incremental_state() {
    let records = attribution_records();
    let creation = records[0].clone();
    let run = records[1].run_id.expect("run id");
    let directory = tempdir().unwrap();
    let rejected = EventLog::create_buffered(
        directory.path().join("buffered.jsonl"),
        creation.session_id,
        cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
        creation.payload.clone(),
    )
    .unwrap();
    rejected
        .append(
            Some(run),
            EventOrigin::new("engine:test").unwrap(),
            records[1].payload.clone(),
        )
        .unwrap();
    let before = rejected.event_snapshot();
    assert!(
        rejected
            .append(
                Some(run),
                EventOrigin::new("engine:test").unwrap(),
                records[1].payload.clone(),
            )
            .is_err()
    );
    assert_eq!(rejected.event_snapshot(), before);
    assert_log_rebuilt_against_reference(&rejected);
    rejected
        .append(
            Some(run),
            EventOrigin::new("engine:test").unwrap(),
            records[2].payload.clone(),
        )
        .expect("valid append succeeds after rejected duplicate rebuild");
    assert_log_rebuilt_against_reference(&rejected);

    let persisted_directory = tempdir().unwrap();
    let persisted_path = persisted_directory
        .path()
        .join("session")
        .join("events.jsonl");
    fs::create_dir(persisted_path.parent().unwrap()).unwrap();
    let persisted = EventLog::create(
        persisted_path.clone(),
        creation.session_id,
        cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
        creation.payload,
    )
    .unwrap();
    let before = persisted.event_snapshot();
    // The next append has to reopen a file whose directory is gone.
    persisted.suspend_writer();
    fs::remove_dir_all(persisted_path.parent().unwrap()).unwrap();
    assert!(
        persisted
            .append(
                Some(run),
                EventOrigin::new("engine:test").unwrap(),
                records[1].payload.clone(),
            )
            .is_err()
    );
    assert_eq!(persisted.event_snapshot(), before);
    assert_log_rebuilt_against_reference(&persisted);
}

#[test]
fn event_storage_snapshot_and_indexes_match_full_projection() {
    let records = attribution_records();
    let mut storage = EventStorage::new(Vec::new());
    for record in records {
        storage.push(record);
        assert_storage_matches_full_projection(&mut storage);
    }
}

#[test]
fn later_events_record_runtime_revisions_only_where_they_changed() {
    let records = attribution_records();
    let creation = records[0].clone();
    let EventPayload::SessionCreated {
        revisions: created, ..
    } = &creation.payload
    else {
        unreachable!("the first record creates the session")
    };
    let EventPayload::RunStarted {
        client_run_id,
        selection,
        agent,
        internal_agents,
        input_through_seq,
        ..
    } = &records[1].payload
    else {
        unreachable!("the second record starts a run")
    };
    let run_started = |name: &str, revisions: &cookie_agent_protocol::RuntimeRevisions| {
        EventPayload::RunStarted {
            client_run_id: ClientRunId::new(format!("{client_run_id}-{name}")).unwrap(),
            selection: selection.clone(),
            agent: agent.clone(),
            revisions: Some(revisions.clone()),
            internal_agents: internal_agents.clone(),
            input_through_seq: *input_through_seq,
        }
    };
    let mut reloaded = created.clone();
    reloaded.runtime_revision =
        cookie_agent_protocol::RuntimeRevision::new(format!("sha256:{}", "9".repeat(64))).unwrap();
    let origin = || EventOrigin::new("engine:test").expect("origin");
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    let log = EventLog::create(
        path.clone(),
        creation.session_id,
        origin(),
        creation.payload.clone(),
    )
    .expect("create log");
    let finish = |run_id| {
        log.append(
            Some(run_id),
            origin(),
            EventPayload::run_finished(cookie_agent_protocol::RunOutcome::completed(None)),
        )
        .expect("finish run");
    };
    for (index, (name, revisions)) in [
        ("unchanged", created),
        ("reloaded", &reloaded),
        ("same-again", &reloaded),
        ("back", created),
    ]
    .into_iter()
    .enumerate()
    {
        let run_id = RunId(Uuid::from_u128(300 + index as u128));
        log.append(Some(run_id), origin(), run_started(name, revisions))
            .expect("start run");
        finish(run_id);
    }

    let reopened = EventLog::open_read_only(path, creation.session_id).expect("reopen");
    let mut fold = cookie_agent_protocol::RevisionFold::default();
    let recorded = reopened
        .event_snapshot()
        .iter()
        .filter_map(|event| {
            let own = match &event.payload {
                EventPayload::RunStarted { revisions, .. } => revisions.clone(),
                _ => {
                    fold.observe(&event.payload);
                    return None;
                }
            };
            Some((own, fold.observe(&event.payload).cloned()))
        })
        .collect::<Vec<_>>();
    assert_eq!(
        recorded,
        vec![
            (None, Some(created.clone())),
            (Some(reloaded.clone()), Some(reloaded.clone())),
            (None, Some(reloaded.clone())),
            (Some(created.clone()), Some(created.clone())),
        ]
    );
}

#[test]
fn truncation_cuts_the_file_and_later_appends_reuse_its_sequences() {
    let records = attribution_records();
    let creation = records[0].clone();
    let origin = || EventOrigin::new("engine:test").expect("origin");
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    let log = EventLog::create(
        path.clone(),
        creation.session_id,
        origin(),
        creation.payload.clone(),
    )
    .expect("create log");
    for record in &records[1..] {
        log.append(record.run_id, origin(), record.payload.clone())
            .expect("append record");
    }
    assert!(log.physical_tip_seq() > 3);
    let kept = log.event_snapshot()[..2].to_vec();
    let replaced = log.event_snapshot()[2].clone();
    let capability = log.write_capability.clone().expect("owned log");

    log.truncate_after(&capability, 2).expect("truncate");
    assert_eq!(log.physical_tip_seq(), 2);
    assert_eq!(log.event_snapshot().as_slice(), kept.as_slice());
    assert_log_rebuilt_against_reference(&log);
    let reopened = EventLog::open_read_only(path.clone(), creation.session_id).expect("reopen");
    assert_eq!(reopened.event_snapshot().as_slice(), kept.as_slice());

    // The freed sequence is reused, and only its timestamp tells the new
    // event from the one it replaced.
    let appended = log
        .append(records[2].run_id, origin(), records[2].payload.clone())
        .expect("append after truncation");
    assert_eq!(appended.seq, 3);
    assert!(log.event_matches(3, appended.timestamp));
    assert!(!log.event_matches(3, replaced.timestamp));
    assert!(!log.event_matches(4, replaced.timestamp));
    let reopened = EventLog::open_read_only(path, creation.session_id).expect("reopen");
    assert_eq!(reopened.physical_tip_seq(), 3);

    // At or past the tip nothing changes; creation is never cut.
    log.truncate_after(&capability, 3)
        .expect("no-op truncation");
    assert_eq!(log.physical_tip_seq(), 3);
    assert!(log.truncate_after(&capability, 0).is_err());
}

/// Per-attempt bookkeeping reaches the file at once but is synced by the
/// next record that syncs, or when the writer closes.
#[test]
fn bookkeeping_records_are_written_at_once_and_synced_with_the_next_record() {
    let syncs = || super::EVENT_LOG_SYNCS.with(std::cell::Cell::get);
    let records = attribution_records();
    let creation = records[0].clone();
    let origin = || EventOrigin::new("engine:test").expect("origin");
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    let log = EventLog::create(
        path.clone(),
        creation.session_id,
        origin(),
        creation.payload.clone(),
    )
    .expect("create log");
    // Stop at the last bookkeeping record, so one is pending at the end.
    let last = records
        .iter()
        .rposition(|record| !super::syncs_on_append(&record.payload))
        .expect("the corpus has bookkeeping");
    let mut deferred = 0;
    for record in &records[1..=last] {
        let before = syncs();
        log.append(record.run_id, origin(), record.payload.clone())
            .expect("append record");
        let synced = super::syncs_on_append(&record.payload);
        assert_eq!(
            syncs() - before,
            usize::from(synced),
            "{:?}",
            record.payload
        );
        deferred += usize::from(!synced);
        // The lines as stored: a format-2 record's large values are in blobs.
        let on_disk = load_jsonl::<Value>(&path).expect("read log");
        assert_eq!(
            on_disk.last().and_then(|event| event["seq"].as_u64()),
            Some(log.physical_tip_seq())
        );
    }
    assert!(deferred < last, "the corpus also has records that sync");

    let before = syncs();
    log.suspend_writer();
    assert_eq!(
        syncs() - before,
        1,
        "closing the writer syncs what is pending"
    );
    let before = syncs();
    log.suspend_writer();
    assert_eq!(syncs(), before, "nothing is pending after that");
}

fn current_delegation_records() -> Vec<StoredEvent> {
    let mut records = attribution_records();
    records.truncate(2);
    let session_id = records[0].session_id;
    let parent_run_id = records[1].run_id.expect("parent run");
    // A reservation of history format 9: the child's selection, here on a
    // model list of its own, so it inherits no models.
    let EventPayload::RunStarted { selection, .. } = &records[1].payload else {
        unreachable!("second fixture event starts the run");
    };
    let selection = selection.clone();
    let append_lifecycle = |records: &mut Vec<StoredEvent>,
                            invocation_id: InvocationId,
                            child_session_id: SessionId,
                            child_run_id: RunId,
                            request: DelegateRequestPayload,
                            attached: bool| {
        let request_fingerprint = crate::delegation_events::delegation_request_fingerprint(
            &selection,
            &[],
            &[],
            &request,
        )
        .expect("delegation fingerprint");
        let reservation = DelegationReservation {
            invocation_id,
            parent_session_id: session_id,
            parent_run_id,
            parent_tool_call_id: ToolCallId(Uuid::from_u128(invocation_id.0.as_u128() + 10)),
            child_session_id,
        };
        push_run_event(
            records,
            session_id,
            parent_run_id,
            EventPayload::DelegationReserved {
                inherited_models: Vec::new(),
                selection: Some(selection.clone()),
                reservation,
                child_agent: None,
                revisions: None,
                cache_strategies: Vec::new(),
                request_fingerprint,
                request,
            },
        );
        push_run_event(
            records,
            session_id,
            parent_run_id,
            EventPayload::delegation_progressed(
                invocation_id,
                cookie_agent_protocol::DelegationStage::Started { child_session_id },
            ),
        );
        push_run_event(
            records,
            session_id,
            parent_run_id,
            EventPayload::delegation_progressed(
                invocation_id,
                if attached {
                    cookie_agent_protocol::DelegationStage::RunAttached { child_run_id }
                } else {
                    cookie_agent_protocol::DelegationStage::RunStarted { child_run_id }
                },
            ),
        );
        push_run_event(
            records,
            session_id,
            parent_run_id,
            EventPayload::DelegationFinished {
                invocation_id,
                child_session_id,
                child_run_id: Some(child_run_id),
                status: SessionStatus::Completed,
                reason: None,
                short_id: Some("explore_00000000".into()),
                preview: "done".into(),
                total_lines: 1,
            },
        );
    };
    let child_session_id = SessionId(Uuid::from_u128(300));
    append_lifecycle(
        &mut records,
        InvocationId(Uuid::from_u128(301)),
        child_session_id,
        RunId(Uuid::from_u128(302)),
        DelegateRequestPayload {
            description: "Golden child".into(),
            prompt: "Inspect the current event format".into(),
            title: SessionTitle::new("Golden child").expect("title"),
            resume_session_id: None,
            inherit_context: false,
            seeded_context: Vec::new(),
            background: true,
            staged_skill: None,
            model: None,
            effort: None,
        },
        false,
    );
    append_lifecycle(
        &mut records,
        InvocationId(Uuid::from_u128(303)),
        child_session_id,
        RunId(Uuid::from_u128(304)),
        DelegateRequestPayload {
            description: "Golden resumed child".into(),
            prompt: "Resume using the current event format".into(),
            title: SessionTitle::new("Golden child").expect("title"),
            resume_session_id: Some(child_session_id),
            inherit_context: false,
            seeded_context: Vec::new(),
            background: false,
            staged_skill: None,
            model: None,
            effort: None,
        },
        true,
    );
    records
}

fn assert_log_open(records: &[StoredEvent], expected: bool, label: &str) {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    let bytes = records
        .iter()
        .flat_map(|record| {
            let mut line = serde_json::to_vec(record).expect("serialize record");
            line.push(b'\n');
            line
        })
        .collect::<Vec<_>>();
    fs::write(&path, bytes).expect("write event log");
    let consistent =
        quarantined_seqs(path, records[0].session_id).is_ok_and(|seqs| seqs.is_empty());
    assert_eq!(consistent, expected, "{label}");
}

/// The records the load of `path` quarantined, or the error of a log that
/// does not open at all.
fn quarantined_seqs(path: PathBuf, session: SessionId) -> Result<Vec<u64>, EventLogError> {
    let log = EventLog::open(path, session)?;
    Ok(log
        .diagnostics()
        .iter()
        .filter(|diagnostic| diagnostic.reason.starts_with("quarantined"))
        .map(|diagnostic| diagnostic.seq)
        .collect())
}

/// Asserts that a load of `path` opens and quarantines a record: a check
/// that once failed the open now leaves that record out.
fn assert_quarantines(path: PathBuf, session: SessionId) {
    let quarantined = quarantined_seqs(path, session).expect("an inconsistent log still opens");
    assert!(!quarantined.is_empty(), "nothing was quarantined");
}

#[test]
fn load_jsonl_truncates_only_a_torn_tail() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    fs::write(&path, b"{\"ok\":true}\n{\"partial\"").expect("write torn log");
    let records = load_jsonl::<Value>(&path).expect("recover log");
    assert_eq!(records, vec![serde_json::json!({"ok": true})]);
    assert_eq!(
        fs::read(&path).expect("read recovered log"),
        b"{\"ok\":true}\n"
    );
}

#[test]
fn shared_jsonl_read_ignores_a_torn_tail_without_truncating() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    let contents = b"{\"ok\":true}\n{\"partial\"";
    fs::write(&path, contents).expect("write torn log");

    let records = load_jsonl_shared::<Value>(&path).expect("read shared log");

    assert_eq!(records, vec![serde_json::json!({"ok": true})]);
    assert_eq!(fs::read(&path).expect("read unchanged log"), contents);
}

#[test]
fn child_recovery_proof_requires_complete_published_history() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    let creation = stored_event();
    let session = creation.session_id;
    let log = EventLog::create_buffered(
        path.clone(),
        session,
        EventOrigin::new("engine:test").expect("origin"),
        creation.payload,
    )
    .expect("buffered log");
    assert_eq!(log.child_recovery_blob_dependencies(), None);
    log.mark_written(log.write_whole(&path).expect("first write"));
    assert_eq!(log.child_recovery_blob_dependencies(), Some(Vec::new()));
    assert_eq!(
        EventLog::open_read_only(path.clone(), session)
            .expect("clean reopen")
            .child_recovery_blob_dependencies(),
        Some(Vec::new()),
    );

    OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("open history")
        .write_all(b"{\"partial\"")
        .expect("write torn tail");
    for log in [
        EventLog::open_read_only(path.clone(), session),
        EventLog::open(path, session),
    ] {
        assert_eq!(
            log.expect("reopen with damage")
                .child_recovery_blob_dependencies(),
            None,
        );
    }
}

#[test]
fn child_recovery_blob_proof_bounds_distinct_digests() {
    let mut proof = ChildRecoveryBlobs::empty();
    for index in 0..64 {
        let digest = format!("{index:064x}");
        for _ in 0..2 {
            proof.note(&digest);
        }
    }
    assert_eq!(proof.0.as_ref().map(BTreeSet::len), Some(64));
    proof.note(&format!("{:064x}", 64));
    assert_eq!(proof.0, None);
    proof.note(&format!("{:064x}", 0));
    assert_eq!(proof.0, None);
}

#[test]
fn read_only_event_log_rejects_appends() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    let records = current_delegation_records();
    let bytes = records
        .iter()
        .flat_map(|record| {
            let mut line = serde_json::to_vec(record).expect("serialize record");
            line.push(b'\n');
            line
        })
        .collect::<Vec<_>>();
    fs::write(&path, bytes).expect("write event log");
    let log = EventLog::open_read_only(path, records[0].session_id).expect("open snapshot");

    let error = log
        .append(
            None,
            EventOrigin::new("engine:test").expect("origin"),
            EventPayload::SessionModelSelected {
                selection: run_selection("test"),
            },
        )
        .expect_err("read-only append must fail");

    assert!(matches!(error, EventLogError::ReadOnly(_)));
}

#[test]
fn torn_tail_recovery_can_write_while_retained_writer_is_open() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    let durability = Arc::new(super::durability::Durability::new(&path));
    let mut writer = EventLogWriter::open(&path, &durability).expect("open retained writer");
    let commit = writer
        .append(b"{\"record\":1}\n", true)
        .expect("append durable record")
        .expect("a commit point");
    durability
        .sync_through(commit)
        .expect("sync durable record");
    OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("open second write handle")
        .write_all(br#"{"torn"#)
        .expect("write torn tail");

    assert_eq!(
        load_jsonl::<Value>(&path).expect("truncate through recovery handle"),
        vec![serde_json::json!({"record": 1})]
    );
    writer
        .append(b"{\"record\":2}\n", true)
        .expect("resume retained writer");
    assert_eq!(
        load_jsonl::<Value>(&path).expect("load resumed log"),
        vec![
            serde_json::json!({"record": 1}),
            serde_json::json!({"record": 2}),
        ]
    );
}

#[test]
fn live_only_stream_output_is_never_appended() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    let records = attribution_records();
    write_event_values(
        &path,
        &records
            .iter()
            .map(|record| serde_json::to_value(record).expect("serialize event"))
            .collect::<Vec<_>>(),
    );
    let log = EventLog::open(path.clone(), records[0].session_id).expect("open event log");
    let run_id = records[1].run_id.expect("run id");
    let attempt_id = AttemptId(Uuid::from_u128(1));
    let tool_call_id = ToolCallId(Uuid::from_u128(2));
    let before = fs::read(&path).expect("read log");
    for payload in [
        EventPayload::TextDelta {
            attempt_id,
            text: "text".into(),
        },
        EventPayload::ReasoningDelta {
            attempt_id,
            text: "reasoning".into(),
        },
        EventPayload::ToolCallProgress {
            tool_call_id,
            message: SafeDisplayText::new("progress").expect("safe progress"),
            display: Some(cookie_agent_protocol::DisplayDelta::append(0, "chunk").into()),
        },
    ] {
        assert!(payload.is_transient());
        let error = log
            .append(
                Some(run_id),
                EventOrigin::new("engine:test").expect("origin"),
                payload,
            )
            .expect_err("live-only output is rejected");
        assert!(matches!(error, EventLogError::Corrupt { .. }), "{error}");
    }
    assert_eq!(fs::read(&path).expect("reread log"), before);
    assert_eq!(log.event_snapshot().len(), records.len());
    assert_eq!(log.physical_tip_seq(), records.last().unwrap().seq);
}

/// A commit point is written, and readable in this process, before its
/// sync; its append returns only after the sync, and the sync holds none of
/// the log's locks.
#[test]
fn a_commit_point_is_written_before_its_sync_and_returns_after_it() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    let creation = stored_event();
    let log = EventLog::create(
        path.clone(),
        creation.session_id,
        cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
        creation.payload,
    )
    .expect("create event log");
    let (sync_reached, release_sync) = log.install_sync_hook_for_test();
    let appending = {
        let log = log.clone();
        thread::spawn(move || {
            log.append(
                None,
                cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
                EventPayload::UserInputAdmitted {
                    content: "steer".into(),
                    client_input_id: None,
                },
            )
        })
    };

    sync_reached.recv().expect("commit point reached its sync");
    assert!(log.snapshot_lock_available_for_test());
    assert_eq!(log.event_snapshot().len(), 2, "readable at once");
    assert_eq!(
        load_whole_records(&path)
            .expect("read written records")
            .len(),
        2,
        "written before its sync"
    );
    assert!(!appending.is_finished(), "the append waits for its sync");
    release_sync.send(()).expect("release sync");
    appending
        .join()
        .expect("append thread")
        .expect("append commit point");
    assert_eq!(log.event_snapshot().len(), 2);
}

/// Several commit points written before a sync starts share it, and one
/// written while a sync is in flight waits for the next.
#[test]
fn commit_points_written_together_share_one_sync() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    let creation = stored_event();
    let origin = || cookie_agent_protocol::EventOrigin::new("engine:test").unwrap();
    let log = EventLog::create(path, creation.session_id, origin(), creation.payload)
        .expect("create event log");
    let capability = log.write_capability.clone().expect("owned log");
    let write = |content: &str| {
        log.write_owned(
            &capability,
            None,
            origin(),
            EventPayload::UserInputAdmitted {
                content: content.into(),
                client_input_id: None,
            },
        )
        .expect("write commit point")
        .1
        .expect("a commit point")
    };
    let first = write("first");
    let second = write("second");
    assert!(!log.is_settled(first) && !log.is_settled(second));
    let before = log.syncs_for_test();
    log.sync_through(second).expect("sync both");
    assert_eq!(log.syncs_for_test() - before, 1);
    assert!(log.is_settled(first));
    log.sync_through(first).expect("already synced");
    assert_eq!(log.syncs_for_test() - before, 1, "covered by the same sync");

    // A commit point written while a sync is held waits for that sync to
    // end and then runs its own.
    let third = write("third");
    let (sync_reached, release_sync) = log.install_sync_hook_for_test();
    let log = &log;
    thread::scope(|scope| {
        let leader = scope.spawn(move || log.sync_through(third));
        sync_reached.recv().expect("first sync started");
        let fourth = write("fourth");
        let follower = scope.spawn(move || log.sync_through(fourth));
        release_sync.send(()).expect("release sync");
        leader.join().expect("leader").expect("leader synced");
        follower.join().expect("follower").expect("follower synced");
        assert!(log.is_settled(fourth));
    });
    assert_eq!(log.syncs_for_test() - before, 3);
}

/// Replaying a real coding session into a new log: an append syncs exactly
/// when its record is a commit point, so a burst of model turns between two
/// commit points adds no sync.
#[test]
fn a_turns_syncs_are_its_commit_points() {
    let records = golden_coding_records();
    let directory = tempdir().expect("temporary directory");
    let log = EventLog::create(
        directory.path().join("events.jsonl"),
        records[0].session_id,
        records[0].origin.clone().expect("origin"),
        records[0].payload.clone(),
    )
    .expect("create log");
    let mut since_commit = Vec::new();
    let mut bursts = 0;
    for record in &records[1..] {
        let before = log.syncs_for_test();
        log.append(
            record.run_id,
            record.origin.clone().expect("origin"),
            record.payload.clone(),
        )
        .expect("append record");
        let commit = super::syncs_on_append(&record.payload);
        assert_eq!(
            log.syncs_for_test() - before,
            usize::from(commit),
            "seq {}: {:?}",
            record.seq,
            record.payload
        );
        if commit {
            bursts += usize::from(
                since_commit
                    .iter()
                    .any(|payload| matches!(payload, EventPayload::ModelTurnCommitted { .. })),
            );
            since_commit.clear();
        } else {
            since_commit.push(record.payload.clone());
        }
    }
    assert!(
        bursts > 1,
        "the session has model turns between commit points"
    );
    let commit_points = records[1..]
        .iter()
        .filter(|record| super::syncs_on_append(&record.payload))
        .count();
    assert!(commit_points < records.len() - 1);
}

/// A crash keeps a prefix of the log: cut at any byte after a commit point,
/// the log reopens with every record through that commit point and nothing
/// out of order after it.
#[test]
fn a_log_cut_after_a_commit_point_reopens_with_everything_through_it() {
    let records = golden_coding_records();
    // The records through the second turn's first tool start: the first
    // turn's tool ends, then a model turn that rides along, then a commit
    // point.
    let first_end = records
        .iter()
        .position(|record| matches!(record.payload, EventPayload::ToolCallTerminated { .. }))
        .expect("a tool end");
    let second_start = first_end
        + records[first_end..]
            .iter()
            .position(|record| matches!(record.payload, EventPayload::ToolCallStarted { .. }))
            .expect("a second turn's tool start");
    let records = &records[..=second_start];
    let commit = records[..second_start]
        .iter()
        .rposition(|record| super::syncs_on_append(&record.payload))
        .expect("a commit point before it");
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    let log = EventLog::create(
        path.clone(),
        records[0].session_id,
        records[0].origin.clone().expect("origin"),
        records[0].payload.clone(),
    )
    .expect("create log");
    for record in &records[1..] {
        log.append(
            record.run_id,
            record.origin.clone().expect("origin"),
            record.payload.clone(),
        )
        .expect("append record");
    }
    drop(log);
    let bytes = fs::read(&path).expect("read log");
    let line_ends = bytes
        .iter()
        .enumerate()
        .filter(|(_, byte)| **byte == b'\n')
        .map(|(index, _)| index + 1)
        .collect::<Vec<_>>();
    assert_eq!(line_ends.len(), records.len());
    // Every line's first and last bytes and every 61st between them: a
    // parse of every byte's cut takes a minute in a debug build.
    let durable = line_ends[commit];
    let mut cuts = std::collections::BTreeSet::new();
    for (start, end) in line_ends[commit..].iter().zip(&line_ends[commit + 1..]) {
        cuts.extend((*start..*end).step_by(61));
        cuts.extend(*start..(*start + 3).min(*end));
        cuts.extend(end.saturating_sub(3).max(*start)..=*end);
    }
    assert_eq!(cuts.first(), Some(&durable));
    assert_eq!(cuts.last(), Some(&bytes.len()));
    let cut_path = directory.path().join("cut.jsonl");
    for length in cuts {
        fs::write(&cut_path, &bytes[..length]).expect("write cut log");
        let reopened =
            EventLog::open(cut_path.clone(), records[0].session_id).expect("reopen cut log");
        let kept = line_ends.iter().filter(|end| **end <= length).count();
        let events = reopened.events();
        assert_eq!(events.len(), kept, "cut at {length}");
        assert!(events.len() > commit, "cut at {length}");
        for (event, record) in events.iter().zip(records) {
            assert_eq!(event.seq, record.seq);
            assert_eq!(event.payload, record.payload);
        }
        assert_eq!(
            fs::metadata(&cut_path).expect("cut log metadata").len(),
            line_ends[kept - 1] as u64,
            "the torn line is cut on open"
        );
    }
}

/// The records of the golden coding session (history format 1, read and
/// converted in memory), which has several turns with parallel tool calls.
fn golden_coding_records() -> Vec<StoredEvent> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../engine/tests/fixtures/history/1/coding/01a152fa-2785-7822-b056-5a3ad818855f");
    let session_id = SessionId(Uuid::parse_str("01a152fa-2785-7822-b056-5a3ad818855f").unwrap());
    EventLog::open_read_only(directory.join("events.jsonl"), session_id)
        .expect("open golden coding log")
        .events()
}

#[test]
fn stored_event_ignores_unknown_envelope_fields() {
    for field in ["legacy", "event_schema_version"] {
        let mut value = serde_json::to_value(stored_event()).expect("serialize record");
        value
            .as_object_mut()
            .expect("record object")
            .insert(field.into(), Value::from(3));
        assert_eq!(
            serde_json::from_value::<StoredEvent>(value).expect("newer envelope"),
            stored_event()
        );
    }
}

#[test]
fn strict_record_decoder_agrees_with_the_tolerant_reader_or_defers_to_it() {
    for record in attribution_records() {
        let line = serde_json::to_vec(&record).expect("serialize record");
        assert_eq!(StoredEvent::decode_strict(&line), Some(record));
    }
    // Members a newer build added are information: ignored, not repaired.
    for field in ["legacy", "event_schema_version"] {
        let mut value = serde_json::to_value(stored_event()).expect("serialize record");
        value[field] = Value::Bool(true);
        let line = serde_json::to_vec(&value).expect("serialize variant");
        assert_eq!(
            StoredEvent::decode_strict(&line),
            Some(stored_event()),
            "{field}"
        );
    }
    // Anything the tolerant reader would repair, report, or skip is left to it.
    for (field, replacement) in [("engine_version", Value::from(7)), ("seq", Value::from(0))] {
        let mut value = serde_json::to_value(stored_event()).expect("serialize record");
        value[field] = replacement;
        let line = serde_json::to_vec(&value).expect("serialize variant");
        assert_eq!(StoredEvent::decode_strict(&line), None, "{field}");
    }
    let duplicated = String::from_utf8(serde_json::to_vec(&stored_event()).unwrap())
        .unwrap()
        .replacen('{', "{\"seq\":1,", 1);
    assert_eq!(StoredEvent::decode_strict(duplicated.as_bytes()), None);
}

#[test]
fn tolerant_loader_accepts_origin_as_a_known_envelope_field() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    let mut creation = stored_event();
    creation.origin = Some(EventOrigin::new("engine:recovery").unwrap());
    fs::write(
        &path,
        format!("{}\n", serde_json::to_string(&creation).unwrap()),
    )
    .expect("write originated event");

    let log = EventLog::open(path, creation.session_id).expect("load originated event");
    assert_eq!(
        log.events()[0].origin.as_ref().map(EventOrigin::as_str),
        Some("engine:recovery")
    );
    assert!(log.diagnostics().is_empty());
}

#[test]
fn event_log_rejects_malformed_creation_identity_and_sequence() {
    let expected = SessionId(Uuid::from_u128(99));
    let malformed = [
        {
            let mut record = stored_event();
            record.seq = 2;
            record
        },
        {
            let mut record = stored_event();
            record.session_id = SessionId(Uuid::from_u128(100));
            record
        },
        {
            let mut record = stored_event();
            let EventPayload::SessionCreated {
                history_format: cookie_agent_protocol::HISTORY_FORMAT,
                creation_selection,
                ..
            } = &mut record.payload
            else {
                unreachable!()
            };
            creation_selection.agent =
                cookie_agent_protocol::AgentId::new("other").expect("agent id");
            record
        },
        {
            let mut record = stored_event();
            record.run_id = Some(cookie_agent_protocol::RunId(Uuid::from_u128(1)));
            record
        },
    ];

    for (index, record) in malformed.into_iter().enumerate() {
        let directory = tempdir().expect("temporary directory");
        let path = directory.path().join(format!("events-{index}.jsonl"));
        let mut bytes = serde_json::to_vec(&record).expect("serialize record");
        bytes.push(b'\n');
        fs::write(&path, bytes).expect("write event log");
        assert!(EventLog::open(path, expected).is_err());
    }
}

#[test]
fn event_log_best_effort_reader_applies_all_three_tiers() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    let creation = stored_event();
    let session = creation.session_id;
    let mut values = vec![serde_json::to_value(&creation).expect("creation")];

    let mut optional = serde_json::to_value(event(
        session,
        None,
        2,
        EventPayload::DelegateChildTerminated {
            status: cookie_agent_protocol::SessionStatus::Failed,
            reason: None,
        },
    ))
    .expect("optional event");
    optional["payload"]["reason"] = serde_json::json!(42);
    values.push(optional);

    let mut unknown_tag = serde_json::to_value(event(
        session,
        None,
        3,
        EventPayload::UserInputAdmitted {
            content: "future".into(),
            client_input_id: None,
        },
    ))
    .expect("unknown event");
    // An audit event from a newer build: skipped without a trace.
    unknown_tag["payload"]["type"] = serde_json::json!("future_event");
    unknown_tag["skippable"] = serde_json::json!(true);
    values.push(unknown_tag);

    let mut broken_required = serde_json::to_value(event(
        session,
        Some(RunId(Uuid::from_u128(400))),
        4,
        EventPayload::run_finished(cookie_agent_protocol::RunOutcome::Failed {
            error: SafeErrorMessage::new("failed").expect("safe error"),
            model_error: None,
            resolved_model: None,
        }),
    ))
    .expect("broken event");
    broken_required["payload"]["outcome"]["error"] = serde_json::json!(42);
    values.push(broken_required);

    let mut future_field = serde_json::to_value(event(
        session,
        None,
        5,
        EventPayload::UserInputAdmitted {
            content: "accepted".into(),
            client_input_id: None,
        },
    ))
    .expect("future field event");
    future_field["payload"]["future_optional"] = serde_json::json!(true);
    values.push(future_field);

    let mut unknown_envelope = serde_json::to_value(event(
        session,
        None,
        6,
        EventPayload::UserInputAdmitted {
            content: "skip envelope".into(),
            client_input_id: None,
        },
    ))
    .expect("unknown envelope");
    // A newer build's envelope member is ignored.
    unknown_envelope["future_envelope"] = serde_json::json!(true);
    values.push(unknown_envelope);

    let contents = values
        .into_iter()
        .map(|value| serde_json::to_string(&value).expect("event line"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(&path, contents).expect("write events");

    let log = EventLog::open(path, session).expect("best-effort open");
    assert_eq!(
        log.event_snapshot()
            .iter()
            .map(|event| event.seq)
            .collect::<Vec<_>>(),
        vec![1, 2, 5, 6],
        "diagnostics: {:?}",
        log.diagnostics()
    );
    assert!(log.diagnostics().iter().any(|diagnostic| {
        !diagnostic.skipped && diagnostic.seq == 2 && diagnostic.reason.contains("payload.reason")
    }));
    assert_eq!(
        log.diagnostics()
            .iter()
            .filter(|diagnostic| diagnostic.skipped)
            .map(|diagnostic| diagnostic.seq)
            .collect::<Vec<_>>(),
        vec![4]
    );
    let appended = log
        .append(
            None,
            EventOrigin::new("engine:test").unwrap(),
            EventPayload::UserInputAdmitted {
                content: "after skipped tail".into(),
                client_input_id: None,
            },
        )
        .expect("append after skipped tail");
    assert_eq!(appended.seq, 7);
    // Only a creation and a run's start name the build that wrote them.
    assert_eq!(appended.engine_version, None);
}

fn future_event(session: SessionId, seq: u64, tag: &str, skippable: bool) -> Value {
    let mut record = serde_json::json!({
        "engine_version": "9.0.0",
        "origin": "engine:future",
        "session_id": session,
        "run_id": null,
        "seq": seq,
        "timestamp": jiff::Timestamp::new(seq as i64, 0).unwrap(),
        "payload": {"type": tag, "detail": {"new": true}}
    });
    if skippable {
        record["skippable"] = Value::Bool(true);
    }
    record
}

fn log_around_future_event(skippable: bool) -> (tempfile::TempDir, std::path::PathBuf, SessionId) {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    let creation = stored_event();
    let session = creation.session_id;
    let later = event(
        session,
        None,
        3,
        EventPayload::UserInputAdmitted {
            content: "still readable".into(),
            client_input_id: None,
        },
    );
    write_event_values(
        &path,
        &[
            serde_json::to_value(creation).unwrap(),
            future_event(session, 2, "future_event", skippable),
            serde_json::to_value(later).unwrap(),
        ],
    );
    (directory, path, session)
}

#[test]
fn an_unknown_audit_event_is_skipped_without_a_trace() {
    let (_directory, path, session) = log_around_future_event(true);
    let log = EventLog::open(path, session).expect("open around an unknown audit event");
    assert_eq!(
        log.event_snapshot()
            .iter()
            .map(|event| event.seq)
            .collect::<Vec<_>>(),
        [1, 3]
    );
    assert!(log.diagnostics().is_empty(), "{:?}", log.diagnostics());
    assert_eq!(log.unknown_state_event(), None);
    let appended = log
        .append(
            None,
            EventOrigin::new("engine:test").expect("origin"),
            EventPayload::UserInputQueueVoided {},
        )
        .expect("an appendable log");
    assert_eq!(appended.seq, 4);
}

#[test]
fn an_unknown_state_event_leaves_the_log_render_only() {
    let (_directory, path, session) = log_around_future_event(false);
    let log = EventLog::open(path, session).expect("open around an unknown state event");
    assert_eq!(
        log.event_snapshot()
            .iter()
            .map(|event| event.seq)
            .collect::<Vec<_>>(),
        [1, 3]
    );
    assert_eq!(log.unknown_state_event(), Some("future_event"));
    assert!(log.diagnostics().iter().any(|diagnostic| {
        diagnostic.seq == 2 && diagnostic.skipped && diagnostic.reason.contains("`future_event`")
    }));
    for error in [
        log.append(
            None,
            EventOrigin::new("engine:test").expect("origin"),
            EventPayload::UserInputQueueVoided {},
        )
        .expect_err("a render-only log takes no append"),
        log.ensure_appendable().expect_err("render-only"),
    ] {
        assert!(
            matches!(
                &error,
                EventLogError::RequiresNewerEngine {
                    event: Some(event),
                    history_format: None,
                    ..
                } if event == "future_event"
            ),
            "{error:?}"
        );
    }
}

#[test]
fn the_history_format_of_a_log_decides_whether_it_opens() {
    for (format, expected) in [
        (None, "unsupported"),
        (Some(cookie_agent_protocol::HISTORY_FORMAT + 1), "newer"),
        (Some(0), "older"),
    ] {
        let directory = tempdir().expect("temporary directory");
        let path = directory.path().join("events.jsonl");
        let mut creation = serde_json::to_value(stored_event()).unwrap();
        match format {
            Some(format) => creation["payload"]["history_format"] = Value::from(format),
            None => {
                creation["payload"]
                    .as_object_mut()
                    .unwrap()
                    .remove("history_format");
            }
        }
        write_event_values(&path, &[creation]);
        let error = EventLog::open(path, stored_event().session_id)
            .expect_err("a log of another history format does not open");
        match expected {
            "unsupported" => assert!(
                matches!(&error, EventLogError::Corrupt { message, .. }
                    if message.contains("SessionCreated is unsupported")),
                "{error:?}"
            ),
            "newer" => assert!(
                matches!(
                    error,
                    EventLogError::RequiresNewerEngine {
                        event: None,
                        history_format: Some(format),
                        ..
                    } if format == cookie_agent_protocol::HISTORY_FORMAT + 1
                ),
                "{error:?}"
            ),
            // An older format converts, on disk only under its tree's
            // lock: an owned open of the file alone refuses it.
            _ => assert!(
                matches!(&error, EventLogError::Corrupt { message, .. }
                    if message.contains("converted when its session tree is taken")),
                "{error:?}"
            ),
        }
    }
}

#[test]
fn unrelated_skipped_event_does_not_permit_forged_usage_or_orphan_tool_termination() {
    let records = attribution_records();
    let session = records[0].session_id;
    let run = records[1].run_id.expect("run id");
    let next_seq = records.last().expect("records").seq + 1;
    let mut unknown = serde_json::to_value(event(
        session,
        Some(run),
        next_seq,
        EventPayload::UserInputApplied { user_input_seq: 1 },
    ))
    .expect("unknown event envelope");
    unknown["payload"]["type"] = serde_json::json!("future_unrelated_event");

    let forged_usage = event(
        session,
        Some(run),
        next_seq + 1,
        EventPayload::ModelUsageRecorded {
            cache_ttl: None,
            model_turn_seq: 999,
            agent_id: cookie_agent_protocol::AgentId::new("test").expect("agent id"),
            resolved_model: wire_resolved(&fallback_binding("fallback-zero")),
            usage: Usage::default(),
            estimated_cost_pico_usd: None,
        },
    );
    let directory = tempdir().expect("temporary directory");
    let usage_path = directory.path().join("forged-usage.jsonl");
    let mut lines = records
        .iter()
        .map(|record| serde_json::to_string(record).expect("record"))
        .collect::<Vec<_>>();
    lines.push(serde_json::to_string(&unknown).expect("unknown"));
    lines.push(serde_json::to_string(&forged_usage).expect("usage"));
    fs::write(&usage_path, lines.join("\n") + "\n").expect("write usage log");
    assert_quarantines(usage_path, session);

    let orphan_path = directory.path().join("orphan-tool.jsonl");
    lines.pop();
    lines.push(
        serde_json::to_string(&event(
            session,
            Some(run),
            next_seq + 1,
            orphan_termination(ToolCallId(Uuid::from_u128(700))),
        ))
        .expect("termination"),
    );
    fs::write(&orphan_path, lines.join("\n") + "\n").expect("write orphan log");
    assert_quarantines(orphan_path, session);
}

#[test]
fn append_after_skipped_tool_start_still_requires_an_observed_start() {
    let creation = stored_event();
    let session = creation.session_id;
    let run = RunId(Uuid::from_u128(701));
    let tool_call_id = ToolCallId(Uuid::from_u128(702));
    let skipped_start = serde_json::json!({
        "session_id": session,
        "run_id": run,
        "seq": 2,
        "timestamp": "1970-01-01T00:00:02Z",
        "payload": {
            "type": "tool_call_started",
            "tool_call_id": tool_call_id,
            "owner": 42,
            "presentation": 42,
            "operation_fingerprint": 42
        }
    });
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("skipped-start.jsonl");
    fs::write(
        &path,
        format!(
            "{}\n{}\n",
            serde_json::to_string(&creation).expect("creation"),
            serde_json::to_string(&skipped_start).expect("skipped start")
        ),
    )
    .expect("write skipped start log");
    let log = EventLog::open(path, session).expect("open skipped start log");
    assert!(
        log.append(
            Some(run),
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            orphan_termination(tool_call_id)
        )
        .is_err()
    );
    assert_eq!(log.event_snapshot().len(), 1);
}

#[test]
fn large_sequence_gap_uses_one_bounded_diagnostic() {
    let creation = stored_event();
    let session = creation.session_id;
    let distant_seq = 1_000_000_000;
    let distant = event(
        session,
        None,
        distant_seq,
        EventPayload::DelegateChildTerminated {
            status: cookie_agent_protocol::SessionStatus::Failed,
            reason: None,
        },
    );
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("large-gap.jsonl");
    fs::write(
        &path,
        format!(
            "{}\n{}\n",
            serde_json::to_string(&creation).expect("creation"),
            serde_json::to_string(&distant).expect("distant event")
        ),
    )
    .expect("write large gap log");
    let log = EventLog::open(path, session).expect("open large gap");
    assert_eq!(log.diagnostics().len(), 1);
    assert_eq!(log.diagnostics()[0].seq, 2);
    assert!(log.diagnostics()[0].reason.contains("2..=999999999"));
    assert_eq!(log.physical_tip_seq(), distant_seq);
}

#[test]
fn internal_usage_names_the_agent_its_run_froze_for_the_kind() {
    let mut base = attribution_records();
    let session = base[0].session_id;
    let run = base[1].run_id.expect("run id");
    let EventPayload::RunStarted {
        agent,
        internal_agents,
        ..
    } = &mut base[1].payload
    else {
        unreachable!("the second record starts a run")
    };
    *internal_agents = [
        (InternalAgentKind::Approval, "reviewer"),
        (InternalAgentKind::ContextCompaction, "condenser"),
        (InternalAgentKind::SessionTitle, "namer"),
    ]
    .into_iter()
    .map(
        |(kind, id)| cookie_agent_protocol::FrozenInternalAgentDefinition {
            kind,
            agent: AgentId::new(id).expect("agent id"),
            description: format!("The {id}"),
            document_source: agent
                .as_deref_mut()
                .expect("a format-8 snapshot")
                .document_source,
            document_fingerprint: agent
                .as_deref_mut()
                .expect("a format-8 snapshot")
                .document_fingerprint
                .clone(),
            composed_prompt: format!("You are the {id}.\n"),
            prompt_fingerprint: agent
                .as_deref_mut()
                .expect("a format-8 snapshot")
                .prompt_fingerprint
                .clone(),
            enabled: true,
            max_output_tokens: 0,
            timeout_ms: 0,
            fallbacks: vec![
                cookie_agent_protocol::FrozenInternalAgentFallback::ParentModel { variant: None },
            ],
        },
    )
    .collect();
    let invocation_id = InternalAgentInvocationId(Uuid::from_u128(900));
    let internal_run_id = InternalAgentRunId(Uuid::from_u128(901));
    let resolved_model = wire_resolved(&fallback_binding("fallback-zero"));
    let started = event(
        session,
        Some(run),
        3,
        EventPayload::InternalAgentStarted {
            invocation_id,
            internal_run_id,
            kind: InternalAgentKind::Approval,
            backend: InternalAgentBackend::Model {
                resolved_model: resolved_model.clone(),
            },
            call: SafeInternalAgentCall {
                name: SafeCode::new("internal").expect("safe code"),
                input_summary: SafeDisplayText::new("input").expect("safe display"),
                input_digest: Sha256Digest::of_bytes(b"input"),
            },
        },
    );
    let usage = |agent: &str| {
        event(
            session,
            Some(run),
            4,
            EventPayload::InternalAgentUsageRecorded {
                internal_run_id,
                kind: InternalAgentKind::Approval,
                agent_id: AgentId::new(agent).expect("agent id"),
                resolved_model: resolved_model.clone(),
                usage: Usage::default(),
                estimated_cost_pico_usd: None,
            },
        )
    };
    let records = |agent: &str| {
        vec![
            base[0].clone(),
            base[1].clone(),
            started.clone(),
            usage(agent),
        ]
    };
    // The frozen definition decides, not this build's built-in agent IDs.
    assert_log_open(&records("reviewer"), true, "the frozen approval agent");
    assert_log_open(
        &records("approval"),
        false,
        "another agent than the frozen one",
    );
}

#[test]
fn repeated_skipped_internal_fallbacks_refresh_phase_taint_and_no_skip_stays_strict() {
    let base = attribution_records();
    let session = base[0].session_id;
    let run = base[1].run_id.expect("run id");
    let invocation_id = InternalAgentInvocationId(Uuid::from_u128(800));
    let internal_run_id = InternalAgentRunId(Uuid::from_u128(801));
    let kind = InternalAgentKind::Approval;
    let from_model = wire_resolved(&fallback_binding("fallback-zero"));
    let to_model = wire_resolved(&fallback_binding("fallback-one"));
    let final_model = wire_resolved(&fallback_binding("fallback-two"));
    let started = event(
        session,
        Some(run),
        3,
        EventPayload::InternalAgentStarted {
            invocation_id,
            internal_run_id,
            kind,
            backend: InternalAgentBackend::Model {
                resolved_model: from_model.clone(),
            },
            call: SafeInternalAgentCall {
                name: SafeCode::new("internal").expect("safe code"),
                input_summary: SafeDisplayText::new("input").expect("safe display"),
                input_digest: Sha256Digest::of_bytes(b"input"),
            },
        },
    );
    let fallback = event(
        session,
        Some(run),
        4,
        EventPayload::InternalAgentFallback {
            invocation_id,
            internal_run_id,
            kind,
            from: InternalAgentBackend::Model {
                resolved_model: from_model,
            },
            to: InternalAgentBackend::Model {
                resolved_model: to_model.clone(),
            },
            failure: InternalAgentFailure {
                code: SafeCode::new("fallback").expect("safe code"),
                message: SafeErrorMessage::new("fallback").expect("safe error"),
                retryable: true,
                model_error: None,
            },
            attempts: 1,
        },
    );
    let usage = |resolved_model| EventPayload::InternalAgentUsageRecorded {
        internal_run_id,
        kind,
        agent_id: AgentId::new(cookie_agent_config::BUILT_IN_APPROVAL_AGENT_ID).expect("agent id"),
        resolved_model,
        usage: Usage::default(),
        estimated_cost_pico_usd: None,
    };
    let second_fallback = event(
        session,
        Some(run),
        6,
        EventPayload::InternalAgentFallback {
            invocation_id,
            internal_run_id,
            kind,
            from: InternalAgentBackend::Model {
                resolved_model: to_model.clone(),
            },
            to: InternalAgentBackend::Model {
                resolved_model: final_model.clone(),
            },
            failure: InternalAgentFailure {
                code: SafeCode::new("fallback").expect("safe code"),
                message: SafeErrorMessage::new("second fallback").expect("safe error"),
                retryable: true,
                model_error: None,
            },
            attempts: 2,
        },
    );
    let mut malformed_fallback = serde_json::to_value(&fallback).expect("fallback");
    malformed_fallback["payload"]["attempts"] = serde_json::json!(0);
    let mut second_malformed_fallback =
        serde_json::to_value(second_fallback).expect("second fallback");
    second_malformed_fallback["payload"]["attempts"] = serde_json::json!(0);
    let accepted = [
        serde_json::to_value(&base[0]).expect("creation"),
        serde_json::to_value(&base[1]).expect("run"),
        serde_json::to_value(&started).expect("internal start"),
        malformed_fallback,
        serde_json::to_value(event(session, Some(run), 5, usage(to_model.clone())))
            .expect("first re-anchor"),
        second_malformed_fallback,
        serde_json::to_value(event(session, Some(run), 7, usage(final_model)))
            .expect("second dependent usage"),
    ];
    let directory = tempdir().expect("temporary directory");
    let accepted_path = directory.path().join("internal-phase-tainted.jsonl");
    write_event_values(&accepted_path, &accepted);
    let log = EventLog::open(accepted_path, session).expect("phase-tainted usage loads");
    assert_eq!(
        log.event_snapshot()
            .iter()
            .map(|event| event.seq)
            .collect::<Vec<_>>(),
        vec![1, 2, 3, 5, 7]
    );

    let forged = [
        serde_json::to_value(&base[0]).expect("creation"),
        serde_json::to_value(&base[1]).expect("run"),
        serde_json::to_value(&started).expect("internal start"),
        serde_json::to_value(event(session, Some(run), 4, usage(to_model))).expect("forged usage"),
    ];
    let forged_path = directory.path().join("internal-phase-forged.jsonl");
    write_event_values(&forged_path, &forged);
    assert_quarantines(forged_path, session);
}

#[test]
fn internal_phase_taint_history_rejects_the_sixty_fifth_transition() {
    let base = attribution_records();
    let session = base[0].session_id;
    let run = base[1].run_id.expect("run id");
    let invocation_id = InternalAgentInvocationId(Uuid::from_u128(805));
    let internal_run_id = InternalAgentRunId(Uuid::from_u128(806));
    let kind = InternalAgentKind::Approval;
    let from_model = wire_resolved(&fallback_binding("fallback-zero"));
    let to_model = wire_resolved(&fallback_binding("fallback-one"));
    let started = event(
        session,
        Some(run),
        3,
        EventPayload::InternalAgentStarted {
            invocation_id,
            internal_run_id,
            kind,
            backend: InternalAgentBackend::Model {
                resolved_model: from_model.clone(),
            },
            call: SafeInternalAgentCall {
                name: SafeCode::new("internal").expect("safe code"),
                input_summary: SafeDisplayText::new("input").expect("safe display"),
                input_digest: Sha256Digest::of_bytes(b"input"),
            },
        },
    );
    let mut values = vec![
        serde_json::to_value(&base[0]).expect("creation"),
        serde_json::to_value(&base[1]).expect("run"),
        serde_json::to_value(started).expect("internal start"),
    ];
    for offset in 0..=64_u64 {
        let mut fallback = serde_json::to_value(event(
            session,
            Some(run),
            4 + offset,
            EventPayload::InternalAgentFallback {
                invocation_id,
                internal_run_id,
                kind,
                from: InternalAgentBackend::Model {
                    resolved_model: from_model.clone(),
                },
                to: InternalAgentBackend::Model {
                    resolved_model: to_model.clone(),
                },
                failure: InternalAgentFailure {
                    code: SafeCode::new("fallback").expect("safe code"),
                    message: SafeErrorMessage::new("fallback").expect("safe error"),
                    retryable: true,
                    model_error: None,
                },
                attempts: 1,
            },
        ))
        .expect("fallback");
        fallback["payload"]["attempts"] = serde_json::json!(0);
        values.push(fallback);
    }
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("internal-phase-limit.jsonl");
    write_event_values(&path, &values);
    let error = EventLog::open(path, session)
        .expect_err("sixty-fifth phase taint must be rejected")
        .to_string();
    assert!(error.contains("64-transition per-run limit"));
}

#[test]
fn skipped_tool_termination_taints_terminal_state_but_no_skip_rejects_elision() {
    let base = attribution_records();
    let session = base[0].session_id;
    let run = base[1].run_id.expect("run id");
    let binding = fallback_binding("fallback-zero");
    let resolved_model = wire_resolved(&binding);
    let attempt_id = AttemptId(Uuid::from_u128(810));
    let tool_call_id = ToolCallId(Uuid::from_u128(811));
    let owner = AssistantToolCallRef {
        model_turn_seq: 1,
        content_index: 0,
        model_call_id: ModelCallId::new("observed-tool").expect("model call id"),
        provider_item_id: None,
    };
    let attempt = event(
        session,
        Some(run),
        3,
        EventPayload::ModelAttemptStarted {
            attempt_id,
            attempt_ordinal: 1,
            fallback_index: 0,
            retry_ordinal: 0,
            resolved_model: resolved_model.clone(),
            prompt_fingerprint: match &base[1].payload {
                EventPayload::RunStarted { agent, .. } => agent
                    .as_deref()
                    .expect("a format-8 snapshot")
                    .prompt_fingerprint
                    .clone(),
                _ => unreachable!(),
            },
        },
    );
    let turn = event(
        session,
        Some(run),
        4,
        EventPayload::ModelTurnCommitted {
            attempt_id,
            model_turn_seq: 1,
            resolved_model,
            input_through_seq: 1,
            turn: PersistedModelTurn {
                content: vec![PersistedAssistantPart::ToolCall {
                    id: owner.model_call_id.clone(),
                    provider_item_id: None,
                    name: SafeCode::new("read").expect("tool name"),
                    input: serde_json::json!({}),
                    raw_input: None,
                    metadata: None,
                }],
                provider_options: BTreeMap::new(),
                finish_reason: ModelFinishReason::ToolCalls,
                usage: Usage::default(),
                response_metadata: BTreeMap::new(),
                provider_metadata: BTreeMap::new(),
                native_replay: None,
            },
            warnings: Vec::new(),
            prefix_fingerprint: None,
        },
    );
    let start = event(
        session,
        Some(run),
        5,
        EventPayload::ToolCallStarted {
            start: ToolCallStart {
                background: false,
                output: Default::default(),
                tool_call_id,
                owner: owner.clone(),
                presentation: crate::test_support::base_presentation(PreparedPresentation::new(
                    SafeDisplayText::new("Read").expect("title"),
                    None,
                )),
                operation_fingerprint: serde_json::from_value(serde_json::json!({
                    "digest": Sha256Digest::of_bytes(b"operation")
                }))
                .expect("operation fingerprint"),
            },
        },
    );
    let termination = event(
        session,
        Some(run),
        6,
        EventPayload::ToolCallTerminated {
            termination: ToolCallTermination {
                tool_call_id,
                owner: owner.clone(),
                outcome: ToolTerminationOutcome::Failed,
                result: None,
                error: Some(SafeToolError {
                    code: SafeCode::new("failed").expect("safe code"),
                    message: SafeErrorMessage::new("failed").expect("safe error"),
                }),
                presentation: None,
            },
        },
    );
    let mut malformed_termination = serde_json::to_value(termination).expect("termination");
    malformed_termination["payload"]["error"] = serde_json::json!(42);
    let elision = EventPayload::ToolOutputElided {
        tool_call_id,
        original_bytes: 10,
        retained: ArtifactReference {
            uri: "artifact://retained".into(),
        },
    };
    let accepted = [
        serde_json::to_value(&base[0]).expect("creation"),
        serde_json::to_value(&base[1]).expect("run"),
        serde_json::to_value(&attempt).expect("attempt"),
        serde_json::to_value(&turn).expect("turn"),
        serde_json::to_value(&start).expect("start"),
        malformed_termination,
        serde_json::to_value(event(session, Some(run), 7, elision.clone())).expect("elision"),
    ];
    let directory = tempdir().expect("temporary directory");
    let accepted_path = directory.path().join("tool-terminal-tainted.jsonl");
    write_event_values(&accepted_path, &accepted);
    let log = EventLog::open(accepted_path, session).expect("terminal-tainted elision loads");
    assert_eq!(log.event_snapshot().last().expect("elision").seq, 7);

    let forged = [
        serde_json::to_value(&base[0]).expect("creation"),
        serde_json::to_value(&base[1]).expect("run"),
        serde_json::to_value(attempt).expect("attempt"),
        serde_json::to_value(turn).expect("turn"),
        serde_json::to_value(start).expect("start"),
        serde_json::to_value(event(session, Some(run), 6, elision)).expect("forged elision"),
    ];
    let forged_path = directory.path().join("tool-terminal-forged.jsonl");
    write_event_values(&forged_path, &forged);
    assert_quarantines(forged_path, session);
}

#[test]
fn unreadable_session_created_fails_with_a_clear_diagnostic() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    fs::write(&path, b"{not-json}\n").expect("write corrupt creation");
    let error = EventLog::open(path, SessionId(Uuid::from_u128(99)))
        .expect_err("corrupt creation must fail")
        .to_string();
    assert!(error.contains("SessionCreated line is unreadable"));
}

#[test]
fn gaps_are_diagnosed_and_projection_remains_coherent() {
    let records = attribution_records();
    let session = records[0].session_id;
    let removed = records
        .iter()
        .filter(|event| event.seq % 3 == 0)
        .map(|event| event.seq)
        .collect::<Vec<_>>();
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    let bytes = records
        .iter()
        .filter(|event| event.seq % 3 != 0)
        .flat_map(|event| {
            let mut line = serde_json::to_vec(event).expect("serialize event");
            line.push(b'\n');
            line
        })
        .collect::<Vec<_>>();
    fs::write(&path, bytes).expect("write gapped log");

    let log = EventLog::open(path, session).expect("open gapped log");
    assert_eq!(
        log.diagnostics()
            .iter()
            .filter(|diagnostic| diagnostic.skipped)
            .map(|diagnostic| diagnostic.seq)
            .collect::<Vec<_>>(),
        removed
    );
    let projected = crate::session::projection(log).expect("project gapped log");
    assert_eq!(projected.meta.session_id, session);
    assert_eq!(projected.meta.skipped_events.len(), removed.len());
}

/// Older engines stored every streamed delta and progress chunk. Such a log
/// still opens: those records are dropped without a diagnostic or a
/// validation taint, their sequences keep ordering the log, and appends
/// continue after the physical tip.
#[test]
fn stored_stream_output_is_skipped_with_a_diagnostic() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    let records = attribution_records();
    let session_id = records[0].session_id;
    let run_id = records[1].run_id.expect("run id");
    let attempt_id = AttemptId(Uuid::from_u128(77));
    let last = records.last().expect("last record").seq;
    let timestamp = records.last().expect("last record").timestamp;
    let mut lines = records
        .iter()
        .map(|record| serde_json::to_string(record).expect("serialize event"))
        .collect::<Vec<_>>();
    lines.push(
        serde_json::json!({
            "session_id": session_id,
            "run_id": run_id,
            "seq": last + 1,
            "timestamp": timestamp,
            "payload": {"type": "text_delta", "attempt_id": attempt_id, "text": "partial"},
        })
        .to_string(),
    );
    fs::write(&path, lines.join("\n") + "\n").expect("write log");

    let log = EventLog::open_read_only(path, session_id).expect("open read-only");
    assert_eq!(
        log.event_snapshot()
            .iter()
            .map(|event| event.as_ref().clone())
            .collect::<Vec<_>>(),
        records
    );
    assert!(
        log.diagnostics()
            .iter()
            .any(|diagnostic| diagnostic.seq == last + 1 && diagnostic.skipped),
        "{:?}",
        log.diagnostics()
    );
}

#[test]
fn current_delegation_event_fixture_is_stable_and_readable() {
    let records = current_delegation_records();
    let bytes = records
        .iter()
        .flat_map(|event| {
            let mut line = serde_json::to_vec(event).expect("serialize event");
            line.push(b'\n');
            line
        })
        .collect::<Vec<_>>();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/events-current-delegation.jsonl");
    if std::env::var_os("COOKIE_UPDATE_EVENT_FIXTURE").is_some() {
        fs::write(&fixture, &bytes).expect("update current delegation fixture");
    }
    assert_eq!(
        fs::read(&fixture).expect("current delegation fixture"),
        bytes
    );
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    fs::copy(fixture, &path).expect("copy current fixture");
    let log = EventLog::open(path, records[0].session_id).expect("open current fixture");
    assert!(log.diagnostics().is_empty());
    assert_eq!(log.events().len(), records.len());
}

#[test]
fn event_log_rejects_cross_run_approval_lifecycle() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    let creation = stored_event();
    let session = creation.session_id;
    let run_one = RunId(Uuid::from_u128(1));
    let run_two = RunId(Uuid::from_u128(2));
    let run_started = |seq, run_id| {
        let agent = agent_snapshot("test", AgentMode::Primary);
        event(
            session,
            Some(run_id),
            seq,
            EventPayload::RunStarted {
                client_run_id: ClientRunId::new(format!("run-{seq}")).expect("client run id"),
                selection: run_selection("test"),
                revisions: Some(revisions(crate::test_support::manifest_of(
                    &agent.fallback_chain[0],
                ))),
                internal_agents: crate::test_support::internal_agent_definitions(),
                agent: Some(Box::new(agent)),
                input_through_seq: 1,
            },
        )
    };
    let binding =
        cookie_agent_protocol::PreparedResourceDigest::from_canonical_binding_bytes(b"binding");
    let resource = cookie_agent_protocol::PreparedApprovalResource {
        capability: PermissionAction::BASH,
        canonical: cookie_agent_protocol::PreparedResourceIdentity::new("command:test")
            .expect("identity"),
        binding_digest: binding.clone(),
        binding_lifetime: cookie_agent_protocol::PreparedBindingLifetime::RestartStable,
        boundary: cookie_agent_protocol::ApprovalBoundary::Exact,
        source: cookie_agent_protocol::ApprovalResourceSource::PrimaryOperation,
    };
    let operation = cookie_agent_protocol::PreparedOperationIdentity::new(
        cookie_agent_protocol::Sha256Digest::of_bytes(b"args"),
        vec![cookie_agent_protocol::ApprovalCapability {
            action: PermissionAction::BASH,
            operation: cookie_agent_protocol::PreparedCapabilityOperation::new("bash:execute")
                .expect("operation"),
        }],
        vec![resource],
        cookie_agent_protocol::Sha256Digest::of_bytes(b"context"),
    )
    .expect("prepared operation");
    let request = cookie_agent_protocol::ApprovalRequest::new(
        cookie_agent_protocol::ApprovalId::new_v7(),
        1,
        cookie_agent_protocol::ToolCallId::new_v7(),
        ApprovalTrigger::PermissionPolicy,
        operation,
        vec![cookie_agent_protocol::ApprovalEvaluation {
            resource_digest: binding,
            effect: PermissionEffect::Ask,
            trace: cookie_agent_protocol::DecisionTrace {
                action: PermissionAction::BASH,
                normalized_resource: "command:test".into(),
                candidates: Vec::new(),
                effect: PermissionEffect::Ask,
                precedence_reason: "test".into(),
            },
        }],
        cookie_agent_protocol::ApprovalConstraints {
            suggested_session_rules: Vec::new(),
            allow_once: true,
            allow_tree_grant: true,
            cancellable: true,
            expires_at: None,
        },
    )
    .expect("approval request");
    let approval_id = request.approval_id();
    let records = [
        creation,
        run_started(2, run_one),
        run_started(3, run_two),
        event(
            session,
            Some(run_one),
            4,
            EventPayload::ApprovalRequested { request },
        ),
        event(
            session,
            Some(run_two),
            5,
            EventPayload::approval_step(
                approval_id,
                cookie_agent_protocol::ApprovalStep::Escalated {
                    reason_code: ApprovalReasonCode::Escalated,
                    expires_at: None,
                },
            ),
        ),
    ];
    let bytes = records
        .iter()
        .flat_map(|record| {
            let mut line = serde_json::to_vec(record).expect("serialize record");
            line.push(b'\n');
            line
        })
        .collect::<Vec<_>>();
    fs::write(&path, bytes).expect("write event log");
    assert_quarantines(path, session);
}

#[test]
fn event_log_accepts_valid_multi_fallback_retry_attribution() {
    assert_log_open(&attribution_records(), true, "valid fallback attribution");
}

#[test]
fn event_log_accepts_abandoned_attempt_after_its_committed_partial_turn() {
    let base = attribution_records();
    let session = base[0].session_id;
    let run = base[1].run_id.expect("run id");
    let resolved_model = wire_resolved(&fallback_binding("fallback-zero"));
    let attempt_id = AttemptId(Uuid::from_u128(900));
    let prompt_fingerprint = match &base[1].payload {
        EventPayload::RunStarted { agent, .. } => agent
            .as_deref()
            .expect("a format-8 snapshot")
            .prompt_fingerprint
            .clone(),
        _ => unreachable!(),
    };
    let mut records = vec![base[0].clone(), base[1].clone()];
    push_run_event(
        &mut records,
        session,
        run,
        EventPayload::ModelAttemptStarted {
            attempt_id,
            attempt_ordinal: 1,
            fallback_index: 0,
            retry_ordinal: 0,
            resolved_model: resolved_model.clone(),
            prompt_fingerprint,
        },
    );
    // An interrupted attempt commits its partial turn — which closes the
    // attempt — and only then records the abandonment.
    push_run_event(
        &mut records,
        session,
        run,
        EventPayload::ModelTurnCommitted {
            attempt_id,
            model_turn_seq: 1,
            resolved_model,
            input_through_seq: 1,
            turn: PersistedModelTurn {
                content: vec![PersistedAssistantPart::Text {
                    text: "partial answer".into(),
                    metadata: None,
                }],
                provider_options: BTreeMap::new(),
                finish_reason: ModelFinishReason::Aborted,
                usage: Usage::default(),
                response_metadata: BTreeMap::new(),
                provider_metadata: BTreeMap::new(),
                native_replay: None,
            },
            warnings: Vec::new(),
            prefix_fingerprint: None,
        },
    );
    push_run_event(
        &mut records,
        session,
        run,
        EventPayload::AttemptAbandoned {
            attempt_id,
            model_error: None,
        },
    );
    assert_log_open(&records, true, "committed partial turned abandoned");

    // The relaxation is not an amnesty: a second terminal abandonment of the
    // same attempt stays corrupt.
    let mut repeated = records.clone();
    push_run_event(
        &mut repeated,
        session,
        run,
        EventPayload::AttemptAbandoned {
            attempt_id,
            model_error: None,
        },
    );
    assert_log_open(&repeated, false, "second abandonment after a commit");
}

#[test]
fn event_log_rejects_forged_attempt_attribution() {
    let records = attribution_records();
    let suffix = match &records[1].payload {
        EventPayload::RunStarted { agent, .. } => agent
            .as_deref()
            .expect("a format-8 snapshot")
            .selected_suffix()
            .iter()
            .map(|binding| binding.resolved.clone())
            .collect::<Vec<_>>(),
        _ => unreachable!(),
    };

    let mut forged = records.clone();
    let EventPayload::ModelAttemptStarted { fallback_index, .. } = &mut forged[2].payload else {
        unreachable!()
    };
    *fallback_index = 1;
    assert_log_open(&forged, false, "wrong fallback index");

    let mut forged = records.clone();
    let EventPayload::ModelAttemptStarted { resolved_model, .. } = &mut forged[2].payload else {
        unreachable!()
    };
    *resolved_model = suffix[1].clone();
    assert_log_open(&forged, false, "wrong frozen model");

    let mut forged = records.clone();
    let EventPayload::ModelAttemptStarted { resolved_model, .. } = &mut forged[2].payload else {
        unreachable!()
    };
    resolved_model.selection.variant = Some(VariantId::new("fast").expect("variant id"));
    assert_log_open(&forged, false, "wrong frozen variant");

    let mut forged = records.clone();
    let EventPayload::ModelAttemptStarted { resolved_model, .. } = &mut forged[2].payload else {
        unreachable!()
    };
    let model = "forged/fallback-zero"
        .parse::<ModelKey>()
        .expect("forged model key");
    resolved_model.selection.model = model.clone();
    resolved_model.provider_id = model.provider_id();
    resolved_model.model_id = model.model_id();
    assert_log_open(&forged, false, "wrong frozen provider");

    let mut forged = records.clone();
    let EventPayload::ModelAttemptStarted {
        prompt_fingerprint, ..
    } = &mut forged[2].payload
    else {
        unreachable!()
    };
    *prompt_fingerprint = Sha256Digest::of_bytes(b"forged prompt");
    assert_log_open(&forged, false, "wrong prompt fingerprint");

    let mut forged = records.clone();
    let EventPayload::ModelAttemptStarted {
        attempt_ordinal, ..
    } = &mut forged[2].payload
    else {
        unreachable!()
    };
    *attempt_ordinal = 2;
    assert_log_open(&forged, false, "noncontiguous attempt ordinal");

    let mut forged = records.clone();
    let EventPayload::ModelAttemptStarted { retry_ordinal, .. } = &mut forged[4].payload else {
        unreachable!()
    };
    *retry_ordinal = 0;
    assert_log_open(&forged, false, "noncontiguous retry ordinal");
}

#[test]
fn event_log_rejects_inconsistent_fallback_transitions() {
    let records = attribution_records();
    let suffix = match &records[1].payload {
        EventPayload::RunStarted { agent, .. } => agent
            .as_deref()
            .expect("a format-8 snapshot")
            .selected_suffix()
            .iter()
            .map(|binding| binding.resolved.clone())
            .collect::<Vec<_>>(),
        _ => unreachable!(),
    };

    let mut forged = records.clone();
    let EventPayload::ModelFallback {
        to,
        to_fallback_index,
        ..
    } = &mut forged[6].payload
    else {
        unreachable!()
    };
    *to = suffix[2].clone();
    *to_fallback_index = 2;
    assert_log_open(&forged, false, "skipped fallback entry");

    let mut forged = records.clone();
    let EventPayload::ModelFallback { to, .. } = &mut forged[6].payload else {
        unreachable!()
    };
    *to = suffix[2].clone();
    assert_log_open(&forged, false, "fallback target model mismatch");

    let mut forged = records.clone();
    let EventPayload::ModelFallback {
        attempts_on_from, ..
    } = &mut forged[6].payload
    else {
        unreachable!()
    };
    *attempts_on_from = 1;
    assert_log_open(&forged, false, "fallback attempt count mismatch");

    let mut forged = records[..3].to_vec();
    forged.push(event(
        forged[0].session_id,
        forged[1].run_id,
        4,
        EventPayload::ModelFallback {
            from: suffix[0].clone(),
            to: suffix[1].clone(),
            from_fallback_index: 0,
            to_fallback_index: 1,
            attempts_on_from: 1,
            error: fallback_error(),
        },
    ));
    assert_log_open(&forged, false, "fallback before attempt terminal");
}

#[tokio::test]
async fn output_snapshot_handoff_has_no_duplicate_bytes() {
    let hub = OutputHub::new(ToolCallId(Uuid::from_u128(1)), 64);
    hub.emit(OutputStream::Stdout, b"one");
    let (snapshot, mut live) = hub.subscribe(OutputStream::Stdout, 4);
    hub.emit(OutputStream::Stdout, b"two");
    assert_eq!(snapshot.end_offset, 3);
    match live.recv().await.expect("live output") {
        OutputMessage::Delta(delta) => assert_eq!(delta.byte_offset, 3),
        OutputMessage::Gap(_) => panic!("unexpected gap"),
    }
}

#[tokio::test]
async fn finalized_output_subscription_is_closed_after_its_snapshot() {
    let hub = OutputHub::new(ToolCallId(Uuid::from_u128(2)), 64);
    hub.emit(OutputStream::Stdout, b"done");
    hub.finalize();
    let (snapshot, mut live) = hub.subscribe(OutputStream::Stdout, 4);
    assert_eq!(snapshot.end_offset, 4);
    assert!(live.recv().await.is_none());
}

#[tokio::test]
async fn live_output_subscription_closes_at_finalize() {
    let hub = OutputHub::new(ToolCallId(Uuid::from_u128(3)), 64);
    let (_, mut live) = hub.subscribe(OutputStream::Stdout, 4);
    hub.finalize();
    assert!(live.recv().await.is_none());
}

#[tokio::test]
async fn evicted_snapshot_queues_an_explicit_gap_marker() {
    let hub = OutputHub::new(ToolCallId(Uuid::from_u128(4)), 3);
    hub.emit(OutputStream::Stdout, b"one");
    hub.emit(OutputStream::Stdout, b"two");
    let (snapshot, mut live) = hub.subscribe(OutputStream::Stdout, 2);
    assert_eq!(snapshot.start_offset, 3);
    match live.recv().await.expect("snapshot gap") {
        OutputMessage::Gap(gap) => assert_eq!(gap.next_offset, 3),
        OutputMessage::Delta(_) => panic!("expected gap"),
    }
}

#[tokio::test]
async fn finalized_evicted_snapshot_queues_gap_before_closing() {
    let hub = OutputHub::new(ToolCallId(Uuid::from_u128(6)), 3);
    hub.emit(OutputStream::Stdout, b"one");
    hub.emit(OutputStream::Stdout, b"two");
    hub.finalize();
    let (snapshot, mut live) = hub.subscribe(OutputStream::Stdout, 2);

    assert_eq!(snapshot.start_offset, 3);
    match live.recv().await.expect("eviction gap") {
        OutputMessage::Gap(gap) => assert_eq!(gap.next_offset, 3),
        OutputMessage::Delta(_) => panic!("expected gap before the finalized receiver closes"),
    }
    assert!(live.recv().await.is_none());
}

#[tokio::test]
async fn lagging_live_subscriber_receives_a_gap_before_later_delta() {
    let hub = OutputHub::new(ToolCallId(Uuid::from_u128(7)), 64);
    let (_, mut live) = hub.subscribe(OutputStream::Stdout, 2);
    hub.emit(OutputStream::Stdout, b"one");
    hub.emit(OutputStream::Stdout, b"two");
    hub.emit(OutputStream::Stdout, b"three");
    assert!(matches!(live.recv().await, Some(OutputMessage::Delta(_))));
    hub.emit(OutputStream::Stdout, b"four");
    assert!(matches!(live.recv().await, Some(OutputMessage::Delta(_))));
    match live.recv().await.expect("lagging gap") {
        OutputMessage::Gap(gap) => assert_eq!(gap.next_offset, 11),
        OutputMessage::Delta(_) => panic!("expected gap before resumed output"),
    }
    hub.emit(OutputStream::Stdout, b"five");
    match live.recv().await.expect("second lagging gap") {
        OutputMessage::Gap(gap) => assert_eq!(gap.next_offset, 15),
        OutputMessage::Delta(_) => panic!("expected retained loss boundary"),
    }
    match live.recv().await.expect("resumed output") {
        OutputMessage::Delta(delta) => assert_eq!(delta.byte_offset, 15),
        OutputMessage::Gap(_) => panic!("unexpected second gap"),
    }
}

#[test]
fn unwatched_output_keeps_only_its_retention_per_stream() {
    let hub = OutputHub::new(ToolCallId(Uuid::from_u128(8)), 5);
    for chunk in [&b"one"[..], b"two", b"three"] {
        hub.emit(OutputStream::Stdout, chunk);
    }
    hub.emit(OutputStream::Stderr, b"err");
    // stdout keeps "three" (5 bytes), stderr "err".
    assert_eq!(hub.retained_bytes(), 8);
    let (snapshot, _live) = hub.subscribe(OutputStream::Stdout, 4);
    assert_eq!((snapshot.start_offset, snapshot.end_offset), (6, 11));
    assert_eq!(snapshot.chunks.len(), 1);
    assert_eq!(snapshot.chunks[0].byte_offset, 6);
}

#[test]
fn concurrent_finalizers_have_one_retention_winner() {
    let hubs: Vec<_> = (0..512)
        .map(|_| OutputHub::new(ToolCallId::new_v7(), 64))
        .collect();
    let start = std::sync::Barrier::new(4);
    let total = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    hubs.iter()
                        .filter(|hub| {
                            start.wait();
                            hub.finalize_once()
                        })
                        .count()
                })
            })
            .collect();
        threads
            .into_iter()
            .map(|t| t.join().expect("finalizer"))
            .sum::<usize>()
    });
    assert_eq!(total, hubs.len());
}

#[tokio::test]
async fn finalize_drains_queued_delta_before_closing() {
    let hub = OutputHub::new(ToolCallId(Uuid::from_u128(5)), 64);
    let (_, mut live) = hub.subscribe(OutputStream::Stdout, 2);
    hub.emit(OutputStream::Stdout, b"done");
    hub.finalize();
    assert!(matches!(live.recv().await, Some(OutputMessage::Delta(_))));
    assert!(live.recv().await.is_none());
}

#[test]
fn a_replay_evaluation_base_must_be_an_earlier_attempt_of_its_run_and_model() {
    let path = Path::new("events.jsonl");
    let model = crate::bindings::wire_resolved(&fallback_binding("fallback-zero"));
    let other_model = crate::bindings::wire_resolved(&fallback_binding("fallback-one"));
    let run = RunId::new_v7();
    let attempt =
        |run_id, resolved_model: &cookie_agent_protocol::ResolvedModelRef| AttemptAttribution {
            started_seq: 0,
            run_id,
            resolved_model: resolved_model.clone(),
            finished: true,
            committed: false,
            abandoned: true,
        };
    let (current, base, other_run, other_model_attempt, unknown) = (
        AttemptId::new_v7(),
        AttemptId::new_v7(),
        AttemptId::new_v7(),
        AttemptId::new_v7(),
        AttemptId::new_v7(),
    );
    let attempts = HashMap::from([
        (current, attempt(run, &model)),
        (base, attempt(run, &model)),
        (other_run, attempt(RunId::new_v7(), &model)),
        (other_model_attempt, attempt(run, &other_model)),
    ]);
    assert!(validate_replay_base(path, &attempts, current, base, run, &model).is_ok());
    for rejected in [current, other_run, other_model_attempt, unknown] {
        assert!(
            validate_replay_base(path, &attempts, current, rejected, run, &model).is_err(),
            "{rejected} must not be accepted as a base"
        );
    }
}

/// A run's replay base is the attempt its loop evaluated last, which stays
/// however many attempts end after it without an evaluation, as unlimited
/// overload retries can make before a stream starts: validation that lets go of
/// what settled keeps it, and the next evaluation naming it validates (review,
/// 2026-11-08).
#[test]
fn a_replay_base_stays_however_many_attempts_end_after_it_unevaluated() {
    let base = attribution_records();
    let session = base[0].session_id;
    let run = base[1].run_id.expect("run id");
    let suffix = [fallback_binding("fallback-zero")];
    let resolved_model = wire_resolved(&suffix[0]);
    let prompt_fingerprint = match &base[1].payload {
        EventPayload::RunStarted { agent, .. } => agent
            .as_deref()
            .expect("a format-8 snapshot")
            .prompt_fingerprint
            .clone(),
        _ => unreachable!(),
    };
    let evaluated =
        |attempt: u128, base_attempt_id: Option<u128>| EventPayload::ModelReplayEvaluated {
            attempt_id: AttemptId(Uuid::from_u128(attempt)),
            resolved_model: resolved_model.clone(),
            ordered_decisions: Vec::new(),
            base_attempt_id: base_attempt_id.map(|base| AttemptId(Uuid::from_u128(base))),
        };
    let mut records = vec![base[0].clone(), base[1].clone()];
    // The loop evaluates its first attempt, whose stream then fails.
    push_run_event(
        &mut records,
        session,
        run,
        EventPayload::ModelAttemptStarted {
            attempt_id: AttemptId(Uuid::from_u128(1)),
            attempt_ordinal: 1,
            fallback_index: 0,
            retry_ordinal: 0,
            resolved_model: resolved_model.clone(),
            prompt_fingerprint: prompt_fingerprint.clone(),
        },
    );
    push_run_event(&mut records, session, run, evaluated(1, None));
    push_run_event(
        &mut records,
        session,
        run,
        EventPayload::AttemptAbandoned {
            attempt_id: AttemptId(Uuid::from_u128(1)),
            model_error: None,
        },
    );
    // More retries than validation keeps of what ended, each refused before its
    // stream started, so none is evaluated.
    let retries = SETTLED_KEPT as u32 + 4;
    for retry in 1..=retries {
        push_abandoned_attempt(
            &mut records,
            session,
            run,
            &suffix,
            &prompt_fingerprint,
            (u128::from(retry) + 1, retry + 1, 0, retry),
        );
    }
    let last = u128::from(retries) + 2;
    push_run_event(
        &mut records,
        session,
        run,
        EventPayload::ModelAttemptStarted {
            attempt_id: AttemptId(Uuid::from_u128(last)),
            attempt_ordinal: retries + 2,
            fallback_index: 0,
            retry_ordinal: retries + 1,
            resolved_model: resolved_model.clone(),
            prompt_fingerprint,
        },
    );
    push_run_event(&mut records, session, run, evaluated(last, Some(1)));

    let path = Path::new("events.jsonl");
    // A native log whose checkpoint started its model's context lets go of what
    // settled after every record (`docs/site/specs/forever-sessions.md` section 12).
    let mut state = ValidationState::new(ValidationTaint::default());
    state.letting_go.context_from = Some(1);
    for record in &records {
        validate_record_incremental(path, session, record, &mut state, true).unwrap_or_else(
            |error| panic!("record {} ({:?}): {error}", record.seq, record.payload),
        );
    }
    assert!(state.let_go, "it let go of attempts that ended");
    let mut whole = rebuild_whole(path, session, &records, &ValidationTaint::default())
        .expect("the log validates whole");
    whole.letting_go.context_from = Some(1);
    whole.finish_whole();
    state.assert_agrees_with_whole(&whole, "a whole read", true);
}

/// Letting go after every record keeps what letting go once at a whole log's end
/// does, when an old run stays, held open by a delegation that never finished,
/// while what settled after it settles in runs that go: the newest of each stay,
/// whichever run they came in.
#[test]
fn what_settled_in_a_run_held_open_goes_as_a_whole_read_lets_it_go() {
    let records = attribution_records();
    let session = records[0].session_id;
    let path = Path::new("events.jsonl");
    let mut each = ValidationState::new(ValidationTaint::default());
    for record in &records[..2] {
        validate_record_incremental(path, session, record, &mut each, true).unwrap();
    }
    each.letting_go.acp = true;
    let first = records[1].run_id.expect("a run");
    let mut run = each.runs.remove(&first).expect("the run");
    let mut whole = ValidationState {
        keep_all: true,
        ..each.clone()
    };
    // In every third run, one of each settles: over the kept count in all, but
    // under it in the runs kept at any time.
    for index in 0..SETTLED_KEPT as u64 * 6 {
        let id = |offset: u64| Uuid::from_u128(u128::from(index * 10 + offset));
        let run_id = RunId(id(1));
        let seq = index * 10 + 9;
        run.ended_seq = Some(seq);
        let delegation = DelegationAttribution {
            parent_run_id: run_id,
            child_session_id: session,
            resume: false,
            started: true,
            child_run_id: None,
            finished: true,
            finished_seq: Some(seq),
        };
        let owner = AssistantToolCallRef {
            model_turn_seq: 1,
            content_index: 0,
            model_call_id: ModelCallId::new("call").unwrap(),
            provider_item_id: None,
        };
        let internal = InternalRunAttribution {
            start_seq: seq,
            invocation_id: cookie_agent_protocol::InternalAgentInvocationId(id(2)),
            kind: InternalAgentKind::Approval,
            run_id,
            active_model: None,
            usage_recorded_in_phase: false,
            model_phase_taint_seen: 0,
            usage_phase_taint_seen: 0,
            finished_seq: Some(seq),
        };
        for state in [&mut each, &mut whole] {
            state.runs.insert(run_id, run.clone());
            if index == 0 {
                let open = DelegationAttribution {
                    finished: false,
                    finished_seq: None,
                    ..delegation.clone()
                };
                state.delegations.insert(InvocationId(id(3)), open);
            }
            if index % 3 == 0 {
                let call = ToolCallId(id(4));
                state.tool_starts.insert(call, (run_id, owner.clone()));
                state.terminated_tools.insert(call, seq);
                state.approval_owners.insert(
                    cookie_agent_protocol::ApprovalId(id(5)),
                    ApprovalOwner {
                        run: run_id,
                        settled_seq: Some(seq),
                    },
                );
                state.internal_runs.insert(
                    cookie_agent_protocol::InternalAgentRunId(id(6)),
                    internal.clone(),
                );
                state
                    .delegations
                    .insert(InvocationId(id(7)), delegation.clone());
            }
        }
        if each.may_let_go() {
            each.let_go_settled();
        }
    }
    whole.finish_whole();
    each.assert_agrees_with_whole(&whole, "a whole read", false);
    assert_eq!(each.runs.len(), SETTLED_KEPT + 1, "and the run held open");
    assert_eq!(each.delegations.len(), SETTLED_KEPT + 1);
    assert_eq!(each.tool_starts.len(), SETTLED_KEPT);
    assert_eq!(each.approval_owners.len(), SETTLED_KEPT);
    assert_eq!(each.internal_runs.len(), SETTLED_KEPT);
}

/// The line index cuts a revert where scanning the file's sequences would,
/// across loaded records, a damaged line without a sequence, a dropped
/// legacy stream record, and records appended after the load.
#[test]
fn indexed_revert_cuts_match_a_sequence_scan() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    let records = attribution_records();
    let session_id = records[0].session_id;
    let last = records.last().expect("last record").seq;
    let timestamp = records.last().expect("last record").timestamp;
    let mut lines = records
        .iter()
        .map(|record| serde_json::to_string(record).expect("serialize event"))
        .collect::<Vec<_>>();
    lines.insert(2, "{damaged".to_owned());
    lines.push(format!(
        r#"{{"engine_version":"0.2.0","origin":"engine:model-loop","session_id":"{session_id}","seq":{},"timestamp":"{timestamp}","payload":{{"type":"text_delta","text":"partial"}}}}"#,
        last + 1
    ));
    fs::write(&path, lines.join("\n") + "\n").expect("write log");

    let log = EventLog::open(path.clone(), session_id).expect("open owned");
    let appended = log
        .append(
            None,
            EventOrigin::new("user").expect("origin"),
            EventPayload::SessionTitleCommitted {
                change: cookie_agent_protocol::SessionTitleChange::UserSet {
                    title: SessionTitle::new("indexed").expect("title"),
                    client_rename_id: cookie_agent_protocol::ClientRenameId::new("indexed")
                        .expect("rename id"),
                },
                input_through_seq: 1,
            },
        )
        .expect("append after load");
    let bytes = fs::read(&path).expect("read log");
    for through_seq in 1..=appended.seq + 1 {
        assert_eq!(
            log.indexed_cut_for_test(through_seq),
            Some(scanned_cut_length(&bytes, through_seq)),
            "cut after {through_seq}"
        );
    }

    let capability = log.write_capability.clone().expect("owned log");
    log.truncate_after(&capability, 3).expect("truncate");
    assert_eq!(
        fs::read(&path).expect("read truncated log").len() as u64,
        scanned_cut_length(&bytes, 3)
    );
    assert_eq!(
        log.indexed_cut_for_test(3),
        Some(scanned_cut_length(&bytes, 3))
    );
    assert_eq!(log.physical_tip_seq(), 3);
}

/// The records of a run whose model turn commits one tool call, `start` and
/// `termination` of it at sequences 5 and 6.
fn tool_call_records() -> (Vec<StoredEvent>, StoredEvent, StoredEvent) {
    let base = attribution_records();
    let session = base[0].session_id;
    let run = base[1].run_id.expect("run id");
    let resolved_model = wire_resolved(&fallback_binding("fallback-zero"));
    let attempt_id = AttemptId(Uuid::from_u128(910));
    let tool_call_id = ToolCallId(Uuid::from_u128(911));
    let owner = AssistantToolCallRef {
        model_turn_seq: 1,
        content_index: 0,
        model_call_id: ModelCallId::new("quarantine-tool").expect("model call id"),
        provider_item_id: None,
    };
    let attempt = event(
        session,
        Some(run),
        3,
        EventPayload::ModelAttemptStarted {
            attempt_id,
            attempt_ordinal: 1,
            fallback_index: 0,
            retry_ordinal: 0,
            resolved_model: resolved_model.clone(),
            prompt_fingerprint: match &base[1].payload {
                EventPayload::RunStarted { agent, .. } => agent
                    .as_deref()
                    .expect("a format-8 snapshot")
                    .prompt_fingerprint
                    .clone(),
                _ => unreachable!(),
            },
        },
    );
    let turn = event(
        session,
        Some(run),
        4,
        EventPayload::ModelTurnCommitted {
            attempt_id,
            model_turn_seq: 1,
            resolved_model,
            input_through_seq: 1,
            turn: PersistedModelTurn {
                content: vec![PersistedAssistantPart::ToolCall {
                    id: owner.model_call_id.clone(),
                    provider_item_id: None,
                    name: SafeCode::new("read").expect("tool name"),
                    input: serde_json::json!({}),
                    raw_input: None,
                    metadata: None,
                }],
                provider_options: BTreeMap::new(),
                finish_reason: ModelFinishReason::ToolCalls,
                usage: Usage::default(),
                response_metadata: BTreeMap::new(),
                provider_metadata: BTreeMap::new(),
                native_replay: None,
            },
            warnings: Vec::new(),
            prefix_fingerprint: None,
        },
    );
    let start = event(
        session,
        Some(run),
        5,
        EventPayload::ToolCallStarted {
            start: ToolCallStart {
                background: false,
                output: Default::default(),
                tool_call_id,
                owner: owner.clone(),
                presentation: crate::test_support::base_presentation(PreparedPresentation::new(
                    SafeDisplayText::new("Read").expect("title"),
                    None,
                )),
                operation_fingerprint: serde_json::from_value(serde_json::json!({
                    "digest": Sha256Digest::of_bytes(b"operation")
                }))
                .expect("operation fingerprint"),
            },
        },
    );
    let termination = event(
        session,
        Some(run),
        6,
        EventPayload::ToolCallTerminated {
            termination: ToolCallTermination {
                tool_call_id,
                owner,
                outcome: ToolTerminationOutcome::Failed,
                result: None,
                error: Some(SafeToolError {
                    code: SafeCode::new("failed").expect("safe code"),
                    message: SafeErrorMessage::new("failed").expect("safe error"),
                }),
                presentation: None,
            },
        },
    );
    let records = vec![base[0].clone(), base[1].clone(), attempt, turn];
    (records, start, termination)
}

#[test]
fn an_inconsistent_record_is_quarantined_and_what_depends_on_it_is_excused() {
    let (mut records, mut start, mut termination) = tool_call_records();
    let session = records[0].session_id;
    let run = records[1].run_id.expect("run id");
    // The start names a part of the turn that is not a tool call: it does
    // not verify against the turn, and its termination depends on it.
    for payload in [&mut start.payload, &mut termination.payload] {
        match payload {
            EventPayload::ToolCallStarted { start } => start.owner.content_index = 7,
            EventPayload::ToolCallTerminated { termination } => {
                termination.owner.content_index = 7;
            }
            _ => unreachable!(),
        }
    }
    records.push(start);
    records.push(termination);
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    write_event_values(
        &path,
        &records
            .iter()
            .map(|record| serde_json::to_value(record).expect("record"))
            .collect::<Vec<_>>(),
    );

    let log = EventLog::open(path.clone(), session).expect("an inconsistent log opens");
    assert_eq!(
        log.event_snapshot()
            .iter()
            .map(|event| event.seq)
            .collect::<Vec<_>>(),
        vec![1, 2, 3, 4, 6],
        "the start is left out, its termination is excused"
    );
    let quarantined = log
        .diagnostics()
        .iter()
        .find(|diagnostic| diagnostic.reason.starts_with("quarantined"))
        .expect("quarantine diagnostic");
    assert_eq!(quarantined.seq, 5);
    assert!(quarantined.skipped);
    assert!(
        quarantined.reason.contains("tool owner"),
        "{}",
        quarantined.reason
    );
    // Appends stay strict, and continue after the whole file.
    let appended = log
        .append(
            Some(run),
            EventOrigin::new("engine:test").unwrap(),
            EventPayload::UserInputAdmitted {
                content: "after the quarantine".into(),
                client_input_id: None,
            },
        )
        .expect("append after a quarantined record");
    assert_eq!(appended.seq, 7);
    assert!(
        log.append(
            Some(run),
            EventOrigin::new("engine:test").unwrap(),
            orphan_termination(ToolCallId(Uuid::from_u128(999))),
        )
        .is_err()
    );
    drop(log);
    let reopened = EventLog::open(path, session).expect("reopen");
    assert_eq!(reopened.event_snapshot().last().unwrap().seq, 7);
}

#[test]
fn a_sequence_that_stops_increasing_ends_the_log_there_and_leaves_it_render_only() {
    let records = attribution_records();
    let session = records[0].session_id;
    let mut values = records[..3]
        .iter()
        .map(|record| serde_json::to_value(record).expect("record"))
        .collect::<Vec<_>>();
    let mut repeated = serde_json::to_value(&records[3]).expect("record");
    repeated["seq"] = serde_json::json!(2);
    values.push(repeated);
    values.push(serde_json::to_value(&records[4]).expect("record"));
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    write_event_values(&path, &values);
    let before = fs::read(&path).expect("read log");

    let log = EventLog::open(path.clone(), session).expect("a broken sequence opens");
    assert_eq!(
        log.event_snapshot()
            .iter()
            .map(|event| event.seq)
            .collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert!(log.is_render_only());
    assert_eq!(log.unknown_state_event(), None);
    assert!(log.diagnostics().iter().any(|diagnostic| {
        diagnostic.seq == 2 && diagnostic.reason.contains("does not follow 3")
    }));
    assert!(matches!(
        log.ensure_appendable(),
        Err(EventLogError::SequenceBroken { seq: 2, .. })
    ));
    assert!(
        log.append(
            None,
            EventOrigin::new("engine:test").unwrap(),
            EventPayload::UserInputAdmitted {
                content: "refused".into(),
                client_input_id: None,
            },
        )
        .is_err()
    );
    drop(log);
    assert_eq!(fs::read(&path).expect("read log"), before, "nothing is cut");
}

#[test]
fn size_caps_bound_writers_and_not_what_a_log_already_holds() {
    let creation = stored_event();
    let session = creation.session_id;
    let diagnostic = |detail: &str| {
        serde_json::json!({
            "session_id": session,
            "run_id": null,
            "seq": 2,
            "timestamp": jiff::Timestamp::new(2, 0).unwrap(),
            "skippable": true,
            "payload": {
                "type": "diagnostic",
                "source": "engine:test",
                "kind": "large_detail",
                "message": "a diagnostic with a large detail",
                "detail": detail,
            },
        })
    };
    let large = "x".repeat(cookie_agent_protocol::MAX_DIAGNOSTIC_DETAIL_BYTES + 1);
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    write_event_values(
        &path,
        &[
            serde_json::to_value(&creation).expect("creation"),
            diagnostic(&large),
        ],
    );
    let log = EventLog::open(path, session).expect("open");
    assert_eq!(log.event_snapshot().len(), 2, "{:?}", log.diagnostics());
    assert!(log.diagnostics().is_empty());
    let EventPayload::Diagnostic { source, kind, .. } = &log.event_snapshot()[1].payload else {
        panic!("diagnostic");
    };
    assert!(
        log.append(
            None,
            EventOrigin::new("engine:test").unwrap(),
            EventPayload::Diagnostic {
                source: source.clone(),
                kind: kind.clone(),
                message: "too large to write".into(),
                count: None,
                detail: Some(Value::String(large)),
            },
        )
        .is_err()
    );
}

#[test]
fn a_rewrite_copies_every_line_it_read_as_it_was_read() {
    let (mut records, mut start, termination) = tool_call_records();
    let session = records[0].session_id;
    if let EventPayload::ToolCallStarted { start } = &mut start.payload {
        start.owner.content_index = 7;
    }
    records.push(start);
    records.push(termination);
    let mut values = records
        .iter()
        .map(|record| serde_json::to_value(record).expect("record"))
        .collect::<Vec<_>>();
    // A degraded optional member, and a member this build does not know in
    // a record it otherwise reads.
    values[3]["payload"]["turn"]["usage"]["input_tokens"] = serde_json::json!("many");
    values[5]["payload"]["error"]["future"] = serde_json::json!({"kept": true});
    values.push(serde_json::json!({
        "session_id": session,
        "run_id": null,
        "seq": 7,
        "timestamp": jiff::Timestamp::new(7, 0).unwrap(),
        "skippable": true,
        "payload": {"type": "future_audit", "note": 1},
    }));
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    write_event_values(&path, &values);
    let source = EventLog::open(path, session).expect("open");
    assert_eq!(
        source
            .event_snapshot()
            .iter()
            .map(|event| event.seq)
            .collect::<Vec<_>>(),
        vec![1, 2, 3, 4, 6]
    );

    let authority = WriteAuthority::new();
    let fork_id = SessionId(Uuid::from_u128(4242));
    let fork_path = directory.path().join("fork.jsonl");
    let fork = EventLog::fork_buffered(
        fork_path.clone(),
        source.read_fork_prefix(fork_id, 7).expect("fork"),
        authority.capability(),
    );
    assert_eq!(fork.physical_tip_seq(), 7);
    fork.write_whole(&fork_path).expect("write the fork");
    let written = fs::read_to_string(&fork_path)
        .expect("read the fork")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("line"))
        .collect::<Vec<_>>();
    assert_eq!(
        written
            .iter()
            .map(|line| line["seq"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        vec![1, 2, 3, 4, 5, 6, 7]
    );
    for (line, original) in written.iter().zip(&values) {
        assert_eq!(line["session_id"], serde_json::json!(fork_id));
        let mut expected = original.clone();
        expected["session_id"] = serde_json::json!(fork_id);
        // Every line is copied as it was read: the degraded turn, the
        // quarantined start, the skipped event, and the record read in full
        // with a member this build does not know, which it keeps.
        assert_eq!(line, &expected);
    }
    let reopened = EventLog::open(fork_path, fork_id).expect("the fork opens");
    assert_eq!(reopened.physical_tip_seq(), 7);
}

/// A read keeps in memory only the lines no record reproduces; a rewrite
/// reads the others from the file again, and writes a record as it
/// serializes once the file no longer holds its line. A log written whole
/// reads its lines from its own file from then on.
#[test]
fn a_log_keeps_only_unreproducible_lines_and_reads_the_rest_again() {
    let (mut records, mut start, termination) = tool_call_records();
    let session = records[0].session_id;
    if let EventPayload::ToolCallStarted { start } = &mut start.payload {
        start.owner.content_index = 7;
    }
    records.push(start);
    records.push(termination);
    let mut values = records
        .iter()
        .map(|record| serde_json::to_value(record).expect("record"))
        .collect::<Vec<_>>();
    values[3]["payload"]["turn"]["usage"]["input_tokens"] = serde_json::json!("many");
    values[5]["payload"]["error"]["future"] = serde_json::json!({"kept": true});
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    write_event_values(&path, &values);
    let source = EventLog::open(path.clone(), session).expect("open");
    // The degraded turn and the quarantined start: no record reproduces them.
    assert_eq!(source.kept_raw_seqs_for_test(), vec![4, 5]);

    let unknown_members = |log: &EventLog| {
        let mut found = Vec::new();
        log.visit_json(.., |value| {
            if value["payload"]["error"].get("future").is_some() {
                found.push(value["seq"].as_u64().unwrap());
            }
        })
        .expect("visit");
        found
    };
    assert_eq!(unknown_members(&source), vec![6]);

    let authority = WriteAuthority::new();
    let fork = |id: u128| {
        let fork_id = SessionId(Uuid::from_u128(id));
        let fork_path = directory.path().join(format!("fork-{id}.jsonl"));
        let fork = EventLog::fork_buffered(
            fork_path.clone(),
            source.read_fork_prefix(fork_id, 6).expect("fork"),
            authority.capability(),
        );
        let layout = fork.write_whole(&fork_path).expect("write the fork");
        fork.mark_written(layout);
        assert_eq!(fork.child_recovery_blob_dependencies(), None);
        let written = fs::read_to_string(&fork_path)
            .expect("read the fork")
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).expect("line"))
            .collect::<Vec<_>>();
        (fork_id, fork, written)
    };
    let (_, whole, _) = fork(4343);
    assert_eq!(unknown_members(&whole), vec![6]);

    // The source's file changes: a line no longer where it was read is
    // written from its record, without the member this build does not know.
    let mut changed = fs::read(&path).expect("read the source");
    changed.insert(0, b'\n');
    fs::write(&path, &changed).expect("move the source's lines");
    assert!(unknown_members(&source).is_empty());
    let (fork_id, _, written) = fork(4344);
    assert_eq!(written.len(), 6);
    for (line, original) in written.iter().zip(&values) {
        let mut expected = original.clone();
        expected["session_id"] = serde_json::json!(fork_id);
        if line["seq"] == 6 {
            expected["payload"]["error"]
                .as_object_mut()
                .unwrap()
                .remove("future");
        }
        if matches!(line["seq"].as_u64(), Some(4 | 5)) {
            assert_eq!(line, &expected);
        } else {
            // A record written from memory names the blobs its large values
            // moved to.
            let blob_dir = directory.path().join(super::blobs::BLOBS_DIR);
            let decoded = |value: &Value| {
                let mut value = value.clone();
                super::blobs::internalize(&mut value["payload"], &mut |digest| {
                    super::blobs::read(&blob_dir, digest)
                })
                .expect("the blobs read back");
                // A lean line names no session: the file does.
                let mut record = StoredEvent::decode_strict_in(
                    serde_json::to_string(&value).unwrap().as_bytes(),
                    session,
                )
                .expect("a record");
                record.session_id = session;
                record
            };
            assert_eq!(decoded(line), decoded(&expected));
        }
    }
    // Written whole, a log reads its lines from its own file: the first
    // fork still sees the member.
    fs::write(&path, b"").expect("empty the source");
    assert_eq!(unknown_members(&whole), vec![6]);
}

/// Adds a member no build knows to `value` and to every object inside it,
/// except inside opaque values and maps (`free_form`), whose members are
/// data.
fn add_future_members(value: &mut Value, free_form: bool) {
    match value {
        Value::Object(members) => {
            for (key, member) in members.iter_mut() {
                let map = matches!(
                    key.as_str(),
                    "provider_options"
                        | "response_metadata"
                        | "provider_metadata"
                        | "metadata"
                        | "detail"
                        | "input"
                        | "raw_input"
                        | "payload"
                        | "frozen"
                        | "by_model"
                );
                add_future_members(member, free_form || map);
            }
            if !free_form {
                members.insert(
                    "future_member".into(),
                    serde_json::json!({"from": "a newer build", "nested": [1, 2]}),
                );
            }
        }
        Value::Array(items) => {
            for item in items {
                add_future_members(item, free_form);
            }
        }
        _ => {}
    }
}

#[test]
fn a_log_a_newer_build_wrote_loads_as_this_build_reads_it() {
    let records = attribution_records();
    let session = records[0].session_id;
    let values = records
        .iter()
        .map(|record| {
            let mut value = serde_json::to_value(record).expect("record");
            // Unknown members in the envelope, the payload, and every object
            // nested in it.
            value["future_envelope"] = serde_json::json!(true);
            let payload = value.get_mut("payload").expect("payload");
            add_future_members(payload, false);
            value
        })
        .collect::<Vec<_>>();
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    write_event_values(&path, &values);
    let log = EventLog::open(path, session).expect("a newer build's log opens");
    assert!(log.diagnostics().is_empty(), "{:?}", log.diagnostics());
    for (read, written) in log.events().iter().zip(&records) {
        assert_eq!(read, written, "unknown members are ignored");
    }
    assert_eq!(log.events().len(), records.len());
    assert!(!log.is_render_only());
}

#[test]
fn unknown_open_enum_values_read_as_their_fallbacks() {
    let records = attribution_records();
    let session = records[0].session_id;
    let run = records[1].run_id.expect("run id");
    let mut values = records
        .iter()
        .map(|record| serde_json::to_value(record).expect("record"))
        .collect::<Vec<_>>();
    let next = records.last().expect("records").seq + 1;
    let line = |seq: u64, payload: Value| {
        serde_json::json!({
            "session_id": session,
            "run_id": run,
            "seq": seq,
            "timestamp": jiff::Timestamp::new(seq as i64, 0).unwrap(),
            "payload": payload,
        })
    };
    values.push(line(
        next,
        serde_json::json!({
            "type": "run_finished",
            "outcome": {"type": "outlived", "reason": "a newer build's outcome"},
        }),
    ));
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    write_event_values(&path, &values);
    let log = EventLog::open(path, session).expect("open");
    assert!(log.diagnostics().is_empty(), "{:?}", log.diagnostics());
    let last = log.last_event().expect("last");
    assert!(matches!(
        &last.payload,
        EventPayload::RunFinished {
            outcome: cookie_agent_protocol::Open::Unknown { .. },
        }
    ));
}

/// A `record_omitted` keeps the run of the record it stands for: runless, or
/// a run that started.
#[test]
fn an_omitted_record_belongs_to_no_run_or_a_started_one() {
    let records = attribution_records();
    let session_id = records[0].session_id;
    let run_id = records[1].run_id.expect("run id");
    let path = Path::new("omitted-events.jsonl");
    let omitted = EventPayload::RecordOmitted {
        omitted_type: cookie_agent_protocol::EventType::new("delegation_reserved")
            .expect("event type"),
    };
    let with = |run: Option<RunId>| {
        let mut log = records.clone();
        let seq = log.len() as u64 + 1;
        log.push(event(session_id, run, seq, omitted.clone()));
        log
    };
    for run in [None, Some(run_id)] {
        rebuild_validation(path, session_id, &with(run), &ValidationTaint::default())
            .unwrap_or_else(|error| panic!("{run:?}: {error}"));
    }
    let unstarted = Some(RunId(Uuid::from_u128(999)));
    assert!(
        rebuild_validation(
            path,
            session_id,
            &with(unstarted),
            &ValidationTaint::default()
        )
        .is_err()
    );
    assert!(omitted.is_audit());
    assert!(
        cookie_agent_protocol::EventType::new("Delegation-Reserved").is_err(),
        "an event type is a snake-case label"
    );
}

/// A tool call whose result's output is `output`, displayed whole.
fn completed_tool_call(output: &str) -> (Vec<StoredEvent>, StoredEvent, StoredEvent) {
    let (records, start, mut termination) = tool_call_records();
    if let EventPayload::ToolCallTerminated { termination } = &mut termination.payload {
        termination.outcome = ToolTerminationOutcome::Completed;
        termination.error = None;
        termination.result = Some(cookie_agent_protocol::PersistedToolResult {
            title: SafeDisplayText::new("Read").expect("title"),
            output: output.to_owned(),
            display: vec![Open::Known(cookie_agent_protocol::DisplayBlock::text(
                output.to_owned(),
            ))],
            background: None,
            retained_output: None,
            metadata: serde_json::json!({}),
            attachments: Vec::new(),
            additional_messages: Vec::new(),
            loaded_tools: Vec::new(),
        });
    }
    (records, start, termination)
}

#[test]
fn scoped_agent_md_needs_an_earlier_result_and_survives_reopen_and_fork() {
    use cookie_agent_protocol::{
        AgentMdWorkspace, AttachmentName, ScopedAgentMdDelivery, ScopedAgentMdSource,
    };
    let (records, start, end) = completed_tool_call("file text");
    let session = records[0].session_id;
    let EventPayload::ToolCallStarted { start: call } = &start.payload else {
        unreachable!();
    };
    let delivery = EventPayload::ScopedAgentMdLoaded {
        after_tool: call.tool_call_id,
        delivery: Box::new(
            ScopedAgentMdDelivery::full(
                ScopedAgentMdSource {
                    attachment: AttachmentName::new("local").unwrap(),
                    workspace: AgentMdWorkspace {
                        machine: "machine".into(),
                        workspace: "/work".into(),
                    },
                    path: SafeDisplayText::new("src/AGENTS.md").unwrap(),
                },
                "workspace instructions".into(),
            )
            .unwrap(),
        ),
    };
    let origin = || EventOrigin::new("engine:test").unwrap();
    let directory = tempdir().unwrap();
    let path = directory.path().join("events.jsonl");
    let log =
        EventLog::create(path.clone(), session, origin(), records[0].payload.clone()).unwrap();
    for record in &records[1..] {
        log.append(record.run_id, origin(), record.payload.clone())
            .unwrap();
    }
    assert!(
        log.append(start.run_id, origin(), delivery.clone())
            .unwrap_err()
            .to_string()
            .contains("no tool call anchor")
    );
    log.append(start.run_id, origin(), start.payload).unwrap();
    assert!(
        log.append(end.run_id, origin(), delivery.clone())
            .unwrap_err()
            .to_string()
            .contains("earlier tool result")
    );
    let terminal = log.append(end.run_id, origin(), end.payload).unwrap();
    let scoped = log.append(end.run_id, origin(), delivery.clone()).unwrap();
    drop(log);

    let reopened = EventLog::open(path, session).unwrap();
    assert!(reopened.diagnostics().is_empty());
    assert_eq!(reopened.events().last().unwrap().payload, delivery);
    for (through, kept) in [(terminal.seq, false), (scoped.seq, true)] {
        let child = SessionId::new_v7();
        let prefix = reopened.read_fork_prefix(child, through).unwrap();
        let authority = WriteAuthority::new();
        let fork = EventLog::fork_buffered(
            directory.path().join(child.to_string()),
            prefix,
            authority.capability(),
        );
        assert_eq!(
            fork.events().iter().any(|event| event.payload == delivery),
            kept
        );
    }
}

/// History format 2: a tool result's output over 8 KiB is stored in the
/// tree's `blobs/`, the record keeping its head, length, and digest, and
/// every open reads it back whole. A blob that is gone makes its record
/// unreadable, never silently short.
#[test]
fn a_large_tool_output_moves_to_a_blob_and_reads_back_whole() {
    let output = (0..2_000)
        .map(|line| format!("line {line}\n"))
        .collect::<String>();
    assert!(output.len() > blobs::OUTPUT_BLOB_MIN_BYTES);
    let (records, start, termination) = completed_tool_call(&output);
    let session = records[0].session_id;
    let origin = || EventOrigin::new("engine:test").expect("origin");
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    let log = EventLog::create(path.clone(), session, origin(), records[0].payload.clone())
        .expect("create log");
    assert_eq!(log.child_recovery_blob_dependencies(), Some(Vec::new()));
    for record in records[1..].iter().chain([&start, &termination]) {
        log.append(record.run_id, origin(), record.payload.clone())
            .expect("append");
    }
    let written_blobs = log
        .child_recovery_blob_dependencies()
        .expect("writer proof");
    drop(log);

    let stored = load_jsonl::<Value>(&path).expect("stored lines");
    let fallbacks = stored[1]["payload"]["agent"]["fallback_chain_blob"]
        .as_str()
        .and_then(|reference| reference.strip_prefix("artifact://sha256/"))
        .expect("this run externalizes its fallback chain");
    assert!(written_blobs.iter().any(|digest| digest == fallbacks));
    let result = &stored.last().expect("termination")["payload"]["result"];
    assert_eq!(result["output"], output[..blobs::OUTPUT_HEAD_BYTES]);
    assert_eq!(result["output_bytes"], output.len());
    let digest = blobs::digest(output.as_bytes());
    assert_eq!(result["output_blob"], format!("artifact://sha256/{digest}"));
    assert!(written_blobs.contains(&digest));
    let blob = directory.path().join(blobs::BLOBS_DIR).join(&digest);
    assert_eq!(fs::read(&blob).expect("the blob"), output.as_bytes());

    for log in [
        EventLog::open(path.clone(), session),
        EventLog::open_read_only(path.clone(), session),
    ] {
        let log = log.expect("reopen");
        assert!(log.diagnostics().is_empty(), "{:?}", log.diagnostics());
        assert_eq!(
            log.child_recovery_blob_dependencies(),
            Some(written_blobs.clone())
        );
        assert_eq!(
            log.events().last().expect("termination").payload,
            termination.payload
        );
        // Artifact liveness sees the blob the record names.
        let mut named = Vec::new();
        log.visit_json(.., |value| {
            if value["payload"]["result"]["output_blob"].is_string() {
                named.push(value["seq"].clone());
            }
        })
        .expect("visit");
        assert_eq!(named, vec![serde_json::json!(termination.seq)]);
    }

    fs::remove_file(&blob).expect("lose the blob");
    let log = EventLog::open_read_only(path, session).expect("the log still opens");
    assert_eq!(log.child_recovery_blob_dependencies(), None);
    assert!(
        log.diagnostics()
            .iter()
            .any(|diagnostic| diagnostic.skipped && diagnostic.reason.contains(&digest)),
        "{:?}",
        log.diagnostics()
    );
    assert!(
        log.events()
            .iter()
            .all(|event| !matches!(event.payload, EventPayload::ToolCallTerminated { .. }))
    );
}

/// A format-1 log opened read-only is converted in memory, its large values
/// read back from the conversion's blobs, and nothing is written.
#[test]
fn a_read_only_open_of_a_format_one_log_writes_no_blobs() {
    let output = "x".repeat(blobs::OUTPUT_BLOB_MIN_BYTES * 2);
    let (records, start, termination) = completed_tool_call(&output);
    let session = records[0].session_id;
    let mut values = records
        .iter()
        .chain([&start, &termination])
        .map(|record| serde_json::to_value(record).expect("record"))
        .collect::<Vec<_>>();
    values[0]["payload"]["history_format"] = Value::from(1);
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    write_event_values(&path, &values);
    let before = fs::read(&path).expect("the log");

    let log = EventLog::open_read_only(path.clone(), session).expect("open");
    assert!(log.diagnostics().is_empty(), "{:?}", log.diagnostics());
    assert_eq!(log.child_recovery_blob_dependencies(), None);
    let events = log.events();
    assert!(matches!(
        events[0].payload,
        EventPayload::SessionCreated { history_format, .. }
            if history_format == cookie_agent_protocol::CONVERTED_HISTORY_FORMAT
    ));
    assert_eq!(
        events.last().expect("termination").payload,
        termination.payload
    );
    assert_eq!(fs::read(&path).expect("the log"), before);
    assert!(!directory.path().join(blobs::BLOBS_DIR).exists());
}

/// A record naming a blob syncs it before the log, when its commit point
/// syncs, and a record naming it again does not sync it again.
#[test]
fn a_commit_point_syncs_the_blobs_its_records_name() {
    let output = "y".repeat(blobs::OUTPUT_BLOB_MIN_BYTES + 1);
    let (records, start, termination) = completed_tool_call(&output);
    let session = records[0].session_id;
    let origin = || EventOrigin::new("engine:test").expect("origin");
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    let log = EventLog::create(path.clone(), session, origin(), records[0].payload.clone())
        .expect("create log");
    for record in records[1..].iter().chain([&start]) {
        log.append(record.run_id, origin(), record.payload.clone())
            .expect("append");
    }
    let (_, commit) = log
        .write_owned(
            &log.write_capability.clone().expect("owned"),
            termination.run_id,
            origin(),
            termination.payload.clone(),
        )
        .expect("write the termination");
    let blob = directory
        .path()
        .join(blobs::BLOBS_DIR)
        .join(blobs::digest(output.as_bytes()));
    assert!(
        log.durability.state_blobs_for_test().contains(&blob),
        "pending until the sync"
    );
    log.sync_through(commit.expect("a commit point"))
        .expect("sync");
    assert!(log.durability.state_blobs_for_test().is_empty());
    assert!(log.durability.synced_blob_for_test(&blob));
}

/// A pass reads the records it names, one at a time, as the log stood when it
/// was asked for.
#[test]
fn a_pass_reads_the_records_it_names_as_the_log_stood() {
    let directory = tempdir().unwrap();
    let creation = stored_event();
    let log = EventLog::create(
        directory.path().join("events.jsonl"),
        creation.session_id,
        EventOrigin::new("engine:test").unwrap(),
        creation.payload.clone(),
    )
    .unwrap();
    let origin = || EventOrigin::new("engine:test").unwrap();
    let resumed = || EventPayload::AutomaticRunsResumed {};
    for _ in 0..3 {
        log.append(None, origin(), resumed()).unwrap();
    }
    let seqs = |pass: History| pass.map(|event| event.unwrap().seq).collect::<Vec<_>>();
    assert_eq!(seqs(log.history().unwrap()), [1, 2, 3, 4]);
    assert_eq!(seqs(log.history_range(2..=3).unwrap()), [2, 3]);
    assert_eq!(seqs(log.history_range(..2).unwrap()), [1]);
    assert_eq!(seqs(log.history_range(4..).unwrap()), [4]);
    assert_eq!(seqs(log.history_range(5..).unwrap()), Vec::<u64>::new());
    assert_eq!(
        seqs(
            log.history_range((std::ops::Bound::Excluded(1), std::ops::Bound::Included(2)))
                .unwrap()
        ),
        [2]
    );

    let before_append = log.history().unwrap();
    log.append(None, origin(), resumed()).unwrap();
    assert_eq!(seqs(before_append), [1, 2, 3, 4]);

    let is_resume = |event: &StoredEvent| {
        matches!(event.payload, EventPayload::AutomaticRunsResumed {}).then_some(event.seq)
    };
    assert_eq!(
        log.history().unwrap().find_map_ok(is_resume).unwrap(),
        Some(2)
    );
    assert_eq!(
        log.history().unwrap().last_map_ok(is_resume).unwrap(),
        Some(5)
    );
    assert_eq!(log.creation().unwrap().seq, 1);
}

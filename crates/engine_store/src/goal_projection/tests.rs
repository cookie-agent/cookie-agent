use std::collections::{BTreeMap, HashSet};

use cookie_agent_protocol::{
    EventPayload, GoalId, GoalItem, GoalReminderIdentity, GoalRequirementStatus, GoalStatus,
    ModelFinishReason, PersistedModelTurn, ProducerDeliveryMode, ProducerIdempotencyKey,
    ProducerMessageId, ProducerOwner, RunId, SessionId, StoredEvent, Usage,
};

use super::GoalProducerProjection;

fn event(seq: u64, run_id: Option<RunId>, payload: EventPayload) -> StoredEvent {
    StoredEvent {
        engine_version: None,
        origin: None,
        session_id: SessionId(uuid::Uuid::from_u128(1)),
        run_id,
        seq,
        timestamp: jiff::Timestamp::new(seq as i64, 0).unwrap(),
        payload,
    }
}

fn accepted(
    seq: u64,
    message_id: ProducerMessageId,
    owner: ProducerOwner,
    key: &str,
    body: &str,
    reminder: Option<GoalReminderIdentity>,
) -> StoredEvent {
    event(
        seq,
        None,
        EventPayload::ProducerMessageAccepted {
            message_id,
            producer_owner: owner,
            mode: ProducerDeliveryMode::Steer,
            idempotency_key: ProducerIdempotencyKey::new(key).unwrap(),
            description: cookie_agent_protocol::SafeDisplayText::new("Producer result").unwrap(),
            body: body.into(),
            reminder,
            agent_hop: None,
            retained_output: None,
        },
    )
}

#[test]
fn goal_replay_quarantines_invalid_events_without_mutating_state() {
    let first = GoalId::new_v7();
    let replacement = GoalId::new_v7();
    let item = GoalItem {
        description: "Verify tests".into(),
        status: GoalRequirementStatus::Completed,
    };
    let events = vec![
        event(
            1,
            None,
            EventPayload::GoalActivated {
                goal_id: first,
                objective: "Ship".into(),
                requirements: vec![],
                introduced: false,
                revision: 0,
                selection: None,
            },
        ),
        event(
            2,
            None,
            EventPayload::GoalActivated {
                goal_id: replacement,
                objective: "Too soon".into(),
                requirements: vec![],
                introduced: false,
                revision: 0,
                selection: None,
            },
        ),
        event(
            3,
            None,
            EventPayload::GoalChecklistRevised {
                goal_id: first,
                requirements: vec![GoalItem {
                    description: "   ".into(),
                    status: GoalRequirementStatus::Pending,
                }],
                revision: 1,
            },
        ),
        event(
            4,
            None,
            EventPayload::GoalChecklistRevised {
                goal_id: first,
                requirements: vec![item.clone(), item],
                revision: 1,
            },
        ),
        event(
            5,
            None,
            EventPayload::GoalLifecycleChanged {
                goal_id: first,
                status: GoalStatus::Completed,
                requirements: None,
                reason: None,
                revision: 2,
                selection: None,
            },
        ),
        event(
            6,
            None,
            EventPayload::GoalChecklistRevised {
                goal_id: first,
                requirements: vec![],
                revision: 3,
            },
        ),
        event(
            7,
            None,
            EventPayload::GoalActivated {
                goal_id: replacement,
                objective: "Next".into(),
                requirements: vec![],
                introduced: false,
                revision: 0,
                selection: None,
            },
        ),
    ];

    let projection = GoalProducerProjection::from_events(&events);
    let goal = projection.goal.unwrap();
    assert_eq!(goal.goal_id, replacement);
    assert_eq!(goal.objective, "Next");
    assert_eq!(goal.revision, 0);
    assert_eq!(
        projection
            .invalid
            .iter()
            .map(|entry| entry.0)
            .collect::<Vec<_>>(),
        vec![2, 3, 6]
    );
}

#[test]
fn goal_lifecycle_replays_atomic_updates_and_durable_tool_introduction() {
    let goal_id = GoalId::new_v7();
    let next = GoalId::new_v7();
    let requirement = |status| GoalItem {
        description: "Verify tests".into(),
        status,
    };
    let activate = |seq, goal_id, introduced| {
        event(
            seq,
            None,
            EventPayload::GoalActivated {
                goal_id,
                objective: "Ship".into(),
                requirements: vec![requirement(GoalRequirementStatus::InProgress)],
                introduced,
                revision: 0,
                selection: None,
            },
        )
    };
    let transition = |seq, status, revision, requirements, reason: Option<&str>| {
        event(
            seq,
            None,
            EventPayload::GoalLifecycleChanged {
                goal_id,
                status,
                revision,
                requirements,
                reason: reason.map(str::to_owned),
                selection: None,
            },
        )
    };
    let complete = vec![requirement(GoalRequirementStatus::Completed)];
    let blocker = "Need access to CI";
    let events = [
        activate(1, goal_id, true),
        transition(
            2,
            GoalStatus::Completed,
            1,
            Some(vec![requirement(GoalRequirementStatus::Unknown)]),
            Some("Not evidence yet"),
        ),
        transition(
            3,
            GoalStatus::Blocked,
            1,
            Some(complete.clone()),
            Some(blocker),
        ),
        event(
            4,
            None,
            EventPayload::GoalChecklistRevised {
                goal_id,
                requirements: vec![requirement(GoalRequirementStatus::Pending)],
                revision: 2,
            },
        ),
        transition(5, GoalStatus::Active, 2, None, Some(blocker)),
        event(
            6,
            None,
            EventPayload::GoalChecklistRevised {
                goal_id,
                requirements: complete,
                revision: 3,
            },
        ),
        transition(
            7,
            GoalStatus::Blocked,
            4,
            None,
            Some("Waiting for release approval"),
        ),
        transition(8, GoalStatus::Cancelled, 5, None, None),
        activate(9, next, false),
        event(
            10,
            None,
            EventPayload::GoalLifecycleChanged {
                goal_id: next,
                status: GoalStatus::Completed,
                revision: 1,
                requirements: Some(vec![requirement(GoalRequirementStatus::Completed)]),
                reason: Some("Test suite passed".into()),
                selection: None,
            },
        ),
    ];
    let mut incremental = super::GoalProducerFold::default();
    for (index, record) in events.iter().enumerate() {
        incremental.observe(record);
        let whole = GoalProducerProjection::from_events(&events[..=index]);
        assert!(incremental.projection().agrees_with_whole(&whole));
        assert_eq!(
            whole.next_reminder_kind(goal_id),
            cookie_agent_protocol::GoalReminderKind::Continuation
        );
        let goal = whole.goal.unwrap();
        match record.seq {
            2 => {
                assert_eq!(goal.status, GoalStatus::Active);
                assert_eq!(goal.updated_at, events[0].timestamp);
                assert_eq!(goal.revision, 0);
                assert_eq!(
                    goal.requirements[0].status,
                    GoalRequirementStatus::InProgress
                );
                assert_eq!(goal.reason, None);
            }
            3 | 4 => {
                assert!(incremental.goal_is_open());
                assert_eq!(goal.status, GoalStatus::Blocked);
                assert_eq!(goal.updated_at, events[2].timestamp);
                assert_eq!(goal.revision, 1);
                assert_eq!(
                    goal.requirements[0].status,
                    GoalRequirementStatus::Completed
                );
                assert_eq!(goal.reason.as_deref(), Some(blocker));
            }
            5 => {
                assert_eq!(goal.status, GoalStatus::Active);
                assert_eq!(goal.updated_at, record.timestamp);
                assert_eq!(goal.started_at, events[0].timestamp);
                assert_eq!(goal.reason.as_deref(), Some(blocker));
                assert_eq!(
                    goal.requirements[0].status,
                    GoalRequirementStatus::Completed
                );
            }
            6 => {
                assert_eq!(
                    goal.status,
                    GoalStatus::Active,
                    "all met does not complete the goal"
                );
                assert_eq!(goal.reason, None);
            }
            8 => {
                assert_eq!(goal.status, GoalStatus::Cancelled);
                assert_eq!(goal.reason, None);
            }
            10 => {
                assert_eq!(goal.status, GoalStatus::Completed);
                assert_eq!(goal.revision, 1);
                assert_eq!(goal.reason.as_deref(), Some("Test suite passed"));
                assert_eq!(
                    goal.requirements[0].status,
                    GoalRequirementStatus::Completed
                );
                assert_eq!(goal.started_at, events[8].timestamp);
                assert_eq!(goal.updated_at, record.timestamp);
            }
            _ => {}
        }
    }
    let projection = incremental.projection();
    assert_eq!(
        projection.next_reminder_kind(next),
        cookie_agent_protocol::GoalReminderKind::Started
    );
    assert_eq!(
        projection
            .invalid
            .iter()
            .map(|entry| entry.0)
            .collect::<Vec<_>>(),
        [2, 4]
    );
}

#[test]
fn producer_replay_deduplicates_and_uses_commit_coverage_as_consumption() {
    let owner = ProducerOwner::external(
        cookie_agent_protocol::ProducerSource::plugin("jobs").unwrap(),
        cookie_agent_protocol::ProducerName::default_name(),
    );
    let message_id = ProducerMessageId::new_v7();
    let run = RunId::new_v7();
    let events = vec![
        accepted(1, message_id, owner.clone(), "job:1", "result", None),
        accepted(
            2,
            ProducerMessageId::new_v7(),
            owner,
            "job:1",
            "changed",
            None,
        ),
        event(
            3,
            Some(run),
            EventPayload::ProducerMessageAdmitted { message_id },
        ),
        event(
            4,
            Some(run),
            EventPayload::ModelTurnCommitted {
                attempt_id: cookie_agent_protocol::AttemptId::new_v7(),
                model_turn_seq: 1,
                resolved_model: crate::bindings::wire_resolved(
                    &crate::test_support::model_binding(),
                ),
                input_through_seq: 3,
                turn: PersistedModelTurn {
                    content: vec![],
                    provider_options: BTreeMap::new(),
                    finish_reason: ModelFinishReason::Stop,
                    usage: Usage::default(),
                    response_metadata: BTreeMap::new(),
                    provider_metadata: BTreeMap::new(),
                    native_replay: None,
                },
                warnings: vec![],
                prefix_fingerprint: None,
            },
        ),
    ];

    let projection = GoalProducerProjection::from_events(&events);
    assert_eq!(projection.messages.len(), 1);
    assert_eq!(projection.messages[0].admission, Some((run, 3)));
    assert!(projection.messages[0].consumed);
    assert_eq!(projection.messages[0].consumed_run, Some(run));
    assert!(!projection.messages[0].consumption_recorded);
    assert_eq!(projection.invalid.len(), 1);
}

#[test]
fn interrupted_admission_is_replaced_but_committed_admission_is_final() {
    let owner = ProducerOwner::external(
        cookie_agent_protocol::ProducerSource::plugin("jobs").unwrap(),
        cookie_agent_protocol::ProducerName::default_name(),
    );
    let message_id = ProducerMessageId::new_v7();
    let first = RunId::new_v7();
    let retry = RunId::new_v7();
    let events = vec![
        accepted(1, message_id, owner, "job:2", "result", None),
        event(
            2,
            Some(first),
            EventPayload::ProducerMessageAdmitted { message_id },
        ),
        event(
            3,
            Some(first),
            EventPayload::run_finished(cookie_agent_protocol::RunOutcome::Interrupted {
                reason: None,
            }),
        ),
        event(
            4,
            Some(retry),
            EventPayload::ProducerMessageAdmitted { message_id },
        ),
    ];
    let projection = GoalProducerProjection::from_events(&events);
    assert_eq!(projection.messages[0].admission, Some((retry, 4)));
    assert!(!projection.messages[0].consumed);
}

#[test]
fn goal_discard_matches_the_accepted_reminder() {
    let goal_id = GoalId::new_v7();
    let reminder = GoalReminderIdentity {
        goal_id,
        revision: 4,
        kind: cookie_agent_protocol::GoalReminderKind::Continuation,
    };
    let message_id = ProducerMessageId::new_v7();
    let events = vec![
        accepted(
            1,
            ProducerMessageId::new_v7(),
            ProducerOwner::Goal { goal_id },
            "bad",
            "body",
            None,
        ),
        accepted(
            2,
            message_id,
            ProducerOwner::Goal { goal_id },
            "good",
            "body",
            Some(reminder),
        ),
        event(
            3,
            None,
            EventPayload::ProducerMessageDiscarded {
                message_id,
                reminder: Some(reminder),
                producer_owner: ProducerOwner::Goal { goal_id },
            },
        ),
    ];
    let projection = GoalProducerProjection::from_events(&events);
    assert_eq!(projection.messages.len(), 1);
    assert_eq!(projection.messages[0].discarded_seq, Some(3));
    assert_eq!(projection.invalid.len(), 1);
}

#[test]
fn real_discard_requires_the_accepted_owner_and_is_idempotent() {
    let owner = ProducerOwner::external(
        cookie_agent_protocol::ProducerSource::plugin("jobs").unwrap(),
        cookie_agent_protocol::ProducerName::default_name(),
    );
    let message_id = ProducerMessageId::new_v7();
    let events = vec![
        accepted(1, message_id, owner.clone(), "job:3", "result", None),
        event(
            2,
            None,
            EventPayload::ProducerMessageDiscarded {
                message_id,
                reminder: None,
                producer_owner: ProducerOwner::external(
                    cookie_agent_protocol::ProducerSource::plugin("other").unwrap(),
                    cookie_agent_protocol::ProducerName::default_name(),
                ),
            },
        ),
        event(
            3,
            None,
            EventPayload::ProducerMessageDiscarded {
                message_id,
                reminder: None,
                producer_owner: ProducerOwner::Goal {
                    goal_id: GoalId::new_v7(),
                },
            },
        ),
        event(
            4,
            None,
            EventPayload::ProducerMessageDiscarded {
                message_id,
                reminder: None,
                producer_owner: owner.clone(),
            },
        ),
        event(
            5,
            None,
            EventPayload::ProducerMessageDiscarded {
                message_id,
                reminder: None,
                producer_owner: owner,
            },
        ),
    ];

    let projection = GoalProducerProjection::from_events(&events);
    assert_eq!(projection.messages[0].discarded_seq, Some(4));
    assert_eq!(
        projection.invalid,
        vec![
            (2, "invalid producer message discard".into()),
            (3, "invalid producer message discard".into())
        ]
    );
}

#[test]
fn claim_blocks_discard_until_matching_release() {
    let owner = ProducerOwner::external(
        cookie_agent_protocol::ProducerSource::plugin("jobs").unwrap(),
        cookie_agent_protocol::ProducerName::default_name(),
    );
    let message_id = ProducerMessageId::new_v7();
    let run = RunId::new_v7();
    let events = vec![
        accepted(1, message_id, owner.clone(), "job:4", "result", None),
        event(
            2,
            Some(run),
            EventPayload::ProducerMessageAdmitted { message_id },
        ),
        event(
            3,
            Some(run),
            EventPayload::ProducerMessagesClaimed {
                message_ids: vec![message_id],
            },
        ),
        event(
            4,
            None,
            EventPayload::ProducerMessageDiscarded {
                message_id,
                reminder: None,
                producer_owner: owner.clone(),
            },
        ),
        event(
            5,
            Some(run),
            EventPayload::ProducerMessagesReleased { claim_seq: 3 },
        ),
        event(
            6,
            None,
            EventPayload::ProducerMessageDiscarded {
                message_id,
                reminder: None,
                producer_owner: owner,
            },
        ),
    ];

    let projection = GoalProducerProjection::from_events(&events);
    assert!(projection.claims.is_empty());
    assert!(projection.messages[0].claims.is_empty());
    assert_eq!(projection.messages[0].discarded_seq, Some(6));
    assert_eq!(
        projection.invalid,
        vec![(4, "invalid producer message discard".into())]
    );
}

#[test]
fn terminal_run_does_not_clear_recovered_claim_state() {
    let message_id = ProducerMessageId::new_v7();
    let run = RunId::new_v7();
    let events = vec![
        accepted(
            1,
            message_id,
            ProducerOwner::external(
                cookie_agent_protocol::ProducerSource::plugin("jobs").unwrap(),
                cookie_agent_protocol::ProducerName::default_name(),
            ),
            "job:5",
            "result",
            None,
        ),
        event(
            2,
            Some(run),
            EventPayload::ProducerMessageAdmitted { message_id },
        ),
        event(
            3,
            Some(run),
            EventPayload::ProducerMessagesClaimed {
                message_ids: vec![message_id],
            },
        ),
        event(
            4,
            Some(run),
            EventPayload::run_finished(cookie_agent_protocol::RunOutcome::Cancelled {
                reason: None,
            }),
        ),
    ];

    let projection = GoalProducerProjection::from_events(&events);
    assert_eq!(projection.claims[&3].run_id, run);
    assert_eq!(projection.claims[&3].message_ids, vec![message_id]);
    assert_eq!(projection.messages[0].claims, HashSet::from([3]));
}

#[test]
fn discard_before_commit_coverage_is_not_resurrected() {
    let owner = ProducerOwner::external(
        cookie_agent_protocol::ProducerSource::plugin("jobs").unwrap(),
        cookie_agent_protocol::ProducerName::default_name(),
    );
    let message_id = ProducerMessageId::new_v7();
    let run = RunId::new_v7();
    let events = vec![
        accepted(1, message_id, owner.clone(), "job:6", "result", None),
        event(
            2,
            Some(run),
            EventPayload::ProducerMessageAdmitted { message_id },
        ),
        event(
            3,
            None,
            EventPayload::ProducerMessageDiscarded {
                message_id,
                reminder: None,
                producer_owner: owner,
            },
        ),
        committed(4, run, 3),
    ];

    let projection = GoalProducerProjection::from_events(&events);
    assert!(!projection.messages[0].consumed);
    assert_eq!(projection.messages[0].discarded_seq, Some(3));
}

#[test]
fn discard_after_covered_admission_is_consumed_and_cleared() {
    let goal_id = GoalId::new_v7();
    let reminder = GoalReminderIdentity {
        goal_id,
        revision: 1,
        kind: cookie_agent_protocol::GoalReminderKind::Continuation,
    };
    let message_id = ProducerMessageId::new_v7();
    let run = RunId::new_v7();
    let events = vec![
        accepted(
            1,
            message_id,
            ProducerOwner::Goal { goal_id },
            "goal:1",
            "reminder",
            Some(reminder),
        ),
        event(
            2,
            Some(run),
            EventPayload::ProducerMessageAdmitted { message_id },
        ),
        event(
            3,
            None,
            EventPayload::ProducerMessageDiscarded {
                message_id,
                reminder: Some(reminder),
                producer_owner: ProducerOwner::Goal { goal_id },
            },
        ),
        committed(4, run, 2),
    ];

    let projection = GoalProducerProjection::from_events(&events);
    assert!(projection.messages[0].consumed);
    assert_eq!(projection.messages[0].consumed_run, Some(run));
    assert_eq!(projection.messages[0].discarded_seq, None);
}

#[test]
fn reminder_kind_requires_committed_goal_input_not_acceptance_claims_or_controls() {
    use cookie_agent_protocol::GoalReminderKind::{Continuation, Started};

    let goal_id = GoalId::new_v7();
    let run = RunId::new_v7();
    let message_id = ProducerMessageId::new_v7();
    let control_id = ProducerMessageId::new_v7();
    let mut events = vec![
        accepted(
            1,
            control_id,
            ProducerOwner::GoalControl { goal_id },
            "pause",
            "paused",
            None,
        ),
        event(
            2,
            Some(run),
            EventPayload::ProducerMessageAdmitted {
                message_id: control_id,
            },
        ),
        committed(3, run, 2),
        accepted(
            4,
            message_id,
            ProducerOwner::Goal { goal_id },
            "first",
            "Goal started",
            Some(GoalReminderIdentity {
                goal_id,
                revision: 0,
                kind: Started,
            }),
        ),
        event(
            5,
            Some(run),
            EventPayload::ProducerMessageAdmitted { message_id },
        ),
        event(
            6,
            Some(run),
            EventPayload::ProducerMessagesClaimed {
                message_ids: vec![message_id],
            },
        ),
    ];
    let projection = GoalProducerProjection::from_events(&events);
    assert!(projection.invalid.is_empty());
    assert!(projection.messages[0].consumed);
    assert_eq!(projection.next_reminder_kind(goal_id), Started);

    events.push(committed(7, run, 2));
    assert_eq!(
        GoalProducerProjection::from_events(&events).next_reminder_kind(goal_id),
        Started
    );
    events.push(committed(8, run, 6));
    let projection = GoalProducerProjection::from_events(&events);
    assert!(projection.invalid.is_empty());
    assert!(!projection.messages[1].consumption_recorded);
    assert_eq!(projection.next_reminder_kind(goal_id), Continuation);
    assert_eq!(projection.next_reminder_kind(GoalId::new_v7()), Started);
}

#[test]
fn agent_hop_round_trips_and_invalid_owner_is_quarantined() {
    let message_id = ProducerMessageId::new_v7();
    let run = RunId::new_v7();
    let owner = ProducerOwner::Agent {
        session_id: SessionId::new_v7(),
    };
    let mut accepted_event = accepted(1, message_id, owner, "hop", "mail", None);
    if let EventPayload::ProducerMessageAccepted { agent_hop, .. } = &mut accepted_event.payload {
        *agent_hop = Some(2);
    }
    let projection = GoalProducerProjection::from_events(&[accepted_event]);
    assert_eq!(projection.messages[0].agent_hop, Some(2));
    let mut invalid = accepted(
        2,
        ProducerMessageId::new_v7(),
        ProducerOwner::external(
            cookie_agent_protocol::ProducerSource::plugin("x").unwrap(),
            cookie_agent_protocol::ProducerName::default_name(),
        ),
        "bad",
        "mail",
        None,
    );
    if let EventPayload::ProducerMessageAccepted { agent_hop, .. } = &mut invalid.payload {
        *agent_hop = Some(1);
    }
    assert_eq!(
        GoalProducerProjection::from_events(&[invalid])
            .invalid
            .len(),
        1
    );
    assert_eq!(projection.inherited_agent_hop(run), 0);
}

#[test]
fn agent_hop_increments_only_for_the_run_that_observed_agent_mail() {
    let agent = ProducerOwner::Agent {
        session_id: SessionId::new_v7(),
    };
    let other_agent = ProducerOwner::Agent {
        session_id: SessionId::new_v7(),
    };
    let observed = RunId::new_v7();
    let unrelated = RunId::new_v7();
    let deep = ProducerMessageId::new_v7();
    let head = ProducerMessageId::new_v7();
    let unobserved = ProducerMessageId::new_v7();
    let tool_result = ProducerMessageId::new_v7();
    let projection = GoalProducerProjection::from_events(&[
        accepted_hop(1, deep, &agent, "deep", "chain mail", Some(2)),
        admitted(2, observed, deep),
        // Mail at the head of a chain passes on depth 1.
        accepted_hop(3, head, &other_agent, "head", "first mail", Some(0)),
        admitted(4, unrelated, head),
        // A third agent's deep chain is not this session's observation.
        accepted_hop(5, unobserved, &agent, "unseen", "never observed", Some(9)),
        // Non-agent producers cannot join an agent chain, hop metadata or not.
        accepted(
            6,
            tool_result,
            ProducerOwner::external(
                cookie_agent_protocol::ProducerSource::plugin("mcp").unwrap(),
                cookie_agent_protocol::ProducerName::default_name(),
            ),
            "plugin",
            "tool result",
            None,
        ),
        admitted(7, observed, tool_result),
    ]);
    // Depth is the deepest agent mail the run durably saw, plus one hop.
    assert_eq!(projection.inherited_agent_hop(observed), 3);
    assert_eq!(projection.inherited_agent_hop(unrelated), 1);
    // A run that observed nothing sends at the head of a chain.
    assert_eq!(projection.inherited_agent_hop(RunId::new_v7()), 0);
    assert!(projection.invalid.is_empty());

    // Agent mail always carries its hop.
    let hopless = GoalProducerProjection::from_events(&[accepted_hop(
        1,
        ProducerMessageId::new_v7(),
        &agent,
        "hopless",
        "mail",
        None,
    )]);
    assert_eq!(hopless.invalid.len(), 1);
}

#[test]
fn agent_hop_counts_a_live_claim_after_its_admission_moves_to_a_new_run() {
    let agent = ProducerOwner::Agent {
        session_id: SessionId::new_v7(),
    };
    let first = RunId::new_v7();
    let replacement = RunId::new_v7();
    let deep = ProducerMessageId::new_v7();
    let projection = GoalProducerProjection::from_events(&[
        accepted_hop(1, deep, &agent, "queued", "queued mail", Some(5)),
        admitted(2, first, deep),
        claimed(3, first, &[deep]),
        event(
            4,
            Some(first),
            EventPayload::run_finished(cookie_agent_protocol::RunOutcome::completed(None)),
        ),
        // The unreleased claim survives even though the admission now
        // belongs to the replacement run.
        admitted(5, replacement, deep),
    ]);
    assert!(projection.invalid.is_empty());
    assert_eq!(projection.messages[0].admission, Some((replacement, 5)));
    // Claim-only observation still deepens the claiming run's chain.
    assert_eq!(projection.inherited_agent_hop(first), 6);
    assert_eq!(projection.inherited_agent_hop(replacement), 6);
    assert_eq!(projection.inherited_agent_hop(RunId::new_v7()), 0);
}

#[test]
fn agent_hop_survives_claim_release_and_counts_committed_consumption() {
    let agent = ProducerOwner::Agent {
        session_id: SessionId::new_v7(),
    };
    let run = RunId::new_v7();
    let message_id = ProducerMessageId::new_v7();
    let mut events = vec![
        accepted_hop(1, message_id, &agent, "steered", "steered mail", Some(3)),
        admitted(2, run, message_id),
        claimed(3, run, &[message_id]),
    ];
    let claimed_only = GoalProducerProjection::from_events(&events);
    assert_eq!(claimed_only.inherited_agent_hop(run), 4);
    // Releasing the claim does not reset the chain: the run durably saw the
    // mail it released.
    events.push(released(4, run, 3));
    let released = GoalProducerProjection::from_events(&events);
    assert!(released.invalid.is_empty());
    assert!(released.claims.is_empty());
    assert_eq!(released.inherited_agent_hop(run), 4);
    // Committed input coverage is the durable consumption signal.
    let committed_projection = GoalProducerProjection::from_events(&[
        accepted_hop(1, message_id, &agent, "read", "consumed mail", Some(3)),
        admitted(2, run, message_id),
        committed(3, run, 2),
    ]);
    assert!(committed_projection.invalid.is_empty());
    assert!(committed_projection.messages[0].consumed);
    assert_eq!(committed_projection.messages[0].consumed_run, Some(run));
    assert_eq!(committed_projection.inherited_agent_hop(run), 4);
    assert_eq!(committed_projection.inherited_agent_hop(RunId::new_v7()), 0);
}

#[test]
fn agent_hop_ignores_discarded_mail_the_recipient_never_read() {
    let agent = ProducerOwner::Agent {
        session_id: SessionId::new_v7(),
    };
    let run = RunId::new_v7();
    let discarded = ProducerMessageId::new_v7();
    let projection = GoalProducerProjection::from_events(&[
        accepted_hop(1, discarded, &agent, "gone", "purged mail", Some(5)),
        discarded_event(2, discarded, &agent),
        accepted_hop(
            3,
            ProducerMessageId::new_v7(),
            &agent,
            "live",
            "unread mail",
            Some(1),
        ),
    ]);
    assert!(projection.invalid.is_empty());
    assert!(projection.messages[0].discarded);
    // Neither an accepted-but-unread chain nor a purged one deepens it.
    assert_eq!(projection.inherited_agent_hop(run), 0);
}

fn accepted_hop(
    seq: u64,
    message_id: ProducerMessageId,
    owner: &ProducerOwner,
    key: &str,
    body: &str,
    agent_hop: Option<u32>,
) -> StoredEvent {
    event(
        seq,
        None,
        EventPayload::ProducerMessageAccepted {
            message_id,
            producer_owner: owner.clone(),
            mode: ProducerDeliveryMode::Steer,
            idempotency_key: ProducerIdempotencyKey::new(key).unwrap(),
            description: cookie_agent_protocol::SafeDisplayText::new("Producer result").unwrap(),
            body: body.into(),
            reminder: None,
            agent_hop,
            retained_output: None,
        },
    )
}

fn admitted(seq: u64, run: RunId, message_id: ProducerMessageId) -> StoredEvent {
    event(
        seq,
        Some(run),
        EventPayload::ProducerMessageAdmitted { message_id },
    )
}

fn claimed(seq: u64, run: RunId, message_ids: &[ProducerMessageId]) -> StoredEvent {
    event(
        seq,
        Some(run),
        EventPayload::ProducerMessagesClaimed {
            message_ids: message_ids.to_vec(),
        },
    )
}

fn released(seq: u64, run: RunId, claim_seq: u64) -> StoredEvent {
    event(
        seq,
        Some(run),
        EventPayload::ProducerMessagesReleased { claim_seq },
    )
}

fn discarded_event(seq: u64, message_id: ProducerMessageId, owner: &ProducerOwner) -> StoredEvent {
    event(
        seq,
        None,
        EventPayload::ProducerMessageDiscarded {
            message_id,
            reminder: None,
            producer_owner: owner.clone(),
        },
    )
}

fn committed(seq: u64, run: RunId, input_through_seq: u64) -> StoredEvent {
    event(
        seq,
        Some(run),
        EventPayload::ModelTurnCommitted {
            attempt_id: cookie_agent_protocol::AttemptId::new_v7(),
            model_turn_seq: 1,
            resolved_model: crate::bindings::wire_resolved(&crate::test_support::model_binding()),
            input_through_seq,
            turn: PersistedModelTurn {
                content: vec![],
                provider_options: BTreeMap::new(),
                finish_reason: ModelFinishReason::Stop,
                usage: Usage::default(),
                response_metadata: BTreeMap::new(),
                provider_metadata: BTreeMap::new(),
                native_replay: None,
            },
            warnings: vec![],
            prefix_fingerprint: None,
        },
    )
}

fn consumption_marked(seq: u64, run: RunId, message_id: ProducerMessageId) -> StoredEvent {
    event(
        seq,
        Some(run),
        EventPayload::ProducerMessageConsumed {
            message_id,
            run_id: run,
        },
    )
}

fn finished(seq: u64, run: RunId) -> StoredEvent {
    event(
        seq,
        Some(run),
        EventPayload::run_finished(cookie_agent_protocol::RunOutcome::completed(None)),
    )
}

/// Appends to `events` a run that takes `messages` (accepted earlier or now,
/// by `accept`), consumes them in one committed turn, records each, and ends.
fn run_taking(
    events: &mut Vec<StoredEvent>,
    run: RunId,
    messages: &[ProducerMessageId],
    accept: impl Fn(&ProducerMessageId) -> bool,
) {
    let owner = ProducerOwner::Delegation {
        invocation_id: cookie_agent_protocol::InvocationId::new_v7(),
    };
    let mut seq = events.last().map_or(0, |event| event.seq);
    let mut next = || {
        seq += 1;
        seq
    };
    for message in messages {
        if accept(message) {
            let key = message.to_string();
            events.push(accepted(
                next(),
                *message,
                owner.clone(),
                &key,
                "a report",
                None,
            ));
        }
        events.push(admitted(next(), run, *message));
    }
    let through = events.last().expect("an admission").seq;
    events.push(committed(next(), run, through));
    for message in messages {
        events.push(consumption_marked(next(), run, *message));
    }
    events.push(finished(next(), run));
}

/// The log's own fold, letting go of what settled, through `events`.
fn letting_go(events: &[StoredEvent]) -> super::GoalProducerFold {
    let mut fold = super::GoalProducerFold::default();
    for event in events {
        fold.observe_letting_go(event);
    }
    fold
}

/// A message accepted early that settles after many accepted later is still
/// there just after it settles, as a cron job reads where its message landed
/// once its run ended; it goes once enough settled after it.
#[test]
fn a_message_that_just_settled_is_kept_whatever_its_acceptance() {
    // One run takes the early message and twenty accepted after it, so all
    // settle at its end.
    let early = ProducerMessageId::new_v7();
    let owner = ProducerOwner::Delegation {
        invocation_id: cookie_agent_protocol::InvocationId::new_v7(),
    };
    let mut events = vec![accepted(1, early, owner.clone(), "early", "the fire", None)];
    let run = RunId::new_v7();
    let reports = (0..20)
        .map(|_| ProducerMessageId::new_v7())
        .collect::<Vec<_>>();
    let taken = std::iter::once(early)
        .chain(reports.iter().copied())
        .collect::<Vec<_>>();
    run_taking(&mut events, run, &taken, |message| *message != early);
    let fold = letting_go(&events);
    assert!(fold.projection().invalid.is_empty());
    let record = fold
        .message(&early)
        .expect("the early message, just settled");
    assert_eq!(record.consumed_run, Some(run));

    // A message accepted before seventeen that settle in earlier runs, and
    // settling after them, is kept too.
    let queued = ProducerMessageId::new_v7();
    let mut events = vec![accepted(1, queued, owner, "queued", "the fire", None)];
    for _ in 0..17 {
        run_taking(
            &mut events,
            RunId::new_v7(),
            &[ProducerMessageId::new_v7()],
            |_| true,
        );
    }
    let run = RunId::new_v7();
    run_taking(&mut events, run, &[queued], |_| false);
    let fold = letting_go(&events);
    assert!(fold.projection().invalid.is_empty());
    assert_eq!(
        fold.message(&queued)
            .expect("the queued message, just settled")
            .consumed_run,
        Some(run)
    );

    // Once sixteen settled after it, it goes, and its key still answers.
    for _ in 0..16 {
        run_taking(
            &mut events,
            RunId::new_v7(),
            &[ProducerMessageId::new_v7()],
            |_| true,
        );
    }
    let fold = letting_go(&events);
    assert!(
        fold.message(&queued).is_none(),
        "let go once 16 settled after it"
    );
    assert!(fold.projection().messages.len() <= 16);
    let owner_key = match &events[0].payload {
        EventPayload::ProducerMessageAccepted {
            producer_owner,
            idempotency_key,
            ..
        } => (producer_owner.clone(), idempotency_key.clone()),
        _ => unreachable!("the first event is the acceptance"),
    };
    assert_eq!(
        fold.projection().accepted(&owner_key.0, &owner_key.1),
        Some(queued)
    );
}

/// The engine's own keys go once 1024 newer ones settled, so a session that
/// receives mail for ever keeps a bounded `state.json`; those a plugin or a
/// runtime may retry at any time stay, and so do the restart notices'.
#[test]
fn settled_keys_are_bounded_but_for_owners_that_retry_at_any_time() {
    let external = |source: &str| {
        ProducerOwner::external(
            cookie_agent_protocol::ProducerSource::new(source).expect("source"),
            cookie_agent_protocol::ProducerName::new("p").expect("name"),
        )
    };
    let lasting = [external("plugin:ci"), ProducerOwner::Restart {}];
    let cron = external("cron:cron_a1b2c3d4");
    let mail = ProducerOwner::Agent {
        session_id: cookie_agent_protocol::SessionId::new_v7(),
    };
    let mut events: Vec<StoredEvent> = Vec::new();
    let mut take = |sent: &[(ProducerOwner, String)]| {
        let mut ids = Vec::new();
        for (owner, key) in sent {
            let id = ProducerMessageId::new_v7();
            let seq = events.last().map_or(1, |event| event.seq + 1);
            events.push(if matches!(owner, ProducerOwner::Agent { .. }) {
                accepted_hop(seq, id, owner, key, "text", Some(0))
            } else {
                accepted(seq, id, owner.clone(), key, "text", None)
            });
            ids.push(id);
        }
        run_taking(&mut events, RunId::new_v7(), &ids, |_| false);
        ids
    };
    let early = take(&[
        (lasting[0].clone(), "early".into()),
        (lasting[1].clone(), "early".into()),
        (cron.clone(), "early".into()),
        (mail.clone(), "early".into()),
    ]);
    let mut ids = Vec::new();
    for run in 0..70 {
        let sent = (run * 16..(run + 1) * 16).map(|index| (mail.clone(), format!("mail-{index}")));
        ids.extend(take(&sent.collect::<Vec<_>>()));
    }
    let projection = letting_go(&events).projection();
    assert!(projection.invalid.is_empty(), "{:?}", projection.invalid);
    let answer = |owner: &ProducerOwner, key: &str| {
        projection.accepted(owner, &ProducerIdempotencyKey::new(key).expect("key"))
    };
    assert_eq!(answer(&lasting[0], "early"), Some(early[0]));
    assert_eq!(answer(&lasting[1], "early"), Some(early[1]));
    assert_eq!(answer(&cron, "early"), None);
    assert_eq!(answer(&mail, "early"), None);
    // The last run's 16 are still held whole; the 1024 before them answer by key.
    let oldest = ids.len() - super::SETTLED_KEPT - super::KEYS_KEPT;
    assert_eq!(answer(&mail, &format!("mail-{}", oldest - 1)), None);
    for (index, id) in ids.iter().enumerate().skip(oldest) {
        assert_eq!(answer(&mail, &format!("mail-{index}")), Some(*id));
    }
    assert!(projection.agrees_with_whole(&GoalProducerProjection::from_events(&events)));
}

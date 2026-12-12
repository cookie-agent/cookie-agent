use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::*;

fn round_trip<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(value: T) {
    let wire = serde_json::to_value(&value).unwrap();
    assert_eq!(serde_json::from_value::<T>(wire).unwrap(), value);
}

fn strict<T: DeserializeOwned>(value: Value) {
    assert!(serde_json::from_value::<T>(value.clone()).is_ok());
    let mut unknown = value.clone();
    unknown["unexpected"] = json!(true);
    assert!(serde_json::from_value::<T>(unknown).is_err());
    for key in value.as_object().unwrap().keys() {
        let mut missing = value.clone();
        missing.as_object_mut().unwrap().remove(key);
        assert!(
            serde_json::from_value::<T>(missing).is_err(),
            "missing {key}"
        );
    }
}

/// Like [`strict`], for information: an unknown member is ignored.
fn tolerant<T: DeserializeOwned + PartialEq + std::fmt::Debug>(value: Value) {
    let decoded = serde_json::from_value::<T>(value.clone()).unwrap();
    let mut unknown = value.clone();
    unknown["unexpected"] = json!(true);
    assert_eq!(serde_json::from_value::<T>(unknown).unwrap(), decoded);
    for key in value.as_object().unwrap().keys() {
        let mut missing = value.clone();
        missing.as_object_mut().unwrap().remove(key);
        assert!(
            serde_json::from_value::<T>(missing).is_err(),
            "missing {key}"
        );
    }
}

fn stored(payload: EventPayload, run_id: Option<RunId>) -> StoredEvent {
    StoredEvent {
        engine_version: None,
        origin: None,
        session_id: SessionId::new_v7(),
        run_id,
        seq: 2,
        timestamp: jiff::Timestamp::now(),
        payload,
    }
}

fn item() -> GoalItem {
    GoalItem {
        description: "Verify the root's test results".into(),
        status: GoalRequirementStatus::Pending,
    }
}

#[test]
fn session_goal_and_inspection_rpcs_reject_unknown_missing_and_wrong_fields() {
    let session_id = SessionId::new_v7();
    let goal_id = GoalId::new_v7();
    strict::<SessionGoalGetParams>(json!({"session": session_id}));
    tolerant::<SessionGoalGetResult>(json!({"goal": null}));
    strict::<SessionGoalSetParams>(json!({"session": session_id, "objective": "Verify release"}));
    let state = json!({
        "goal_id": goal_id, "objective": "Verify release", "status": "active",
        "requirements": [], "revision": 0, "started_at": "2026-12-11T11:00:00Z",
        "updated_at": "2026-12-11T11:00:00Z",
    });
    tolerant::<GoalState>(state.clone());
    tolerant::<SessionGoalSetResult>(json!({"goal": state}));
    tolerant::<SessionGoalLifecycleResult>(json!({"goal": state}));
    strict::<GoalUpdateResult>(json!({"goal": state}));
    for action in ["pause", "resume", "cancel"] {
        strict::<SessionGoalLifecycleParams>(
            json!({"session": session_id, "goal_id": goal_id, "expected_revision": 0, "action": action}),
        );
    }
    strict::<SessionProducersParams>(json!({"session_id": session_id}));
    tolerant::<SessionProducersResult>(json!({"producers": [], "sources": []}));
    assert!(serde_json::from_value::<SessionGoalLifecycleParams>(json!({"session": session_id, "goal_id": goal_id, "expected_revision": -1, "action": "pause"})).is_err());
    assert!(
        serde_json::from_value::<SessionGoalSetParams>(
            json!({"session": session_id, "objective": "Verify release", "selection": true})
        )
        .is_err()
    );
    assert!(
        serde_json::from_value::<SessionGoalLifecycleParams>(json!({
            "session": session_id,
            "goal_id": goal_id,
            "expected_revision": 0,
            "action": "pause",
            "selection": true,
        }))
        .is_err()
    );
    assert!(
        serde_json::from_value::<SessionGoalSetParams>(
            json!({"session": session_id, "objective": 42})
        )
        .is_err()
    );
    assert!(
        serde_json::from_value::<SessionProducersResult>(json!({"producers": null, "sources": []}))
            .is_err()
    );
}

#[test]
fn goal_rpc_selection_is_optional_nullable_and_round_trips_when_explicit() {
    let session_id = SessionId::new_v7();
    let goal_id = GoalId::new_v7();
    let selection = json!({
        "agent": "primary",
        "model": {"model": "custom.test/model", "variant": null}
    });
    let set_base = json!({"session": session_id, "objective": "Verify release"});
    let lifecycle_base = json!({
        "session": session_id,
        "goal_id": goal_id,
        "expected_revision": 0,
        "action": "pause",
    });

    for value in [set_base.clone(), {
        let mut value = set_base.clone();
        value["selection"] = Value::Null;
        value
    }] {
        let decoded = serde_json::from_value::<SessionGoalSetParams>(value).unwrap();
        assert_eq!(decoded.selection, None);
        assert!(
            serde_json::to_value(decoded)
                .unwrap()
                .get("selection")
                .is_none()
        );
    }
    let mut explicit_set = set_base;
    explicit_set["selection"] = selection.clone();
    let decoded = serde_json::from_value::<SessionGoalSetParams>(explicit_set.clone()).unwrap();
    assert!(decoded.selection.is_some());
    assert_eq!(serde_json::to_value(decoded).unwrap(), explicit_set);

    for value in [lifecycle_base.clone(), {
        let mut value = lifecycle_base.clone();
        value["selection"] = Value::Null;
        value
    }] {
        let decoded = serde_json::from_value::<SessionGoalLifecycleParams>(value).unwrap();
        assert_eq!(decoded.selection, None);
        assert!(
            serde_json::to_value(decoded)
                .unwrap()
                .get("selection")
                .is_none()
        );
    }
    let mut explicit_lifecycle = lifecycle_base;
    explicit_lifecycle["selection"] = selection;
    let decoded =
        serde_json::from_value::<SessionGoalLifecycleParams>(explicit_lifecycle.clone()).unwrap();
    assert!(decoded.selection.is_some());
    assert_eq!(serde_json::to_value(decoded).unwrap(), explicit_lifecycle);

    for schema in [
        serde_json::to_value(schemars::schema_for!(SessionGoalSetParams)).unwrap(),
        serde_json::to_value(schemars::schema_for!(SessionGoalLifecycleParams)).unwrap(),
    ] {
        assert!(schema["properties"].get("selection").is_some());
        assert_eq!(schema["additionalProperties"], false);
        assert!(
            !schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|field| field == "selection")
        );
    }

    for no_selection in [
        json!({
            "type": "goal_activated",
            "goal_id": goal_id,
            "objective": "Verify release",
            "requirements": [],
            "introduced": false,
            "revision": 0,
        }),
        json!({
            "type": "goal_lifecycle_changed",
            "goal_id": goal_id,
            "status": "paused",
            "revision": 1,
        }),
    ] {
        let decoded = serde_json::from_value::<EventPayload>(no_selection).unwrap();
        match &decoded {
            EventPayload::GoalActivated { selection, .. }
            | EventPayload::GoalLifecycleChanged { selection, .. } => {
                assert_eq!(*selection, None);
            }
            _ => unreachable!(),
        }
        assert!(
            serde_json::to_value(decoded)
                .unwrap()
                .get("selection")
                .is_none(),
            "selection stays optional and omission-preserving"
        );
    }
}

#[test]
fn goal_contracts_round_trip_and_preserve_empty_bootstrap() {
    let goal_id = GoalId::new_v7();
    for status in [
        GoalStatus::Active,
        GoalStatus::Paused,
        GoalStatus::Blocked,
        GoalStatus::Completed,
        GoalStatus::Cancelled,
    ] {
        round_trip(GoalState {
            goal_id,
            objective: "Ship the change".into(),
            status,
            requirements: vec![item()],
            revision: 3,
            reason: Some("State details".into()),
            started_at: jiff::Timestamp::UNIX_EPOCH,
            updated_at: jiff::Timestamp::now(),
        });
    }
    for revision in [0, u64::MAX] {
        let event = stored(
            EventPayload::GoalChecklistRevised {
                goal_id,
                requirements: vec![],
                revision,
            },
            None,
        );
        assert!(event.validate().is_ok());
        round_trip(event);
    }
    strict::<GoalGetParams>(json!({}));
    strict::<GoalGetResult>(json!({"goal": null}));
    tolerant::<GoalItem>(serde_json::to_value(item()).unwrap());
    round_trip(GoalUpdateParams {
        requirements: Some(vec![item(), item()]),
        status: Some(GoalUpdateStatus::Blocked),
        reason: Some("Need access".into()),
    });
    round_trip(GoalUpdateParams::default());
    round_trip(GoalSetParams {
        objective: "Ship".into(),
        requirements: None,
    });
    for action in ["set", "complete", "completed", "active", "stop"] {
        assert!(serde_json::from_value::<GoalLifecycleAction>(json!(action)).is_err());
    }
    assert!(serde_json::from_value::<GoalUpdateParams>(json!({"status":"cancelled"})).is_err());
    // A status from a newer build reads as cancelled, which allows no change.
    assert_eq!(
        serde_json::from_value::<GoalStatus>(json!("future_status")).unwrap(),
        GoalStatus::Cancelled
    );
}

#[test]
fn durable_goal_and_message_events_round_trip_with_correct_run_scope() {
    let goal_id = GoalId::new_v7();
    let message_id = ProducerMessageId::new_v7();
    let reminder = GoalReminderIdentity {
        goal_id,
        revision: 2,
        kind: GoalReminderKind::Started,
    };
    for payload in [
        EventPayload::GoalActivated {
            goal_id,
            objective: "Ship the change".into(),
            requirements: vec![],
            introduced: false,
            revision: 0,
            selection: None,
        },
        EventPayload::GoalChecklistRevised {
            goal_id,
            requirements: vec![item()],
            revision: 1,
        },
        EventPayload::GoalLifecycleChanged {
            goal_id,
            status: GoalStatus::Paused,
            requirements: None,
            reason: None,
            revision: 2,
            selection: None,
        },
        EventPayload::ProducerMessageAccepted {
            message_id,
            producer_owner: ProducerOwner::Goal { goal_id },
            mode: ProducerDeliveryMode::Queue,
            idempotency_key: ProducerIdempotencyKey::new("attempt-1").unwrap(),
            description: SafeDisplayText::new("Goal reminder: Ship the change").unwrap(),
            body: "Ship the change\n[ ] Verify the root's test results\nrevision: 2".into(),
            reminder: Some(reminder),
            agent_hop: None,
            retained_output: None,
        },
        EventPayload::ProducerMessageDiscarded {
            message_id,
            reminder: Some(reminder),
            producer_owner: ProducerOwner::Goal { goal_id },
        },
    ] {
        let event = stored(payload, None);
        assert!(event.validate().is_ok());
        round_trip(event);
    }
    let run_id = RunId::new_v7();
    for payload in [
        EventPayload::ProducerMessageAdmitted { message_id },
        EventPayload::ProducerMessagesClaimed {
            message_ids: vec![message_id],
        },
        EventPayload::ProducerMessagesReleased { claim_seq: 3 },
        EventPayload::ProducerMessageConsumed { message_id, run_id },
    ] {
        assert_eq!(
            stored(payload.clone(), None).validate(),
            Err(EventSchemaError::MissingRunId)
        );
        round_trip(stored(payload, Some(run_id)));
    }
    assert_eq!(
        stored(
            EventPayload::ProducerMessageConsumed { message_id, run_id },
            Some(RunId::new_v7())
        )
        .validate(),
        Err(EventSchemaError::InvalidProducerMessage)
    );
}

#[test]
fn producer_claim_and_discard_writer_validation_is_strict() {
    let message_id = ProducerMessageId::new_v7();
    let owner = ProducerOwner::external(
        crate::ProducerSource::plugin("issues").unwrap(),
        crate::ProducerName::default_name(),
    );
    let real_discard = EventPayload::ProducerMessageDiscarded {
        message_id,
        reminder: None,
        producer_owner: owner.clone(),
    };
    let wire = serde_json::to_value(&real_discard).unwrap();
    assert!(wire.get("reminder").is_none());
    assert!(stored(real_discard, None).validate().is_ok());

    // A discard always names its owner.
    let ownerless = json!({
        "type": "producer_message_discarded",
        "message_id": message_id,
        "reminder": {"goal_id": GoalId::new_v7(), "revision": 4, "kind": "continuation"}
    });
    assert!(serde_json::from_value::<EventPayload>(ownerless).is_err());

    let run_id = RunId::new_v7();
    for payload in [
        EventPayload::ProducerMessagesClaimed {
            message_ids: Vec::new(),
        },
        EventPayload::ProducerMessagesClaimed {
            message_ids: vec![message_id, message_id],
        },
        EventPayload::ProducerMessagesReleased { claim_seq: 0 },
    ] {
        assert_eq!(
            stored(payload, Some(run_id)).validate(),
            Err(EventSchemaError::InvalidProducerMessage)
        );
    }
}

#[test]
fn goal_event_writer_rejects_blank_text_but_allows_duplicate_descriptions() {
    let goal_id = GoalId::new_v7();
    for payload in [
        EventPayload::GoalActivated {
            goal_id,
            objective: " \n".into(),
            requirements: vec![],
            introduced: false,
            revision: 0,
            selection: None,
        },
        EventPayload::GoalChecklistRevised {
            goal_id,
            requirements: vec![GoalItem {
                description: " ".into(),
                ..item()
            }],
            revision: 1,
        },
    ] {
        assert_eq!(
            stored(payload, None).validate(),
            Err(EventSchemaError::InvalidGoalEvent)
        );
    }
    let event = stored(
        EventPayload::GoalChecklistRevised {
            goal_id,
            requirements: vec![item(), item()],
            revision: 1,
        },
        None,
    );
    assert!(event.validate().is_ok());
    round_trip(event);
}

#[test]
fn goal_update_schema_and_arguments_have_only_the_current_fields() {
    use crate::strict::{CommandDecodeError, decode_command};

    let schema = serde_json::to_value(schemars::schema_for!(GoalUpdateParams)).unwrap();
    assert_eq!(schema["properties"].as_object().unwrap().len(), 3);
    assert!(schema.get("required").is_none());
    for field in ["items", "goal_id", "id", "expected_revision"] {
        let mut arguments = json!({});
        arguments[field] = json!(GoalId::new_v7());
        assert!(matches!(decode_command::<GoalUpdateParams>(arguments),
            Err(CommandDecodeError::UnknownField { field: actual, .. }) if actual == field));
    }
    let item_schema = &schema["$defs"]["GoalItem"];
    assert_eq!(item_schema["required"], json!(["description", "status"]));
    assert_eq!(
        schema["$defs"]["GoalRequirementStatus"]["enum"],
        json!(["pending", "in_progress", "completed"])
    );
    assert!(item_schema.get("additionalProperties").is_none());
    for field in ["id", "finished"] {
        let mut requirement = json!({"description":"Verify","status":"pending"});
        requirement[field] = json!(true);
        assert!(serde_json::from_value::<GoalItem>(requirement.clone()).is_ok());
        assert!(matches!(
            decode_command::<GoalUpdateParams>(json!({"requirements":[requirement]})),
            Err(CommandDecodeError::UnknownField { field: actual, .. }) if actual == format!("requirements[0].{field}")
        ));
    }
    for invalid in ["future", "unknown", "active"] {
        let requirements = json!([{"description":"Verify","status":invalid}]);
        assert!(
            matches!(decode_command::<GoalUpdateParams>(json!({"requirements":requirements})),
            Err(CommandDecodeError::UnknownVariant { field, .. }) if field == "requirements[0].status")
        );
        assert!(
            matches!(decode_command::<GoalSetParams>(json!({"objective":"Ship","requirements":requirements})),
            Err(CommandDecodeError::UnknownVariant { field, .. }) if field == "requirements[0].status")
        );
    }
}

#[test]
fn unknown_requirement_values_are_tolerated_in_event_history() {
    let goal_id = GoalId::new_v7();
    let item = json!({"extra":true,"description":"Verify","status":"future_status"});
    let revised = json!({"type":"goal_checklist_revised","goal_id":goal_id,"revision":7,"requirements":[item]});
    let EventPayload::GoalChecklistRevised { requirements, .. } =
        serde_json::from_value::<EventPayload>(revised.clone()).unwrap()
    else {
        panic!("checklist revision");
    };
    assert_eq!(requirements[0].description, "Verify");
    assert_eq!(requirements[0].status, GoalRequirementStatus::Unknown);
    assert!(
        deserialize_event_payload_best_effort(&revised)
            .unwrap()
            .degraded_fields
            .is_empty()
    );
}

#[test]
fn producer_identity_and_send_contracts_are_strict() {
    let session_id = SessionId::new_v7();
    let producer_id = ProducerId::new_v7();
    strict::<ProducerRegisterParams>(json!({"session_id":session_id,"name":"ci-watcher"}));
    for name in [
        json!(null),
        json!(""),
        json!("CI"),
        json!("-ci"),
        json!("a".repeat(65)),
    ] {
        assert!(
            serde_json::from_value::<ProducerRegisterParams>(
                json!({"session_id":session_id,"name":name})
            )
            .is_err(),
            "{name}"
        );
    }
    tolerant::<ProducerRegisterResult>(json!({"producer_id":producer_id}));
    strict::<ProducerUnregisterParams>(json!({"session_id":session_id,"producer_id":producer_id}));
    tolerant::<ProducerUnregisterResult>(json!({}));
    tolerant::<ProducerSendResult>(json!({"message_id":ProducerMessageId::new_v7()}));
    for mode in [ProducerDeliveryMode::Steer, ProducerDeliveryMode::Queue] {
        let send = ProducerSendParams {
            session_id,
            producer_id,
            mode,
            idempotency_key: ProducerIdempotencyKey::new("external-job:42").unwrap(),
            description: SafeDisplayText::new("External job completed").unwrap(),
            body: "Result\ncomplete".into(),
        };
        let value = serde_json::to_value(&send).unwrap();
        strict::<ProducerSendParams>(value.clone());
        round_trip(send);
        let mut missing = value.clone();
        missing.as_object_mut().unwrap().remove("description");
        assert!(serde_json::from_value::<ProducerSendParams>(missing).is_err());
        for description in [
            "".into(),
            "   ".into(),
            "\u{2003}".into(),
            "bad\ntext".into(),
            "x".repeat(1025),
            "\u{e9}".repeat(513),
        ] {
            let mut invalid = value.clone();
            invalid["description"] = json!(description);
            assert!(serde_json::from_value::<ProducerSendParams>(invalid).is_err());
        }
        let mut boundary = value.clone();
        boundary["description"] = json!("x".repeat(1024));
        assert!(serde_json::from_value::<ProducerSendParams>(boundary).is_ok());
        for field in ["producer_owner", "connection_epoch", "reminder", "priority"] {
            let mut forged = value.clone();
            forged[field] = json!("forged");
            assert!(serde_json::from_value::<ProducerSendParams>(forged).is_err());
        }
        let mut wrong = value;
        wrong["mode"] = json!("immediate");
        assert!(serde_json::from_value::<ProducerSendParams>(wrong).is_err());
    }
    for owner in [
        ProducerOwner::external(
            crate::ProducerSource::plugin("issues").unwrap(),
            crate::ProducerName::default_name(),
        ),
        ProducerOwner::Delegation {
            invocation_id: InvocationId::new_v7(),
        },
        ProducerOwner::Goal {
            goal_id: GoalId::new_v7(),
        },
        ProducerOwner::GoalControl {
            goal_id: GoalId::new_v7(),
        },
        ProducerOwner::Agent {
            session_id: SessionId::new_v7(),
        },
    ] {
        tolerant::<ProducerOwner>(serde_json::to_value(&owner).unwrap());
        round_trip(ProducerRegistration {
            producer_id,
            producer_owner: owner,
            session_id,
            age_ms: 0,
        });
    }
    assert_eq!(
        serde_json::to_value(ProducerOwner::Agent {
            session_id: SessionId::new_v7(),
        })
        .unwrap()["type"],
        "agent"
    );
    for malformed in [
        serde_json::json!({"type": "agent"}),
        serde_json::json!({"type": "agent", "session_id": "not-a-uuid"}),
    ] {
        assert!(serde_json::from_value::<ProducerOwner>(malformed).is_err());
    }
    for value in ["", "bad\nkey"] {
        assert!(ProducerIdempotencyKey::new(value).is_err());
    }
    assert!(ProducerIdempotencyKey::new("k".repeat(256)).is_ok());
    assert!(ProducerIdempotencyKey::new("k".repeat(257)).is_err());
    assert!(serde_json::from_value::<ProducerId>(json!("not-a-uuid")).is_err());
    assert!(serde_json::from_value::<GoalId>(json!("old-goal")).is_err());
}

#[test]
fn goal_control_messages_are_real_steers_not_reminders() {
    let goal_id = GoalId::new_v7();
    let mut payload = EventPayload::ProducerMessageAccepted {
        message_id: ProducerMessageId::new_v7(),
        producer_owner: ProducerOwner::GoalControl { goal_id },
        mode: ProducerDeliveryMode::Steer,
        idempotency_key: ProducerIdempotencyKey::new("goal-control:1").unwrap(),
        description: SafeDisplayText::new("Goal paused: Verify tests").unwrap(),
        body: "The goal was paused by the user.".into(),
        reminder: None,
        agent_hop: None,
        retained_output: None,
    };
    let event = stored(payload.clone(), None);
    assert!(event.validate().is_ok());
    round_trip(event);
    assert_eq!(
        serde_json::to_value(&payload).unwrap()["producer_owner"]["type"],
        "goal_control"
    );
    if let EventPayload::ProducerMessageAccepted { reminder, .. } = &mut payload {
        *reminder = Some(GoalReminderIdentity {
            goal_id,
            revision: 1,
            kind: GoalReminderKind::Continuation,
        });
    }
    assert_eq!(
        stored(payload, None).validate(),
        Err(EventSchemaError::InvalidProducerMessage)
    );
}

#[test]
fn reminder_kind_round_trips_and_is_required() {
    for kind in [GoalReminderKind::Started, GoalReminderKind::Continuation] {
        let goal_id = GoalId::new_v7();
        let payload = EventPayload::ProducerMessageAccepted {
            message_id: ProducerMessageId::new_v7(),
            producer_owner: ProducerOwner::Goal { goal_id },
            mode: ProducerDeliveryMode::Queue,
            idempotency_key: ProducerIdempotencyKey::new("reminder-kind").unwrap(),
            description: SafeDisplayText::new("Goal reminder: Verify tests").unwrap(),
            body: "goal reminder".into(),
            reminder: Some(GoalReminderIdentity {
                goal_id,
                revision: 0,
                kind,
            }),
            agent_hop: None,
            retained_output: None,
        };
        assert!(stored(payload.clone(), None).validate().is_ok());
        round_trip(payload.clone());
        let mut wire = serde_json::to_value(payload).unwrap();
        assert_eq!(
            wire["reminder"]["kind"],
            match kind {
                GoalReminderKind::Started => "started",
                GoalReminderKind::Continuation => "continuation",
            }
        );
        wire["reminder"].as_object_mut().unwrap().remove("kind");
        assert!(serde_json::from_value::<EventPayload>(wire).is_err());
    }
}

#[test]
fn producer_description_round_trips_and_legacy_events_default_to_empty() {
    let payload = EventPayload::ProducerMessageAccepted {
        message_id: ProducerMessageId::new_v7(),
        producer_owner: ProducerOwner::external(
            crate::ProducerSource::plugin("jobs").unwrap(),
            crate::ProducerName::default_name(),
        ),
        mode: ProducerDeliveryMode::Queue,
        idempotency_key: ProducerIdempotencyKey::new("legacy-description").unwrap(),
        description: SafeDisplayText::new("External work completed").unwrap(),
        body: "Full model-facing result\nwith details".into(),
        reminder: None,
        agent_hop: None,
        retained_output: None,
    };
    round_trip(payload.clone());
    let mut wire = serde_json::to_value(payload).unwrap();
    wire.as_object_mut().unwrap().remove("description");
    let recovered = deserialize_event_payload_best_effort(&wire).unwrap();
    assert!(recovered.degraded_fields.is_empty());
    assert!(stored(recovered.payload.clone(), None).validate().is_ok());
    assert!(matches!(
        &recovered.payload,
        EventPayload::ProducerMessageAccepted { description, body, .. }
            if description.as_str().is_empty() && body.as_plain_text() == "Full model-facing result\nwith details"
    ));
    round_trip(recovered.payload);
    let strict: EventPayload = serde_json::from_value(wire).unwrap();
    assert!(
        matches!(strict, EventPayload::ProducerMessageAccepted { description, .. } if description.as_str().is_empty())
    );
}

#[test]
fn reminder_metadata_is_not_send_identity_and_is_best_effort_on_read() {
    let goal_id = GoalId::new_v7();
    let reminder = GoalReminderIdentity {
        goal_id,
        revision: 7,
        kind: GoalReminderKind::Continuation,
    };
    let make = |message_id, key: &str| EventPayload::ProducerMessageAccepted {
        message_id,
        producer_owner: ProducerOwner::Goal { goal_id },
        mode: ProducerDeliveryMode::Queue,
        idempotency_key: ProducerIdempotencyKey::new(key).unwrap(),
        description: SafeDisplayText::new("Goal reminder: Establish checklist").unwrap(),
        body: "Establish checklist".into(),
        reminder: Some(reminder),
        agent_hop: None,
        retained_output: None,
    };
    let first = make(ProducerMessageId::new_v7(), "continuation-1");
    let second = make(ProducerMessageId::new_v7(), "continuation-2");
    assert_ne!(first, second);
    round_trip(stored(first.clone(), None));
    round_trip(stored(second, None));
    let mut wire = serde_json::to_value(first).unwrap();
    wire["producer_owner"] = json!({"type":"external","source":"plugin:issues","name":"default"});
    let forged = serde_json::from_value::<EventPayload>(wire.clone()).unwrap();
    assert_eq!(
        stored(forged, None).validate(),
        Err(EventSchemaError::InvalidProducerMessage)
    );
    wire.as_object_mut().unwrap().remove("reminder");
    assert!(
        stored(serde_json::from_value(wire.clone()).unwrap(), None)
            .validate()
            .is_ok()
    );
    wire["reminder"] = json!(42);
    let recovered = deserialize_event_payload_best_effort(&wire).unwrap();
    assert!(!recovered.degraded_fields.is_empty());
    assert!(matches!(
        recovered.payload,
        EventPayload::ProducerMessageAccepted { reminder: None, .. }
    ));
    wire.as_object_mut().unwrap().remove("message_id");
    assert!(deserialize_event_payload_best_effort(&wire).is_err());
}

#[test]
fn recovery_handshake_has_only_explicit_completion_outcomes() {
    tolerant::<RecoveryStartParams>(json!({}));
    let notification = serde_json::to_value(extension_recovery_start_notification()).unwrap();
    assert_eq!(
        notification,
        json!({"jsonrpc": "2.0", "method": "producer/recovery/start", "params": {}})
    );
    assert!(serde_json::from_value::<Request>(notification).is_err());
    let schema_names = json_schema_documents()
        .into_iter()
        .map(|(name, _)| name)
        .collect::<Vec<_>>();
    let has = |name: &str| schema_names.iter().any(|schema| schema == name);
    assert!(has("RecoveryStartParams.schema.json"));
    assert!(!has("ExtensionRecoveryParams.schema.json"));
    assert!(!has("ExtensionRecoveryResult.schema.json"));
    tolerant::<RecoveryCompleteResult>(json!({}));
    for outcome in [
        json!({"status":"ready"}),
        json!({"status":"failed","message":"external state unavailable"}),
    ] {
        strict::<RecoveryCompleteParams>(json!({"outcome":outcome}));
        assert!(
            serde_json::from_value::<RecoveryCompleteParams>(
                json!({"outcome":outcome,"connection_epoch":1})
            )
            .is_err()
        );
    }
    for status in ["starting", "disabled", "complete"] {
        assert!(
            serde_json::from_value::<RecoveryCompleteParams>(json!({"outcome":{"status":status}}))
                .is_err()
        );
    }
    for status in [
        ProducerSourceStatus::Starting,
        ProducerSourceStatus::Ready,
        ProducerSourceStatus::Failed,
        ProducerSourceStatus::Disabled,
    ] {
        round_trip(ProducerSourceState {
            source: crate::ProducerSource::plugin("issues").unwrap(),
            status,
        });
    }
    let params = ExtensionInitializeParams {
        protocol_version: PLUGIN_PROTOCOL_VERSION,
        engine_version: "phase1".into(),
        features: vec![FEATURE_PRODUCER_MESSAGING.into()],
        interception_timeout_ms: 2_000,
        ui_base_url: None,
        settings: None,
    };
    let wire = serde_json::to_value(&params).unwrap();
    assert_eq!(
        wire["protocol_version"],
        json!(PLUGIN_PROTOCOL_VERSION.to_string())
    );
    assert_eq!(wire["features"], json!(["producer_messaging"]));
    round_trip(params);
    tolerant::<ExtensionPluginCapabilities>(
        json!({"producer_messaging":false,"subscribe_events":[],"subscribe_bus":false,"publish_bus":false,"intercept":[]}),
    );
}

#[test]
fn background_job_messages_carry_validated_retained_output() {
    let tool_call_id = ToolCallId::new_v7();
    let reference = |digest: char| ArtifactReference {
        uri: format!("artifact://sha256/{}", digest.to_string().repeat(64)),
    };
    let payload = EventPayload::ProducerMessageAccepted {
        message_id: ProducerMessageId::new_v7(),
        producer_owner: ProducerOwner::Tool { tool_call_id },
        mode: ProducerDeliveryMode::Steer,
        idempotency_key: ProducerIdempotencyKey::new("background-completion").unwrap(),
        description: SafeDisplayText::new("Background: bash exited with code 0: make").unwrap(),
        body: "<background_notification>\nStatus: done\n</background_notification>".into(),
        reminder: None,
        agent_hop: None,
        retained_output: Some(RetainedToolOutput {
            reference: Some(reference('a')),
            streams: vec![RetainedToolStream {
                name: Some("stdout".into()),
                reference: Some(reference('b')),
                sha256: Some(Sha256Digest::new("b".repeat(64)).unwrap()),
                byte_length: 5,
                line_count: 1,
                truncated: false,
                next_offset: None,
                dropped_bytes: 0,
            }],
            incomplete: false,
        }),
    };
    let event = stored(payload.clone(), None);
    assert!(event.validate().is_ok());
    round_trip(event);
    let wire = serde_json::to_value(&payload).unwrap();
    assert_eq!(
        wire["producer_owner"],
        json!({"type": "tool", "tool_call_id": tool_call_id})
    );
    let retained = |change: fn(&mut RetainedToolOutput)| {
        let mut payload = payload.clone();
        if let EventPayload::ProducerMessageAccepted {
            retained_output: Some(retained),
            ..
        } = &mut payload
        {
            change(retained);
        }
        stored(payload, None).validate()
    };
    // Output that fit inline has no artifacts at all.
    assert!(
        retained(|retained| {
            retained.reference = None;
            retained.streams[0].reference = None;
            retained.streams[0].sha256 = None;
        })
        .is_ok()
    );
    assert_eq!(
        retained(|retained| retained.streams[0].sha256 = None),
        Err(EventSchemaError::InvalidArtifactReference)
    );
    assert_eq!(
        retained(|retained| retained.streams.clear()),
        Err(EventSchemaError::ToolOutputTooLarge)
    );
}

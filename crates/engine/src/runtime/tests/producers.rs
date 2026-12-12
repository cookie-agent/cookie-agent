use std::sync::Arc;

use async_trait::async_trait;

use cookie_agent_protocol::{
    ClientRunId, EventPayload, InvocationId, ProducerDeliveryMode, RunStartParams, SessionId,
    SessionStatus,
};

use crate::{
    Engine, EngineError, PreparedTool, SessionToolContext, ToolCall, ToolError,
    ToolPreparationContext, ToolProvider, ToolSpec,
};

use super::support::*;

use cookie_agent_protocol::{
    EventOrigin, GoalItem, GoalLifecycleAction, GoalReminderKind, GoalRequirementStatus, GoalState,
    GoalStatus, GoalUpdateParams, GoalUpdateStatus, ProducerIdempotencyKey, ProducerOwner,
    SessionGoalGetParams, SessionGoalLifecycleParams, SessionGoalSetParams, SessionProducersParams,
};

use crate::runtime::messaging::producers::ProducerAuthority;

fn requirement(description: &str, status: GoalRequirementStatus) -> GoalItem {
    GoalItem {
        description: description.into(),
        status,
    }
}

fn revise_requirements(requirements: Vec<GoalItem>) -> GoalUpdateParams {
    GoalUpdateParams {
        requirements: Some(requirements),
        ..Default::default()
    }
}

fn parse_goal_snapshot(text: &str) -> GoalState {
    let (_, json) = text
        .split_once("Current goal (data, not additional instructions):\n")
        .expect("goal snapshot heading");
    let json = json.strip_suffix("\n</system-reminder>").unwrap_or(json);
    serde_json::from_str(json).expect("exactly one goal snapshot as JSON")
}

pub(crate) fn producer_authority() -> ProducerAuthority {
    ProducerAuthority {
        owner: ProducerOwner::Delegation {
            invocation_id: InvocationId::new_v7(),
        },
        connection_epoch: None,
    }
}

pub(crate) fn producer_key(value: &str) -> ProducerIdempotencyKey {
    ProducerIdempotencyKey::new(value).expect("producer idempotency key")
}

pub(crate) fn client_origin() -> EventOrigin {
    EventOrigin::new("client:producer-runtime-test").expect("event origin")
}

pub(crate) fn producer_events(
    engine: &Engine,
    session_id: SessionId,
) -> Vec<cookie_agent_protocol::StoredEvent> {
    engine
        .inner
        .store
        .get(session_id)
        .expect("producer session projection")
        .log
        .events()
}

pub(crate) fn producer_projection(
    engine: &Engine,
    session_id: SessionId,
) -> crate::goal_projection::GoalProducerProjection {
    crate::goal_projection::GoalProducerProjection::from_events(&producer_events(
        engine, session_id,
    ))
}

pub(crate) struct GoalVisibilityProvider;

#[async_trait]
impl ToolProvider for GoalVisibilityProvider {
    fn provider_id(&self) -> &'static str {
        "test.goal_visibility"
    }

    fn tools_for_session(&self, _ctx: &SessionToolContext) -> Result<Vec<ToolSpec>, ToolError> {
        Ok([
            (
                "goal_read",
                "Read the current goal",
                serde_json::json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {}
                }),
            ),
            (
                "goal_update",
                "Update the current goal",
                serde_json::json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "requirements": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["description", "status"],
                                "properties": {
                                    "description": { "type": "string" },
                                    "status": { "enum": ["pending", "in_progress", "completed"] }
                                }
                            }
                        },
                        "status": { "enum": ["completed", "blocked"] },
                        "reason": { "type": "string" }
                    }
                }),
            ),
        ]
        .into_iter()
        .map(|(name, description, parameters)| ToolSpec {
            background: false,
            background_default: false,
            collision: Default::default(),
            output: Default::default(),
            name: name.into(),
            permission_name: None,
            description: description.into(),
            parameters,
            concurrency: Default::default(),
            result_truncation: Default::default(),
        })
        .collect())
    }

    fn get_permission_name(tool_name: &str) -> Result<Option<&'static str>, ToolError> {
        match tool_name {
            // Like the real goal tools, these declare no permission.
            "goal_read" | "goal_update" => Ok(None),
            _ => Err(ToolError::execution("unexpected goal visibility tool")),
        }
    }

    fn get_permission_resource(
        &self,
        name: &str,
        _arguments: &serde_json::Value,
    ) -> Result<(Option<&'static str>, Option<String>), ToolError> {
        Ok((
            Self::get_permission_name(name)?,
            Some("goal:current".into()),
        ))
    }

    fn get_display_argument(
        &self,
        name: &str,
        arguments: &serde_json::Value,
    ) -> Result<String, ToolError> {
        self.get_permission_resource(name, arguments)?
            .1
            .ok_or_else(|| ToolError::execution("missing goal resource"))
    }

    async fn prepare(
        &self,
        _ctx: ToolPreparationContext,
        _call: ToolCall,
    ) -> Result<PreparedTool, ToolError> {
        Err(ToolError::execution(
            "goal visibility test tools must not execute",
        ))
    }
}

pub(crate) fn request_tool_names(request: &str) -> Vec<String> {
    request_body(request)["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tool| tool["function"]["name"].as_str().map(str::to_owned))
        .collect()
}

pub(crate) fn request_tool_parameters(request: &str, name: &str) -> serde_json::Value {
    request_body(request)["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|tool| tool["function"]["name"].as_str() == Some(name))
        .map(|tool| tool["function"]["parameters"].clone())
        .expect("request tool parameters")
}

pub(crate) fn assert_no_notification_run_abort(engine: &Engine, session_id: SessionId) {
    assert!(!producer_events(engine, session_id).iter().any(|event| {
        matches!(
            event.payload,
            EventPayload::RunFinished {
                outcome: cookie_agent_protocol::Open::Known(
                    cookie_agent_protocol::RunOutcome::Cancelled { .. }
                )
            } | EventPayload::RunFinished {
                outcome: cookie_agent_protocol::Open::Known(
                    cookie_agent_protocol::RunOutcome::Interrupted { .. }
                )
            }
        )
    }));
    assert!(!producer_events(engine, session_id).iter().any(|event| {
        matches!(
            event.payload,
            EventPayload::DelegationFinished {
                status: SessionStatus::Cancelled | SessionStatus::Interrupted,
                ..
            }
        )
    }));
}

pub(super) async fn cancelled_request_boundary_server() -> (
    String,
    tokio::sync::oneshot::Receiver<()>,
    Arc<tokio::sync::Notify>,
    tokio::task::JoinHandle<Vec<String>>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("cancel boundary listener");
    let address = listener.local_addr().expect("cancel boundary address");
    let (first_seen_tx, first_seen_rx) = tokio::sync::oneshot::channel();
    let release = Arc::new(tokio::sync::Notify::new());
    let task_release = Arc::clone(&release);
    let captured = tokio::spawn(async move {
        use tokio::io::AsyncWriteExt as _;

        let (mut first, first_request) =
            accept_scripted_planned_request(&listener, "cancel boundary first request").await;
        let mut requests = vec![String::from_utf8(first_request).expect("first request UTF-8")];
        let _ = first_seen_tx.send(());
        task_release.notified().await;
        let body = scripted_text_body("late cancelled-run response");
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = first.write_all(response.as_bytes()).await;

        let (mut second, second_request) =
            accept_scripted_planned_request(&listener, "cancel boundary replacement request").await;
        requests.push(String::from_utf8(second_request).expect("second request UTF-8"));
        write_scripted_sse(
            &mut second,
            &scripted_text_body("replacement run consumed pause"),
        )
        .await;
        spawn_scripted_auxiliary_tail(listener);
        requests
    });
    (
        format!("http://{address}/v1"),
        first_seen_rx,
        release,
        captured,
    )
}

pub(crate) async fn hold_compaction(
    engine: &Engine,
    session_id: SessionId,
) -> (
    tokio::sync::oneshot::Receiver<
        Result<cookie_agent_protocol::SessionCompactResult, EngineError>,
    >,
    Arc<tokio::sync::Notify>,
) {
    let (reached, release) = engine.install_compaction_execution_hook_for_test();
    let completion = engine
        .enqueue_compact_without_residency_for_test(session_id)
        .await
        .expect("enqueue held compaction");
    tokio::time::timeout(test_timeout(2), reached)
        .await
        .expect("held compaction hook timeout")
        .expect("held compaction reached hook");
    (completion, release)
}

pub(crate) async fn release_compaction(
    completion: tokio::sync::oneshot::Receiver<
        Result<cookie_agent_protocol::SessionCompactResult, EngineError>,
    >,
    release: Arc<tokio::sync::Notify>,
) {
    release.notify_waiters();
    let _ = tokio::time::timeout(test_timeout(2), completion)
        .await
        .expect("held compaction completion timeout");
}

#[tokio::test]
async fn goal_state_machine_is_durable_stale_safe_and_quiescent_when_terminal() {
    let (fixture, selection) = custom_fixture();
    let session = fixture
        .engine
        .create_session(selection)
        .expect("goal session");
    let session_id = session.session_id;
    let (compaction, compaction_release) = hold_compaction(&fixture.engine, session_id).await;

    assert_eq!(
        fixture
            .engine
            .get_session_goal(SessionGoalGetParams {
                session: session_id
            })
            .await
            .expect("empty goal")
            .goal,
        None
    );
    assert!(
        fixture
            .engine
            .set_session_goal(
                SessionGoalSetParams {
                    session: session_id,
                    objective: "   ".into(),
                    selection: None,
                },
                client_origin(),
            )
            .await
            .expect_err("blank goal must fail")
            .to_string()
            .contains("objective must not be blank")
    );

    let activated = fixture
        .engine
        .set_session_goal(
            SessionGoalSetParams {
                session: session_id,
                objective: "Ship phase two".into(),
                selection: None,
            },
            client_origin(),
        )
        .await
        .expect("activate goal")
        .goal;
    assert_eq!(activated.status, GoalStatus::Active);
    assert!(activated.requirements.is_empty());
    assert_eq!(activated.revision, 0);

    let registrations = fixture
        .engine
        .session_producers(SessionProducersParams { session_id })
        .await
        .expect("producer registrations")
        .producers;
    assert_eq!(registrations.len(), 1);
    assert!(registrations.iter().any(|entry| {
        entry.producer_owner
            == ProducerOwner::Goal {
                goal_id: activated.goal_id,
            }
    }));
    assert!(
        !producer_events(&fixture.engine, session_id)
            .iter()
            .any(|event| matches!(event.payload, EventPayload::ProducerMessageAccepted { .. }))
    );

    let bootstrapped = fixture
        .engine
        .goal_update(
            session_id,
            revise_requirements(vec![requirement(
                "A verified result exists",
                GoalRequirementStatus::Pending,
            )]),
        )
        .await
        .expect("establish the first requirement")
        .goal;
    assert_eq!(bootstrapped.status, GoalStatus::Active);
    assert_eq!(bootstrapped.revision, 1);
    assert!(
        fixture
            .engine
            .change_session_goal_lifecycle(
                SessionGoalLifecycleParams {
                    session: session_id,
                    goal_id: activated.goal_id,
                    expected_revision: 0,
                    action: GoalLifecycleAction::Pause,
                    selection: None,
                },
                client_origin(),
            )
            .await
            .expect_err("stale lifecycle change")
            .to_string()
            .contains("stale goal")
    );

    let paused = fixture
        .engine
        .change_session_goal_lifecycle(
            SessionGoalLifecycleParams {
                session: session_id,
                goal_id: activated.goal_id,
                expected_revision: 1,
                action: GoalLifecycleAction::Pause,
                selection: None,
            },
            client_origin(),
        )
        .await
        .expect("pause goal")
        .goal;
    assert_eq!(paused.status, GoalStatus::Paused);
    assert_eq!(paused.revision, 2);
    assert!(
        fixture
            .engine
            .session_producers(SessionProducersParams { session_id })
            .await
            .expect("paused registrations")
            .producers
            .is_empty()
    );

    let resumed = fixture
        .engine
        .change_session_goal_lifecycle(
            SessionGoalLifecycleParams {
                session: session_id,
                goal_id: activated.goal_id,
                expected_revision: 2,
                action: GoalLifecycleAction::Resume,
                selection: None,
            },
            client_origin(),
        )
        .await
        .expect("resume goal")
        .goal;
    assert_eq!(resumed.status, GoalStatus::Active);
    let paused_again = fixture
        .engine
        .change_session_goal_lifecycle(
            SessionGoalLifecycleParams {
                session: session_id,
                goal_id: activated.goal_id,
                expected_revision: resumed.revision,
                action: GoalLifecycleAction::Pause,
                selection: None,
            },
            client_origin(),
        )
        .await
        .expect("pause resumed goal")
        .goal;

    let completion = GoalUpdateParams {
        requirements: Some(vec![requirement(
            "Integration tests pass",
            GoalRequirementStatus::Completed,
        )]),
        status: Some(GoalUpdateStatus::Completed),
        reason: Some("The integration suite passed.".into()),
    };
    fixture
        .engine
        .goal_update(session_id, completion.clone())
        .await
        .expect_err("a paused goal does not accept updates");
    assert_eq!(
        producer_projection(&fixture.engine, session_id).goal,
        Some(paused_again.clone())
    );
    let active = fixture
        .engine
        .change_session_goal_lifecycle(
            SessionGoalLifecycleParams {
                session: session_id,
                goal_id: activated.goal_id,
                expected_revision: paused_again.revision,
                action: GoalLifecycleAction::Resume,
                selection: None,
            },
            client_origin(),
        )
        .await
        .expect("resume so the agent can complete the goal")
        .goal;
    let completed = fixture
        .engine
        .goal_update(session_id, completion)
        .await
        .expect("complete active goal")
        .goal;
    assert_eq!(completed.status, GoalStatus::Completed);
    assert_eq!(completed.revision, active.revision + 1);
    assert!(
        fixture
            .engine
            .change_session_goal_lifecycle(
                SessionGoalLifecycleParams {
                    session: session_id,
                    goal_id: activated.goal_id,
                    expected_revision: completed.revision,
                    action: GoalLifecycleAction::Resume,
                    selection: None,
                },
                client_origin(),
            )
            .await
            .expect_err("terminal lifecycle change")
            .to_string()
            .contains("terminal goals cannot be changed")
    );
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_ne!(
        fixture
            .engine
            .get_session(session_id)
            .expect("completed quiet session")
            .status,
        SessionStatus::Running
    );
    assert!(
        !producer_events(&fixture.engine, session_id)
            .iter()
            .any(|event| matches!(event.payload, EventPayload::ProducerMessageAccepted { .. }))
    );

    let replacement = fixture
        .engine
        .set_session_goal(
            SessionGoalSetParams {
                session: session_id,
                objective: "Verify replacement".into(),
                selection: None,
            },
            client_origin(),
        )
        .await
        .expect("replace terminal goal")
        .goal;
    assert_ne!(replacement.goal_id, completed.goal_id);
    assert_eq!(replacement.revision, 0);
    let cancelled = fixture
        .engine
        .change_session_goal_lifecycle(
            SessionGoalLifecycleParams {
                session: session_id,
                goal_id: replacement.goal_id,
                expected_revision: 0,
                action: GoalLifecycleAction::Cancel,
                selection: None,
            },
            client_origin(),
        )
        .await
        .expect("cancel replacement")
        .goal;
    release_compaction(compaction, compaction_release).await;

    fixture.engine.shutdown().await;
    let reopened = reopen_engine(&fixture);
    let replayed = reopened
        .get_session_goal(SessionGoalGetParams {
            session: session_id,
        })
        .await
        .expect("replayed goal")
        .goal
        .expect("durable goal");
    assert_eq!(replayed, cancelled);
    assert!(
        reopened
            .session_producers(SessionProducersParams { session_id })
            .await
            .expect("reopened registrations")
            .producers
            .is_empty()
    );
    reopened.shutdown().await;
}

#[tokio::test]
async fn explicit_goal_selection_is_durable_and_changes_with_lifecycle_atomically() {
    let (fixture, selection) = custom_fixture();
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("explicit-selection goal session");
    let session_id = session.session_id;
    let (compaction, compaction_release) = hold_compaction(&fixture.engine, session_id).await;

    let goal = fixture
        .engine
        .set_session_goal(
            SessionGoalSetParams {
                session: session_id,
                objective: "Keep the selected goal model durable".into(),
                selection: Some(selection.clone()),
            },
            client_origin(),
        )
        .await
        .expect("explicit-selection goal")
        .goal;
    let projection = producer_projection(&fixture.engine, session_id);
    assert_eq!(projection.selection.as_ref(), Some(&selection));
    assert!(
        producer_events(&fixture.engine, session_id)
            .iter()
            .any(|event| {
                matches!(
                    &event.payload,
                    EventPayload::GoalActivated {
                        goal_id,
                        selection: Some(stored),
                        ..
                    } if *goal_id == goal.goal_id && stored == &selection
                )
            })
    );

    let paused = fixture
        .engine
        .change_session_goal_lifecycle(
            SessionGoalLifecycleParams {
                session: session_id,
                goal_id: goal.goal_id,
                expected_revision: goal.revision,
                action: GoalLifecycleAction::Pause,
                selection: None,
            },
            client_origin(),
        )
        .await
        .expect("pause preserves explicit selection")
        .goal;
    let projection = producer_projection(&fixture.engine, session_id);
    assert_eq!(projection.goal, Some(paused.clone()));
    assert_eq!(projection.selection.as_ref(), Some(&selection));
    assert!(
        producer_events(&fixture.engine, session_id)
            .iter()
            .any(|event| {
                matches!(
                    &event.payload,
                    EventPayload::GoalLifecycleChanged {
                        goal_id,
                        revision,
                        selection: None,
                        ..
                    } if *goal_id == paused.goal_id && *revision == paused.revision
                )
            })
    );

    release_compaction(compaction, compaction_release).await;
    fixture.engine.shutdown().await;
    let reopened = reopen_engine(&fixture);
    let replayed = producer_projection(&reopened, session_id);
    assert_eq!(replayed.goal, Some(paused));
    assert_eq!(replayed.selection, Some(selection));
    reopened.shutdown().await;
}

#[tokio::test]
async fn shared_view_goal_updates_apply_in_actor_order_and_allow_duplicate_descriptions() {
    let (fixture, selection) = custom_fixture();
    let session = fixture
        .engine
        .create_session(selection)
        .expect("shared-view goal session");
    let session_id = session.session_id;
    let (compaction, compaction_release) = hold_compaction(&fixture.engine, session_id).await;
    assert!(
        fixture
            .engine
            .goal_update(
                session_id,
                revise_requirements(vec![requirement(
                    "A verified result exists",
                    GoalRequirementStatus::Pending
                )]),
            )
            .await
            .expect_err("update without a goal")
            .to_string()
            .contains("No goal is set")
    );
    let goal = fixture
        .engine
        .set_session_goal(
            SessionGoalSetParams {
                session: session_id,
                objective: "Apply serialized model updates".into(),
                selection: None,
            },
            client_origin(),
        )
        .await
        .expect("shared-view goal")
        .goal;

    let first_requirements = vec![
        requirement("Inspect shared evidence", GoalRequirementStatus::InProgress),
        requirement("Inspect shared evidence", GoalRequirementStatus::InProgress),
    ];
    let second_requirements = vec![
        requirement(
            "Verify the later replacement",
            GoalRequirementStatus::Pending,
        ),
        requirement("Inspect shared evidence", GoalRequirementStatus::Completed),
    ];
    let first_result = fixture
        .engine
        .goal_update(session_id, revise_requirements(first_requirements.clone()))
        .await
        .expect("multiple in-progress requirements with duplicate descriptions")
        .goal;
    assert_eq!(first_result.revision, 1);
    assert_eq!(first_result.requirements, first_requirements);

    let second_result = fixture
        .engine
        .goal_update(session_id, revise_requirements(second_requirements.clone()))
        .await
        .expect("reorder, remove and replace requirements in the next update")
        .goal;
    assert_eq!(second_result.revision, 2);
    assert_eq!(second_result.requirements, second_requirements);
    assert_eq!(second_result.objective, goal.objective);

    fixture
        .engine
        .goal_update(
            session_id,
            revise_requirements(vec![requirement("  ", GoalRequirementStatus::Pending)]),
        )
        .await
        .expect_err("blank requirement description");
    assert_eq!(
        fixture
            .engine
            .goal_get(session_id)
            .await
            .expect("goal after rejected blank update")
            .goal,
        Some(second_result.clone())
    );
    fixture
        .engine
        .change_session_goal_lifecycle(
            SessionGoalLifecycleParams {
                session: session_id,
                goal_id: goal.goal_id,
                expected_revision: second_result.revision,
                action: GoalLifecycleAction::Cancel,
                selection: None,
            },
            client_origin(),
        )
        .await
        .expect("cancel actor-order fixture goal");
    release_compaction(compaction, compaction_release).await;
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn completing_shared_view_update_rejects_the_following_update() {
    let (fixture, selection) = custom_fixture();
    let session = fixture
        .engine
        .create_session(selection)
        .expect("terminal shared-view goal session");
    let session_id = session.session_id;
    fixture
        .engine
        .register_producer(session_id, producer_authority())
        .await
        .expect("terminal shared-view wake blocker");
    fixture
        .engine
        .set_session_goal(
            SessionGoalSetParams {
                session: session_id,
                objective: "Complete in actor order".into(),
                selection: None,
            },
            client_origin(),
        )
        .await
        .expect("terminal shared-view goal");
    let requirements = vec![requirement(
        "Finish first",
        GoalRequirementStatus::Completed,
    )];
    fixture
        .engine
        .goal_update(session_id, revise_requirements(requirements.clone()))
        .await
        .expect("verify the requirement without completing the goal");
    let completing = GoalUpdateParams {
        requirements: None,
        status: Some(GoalUpdateStatus::Completed),
        reason: Some("Verified that the first result exists.".into()),
    };
    let following = GoalUpdateParams {
        requirements: Some(vec![GoalItem {
            description: "Replace after completion".into(),
            status: GoalRequirementStatus::Pending,
        }]),
        ..Default::default()
    };

    let completed = fixture
        .engine
        .goal_update(session_id, completing)
        .await
        .expect("completing shared-view update")
        .goal;
    assert_eq!(completed.status, GoalStatus::Completed);
    assert_eq!(completed.revision, 2);
    assert_eq!(completed.requirements, requirements);
    assert!(
        fixture
            .engine
            .goal_update(session_id, following)
            .await
            .is_err()
    );
    assert_eq!(
        fixture
            .engine
            .goal_get(session_id)
            .await
            .expect("terminal goal state")
            .goal,
        Some(completed)
    );
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn active_steer_and_queue_preserve_authority_dedup_and_model_run_boundaries() {
    let (endpoint, responses, captured) = scripted_channel_server(3).await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("session");
    let session_id = session.session_id;
    let run = fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session_id,
                client_run_id: ClientRunId::new("producer-active-run").expect("client run ID"),
                selection: selection.clone(),
                content: "initial producer request".into(),
            },
            client_origin(),
        )
        .await
        .expect("initial run")
        .run_id;
    await_event(
        &fixture.engine,
        session_id,
        "initial model attempt",
        |event| {
            event.run_id == Some(run)
                && matches!(event.payload, EventPayload::ModelAttemptStarted { .. })
        },
    )
    .await;

    let authority = producer_authority();
    let first_registration = fixture
        .engine
        .register_producer(session_id, authority.clone())
        .await
        .expect("first registration");
    let second_registration = fixture
        .engine
        .register_producer(session_id, authority.clone())
        .await
        .expect("second registration");
    let steer_key = producer_key("stable-owner-key");
    let steer_id = fixture
        .engine
        .send_producer_message(
            session_id,
            authority.clone(),
            first_registration,
            ProducerDeliveryMode::Steer,
            steer_key.clone(),
            cookie_agent_protocol::SafeDisplayText::new("Producer result").unwrap(),
            "steer into active run".into(),
        )
        .await
        .expect("steer send");
    assert_eq!(
        fixture
            .engine
            .send_producer_message(
                session_id,
                authority.clone(),
                second_registration,
                ProducerDeliveryMode::Steer,
                steer_key.clone(),
                cookie_agent_protocol::SafeDisplayText::new("Producer result").unwrap(),
                "steer into active run".into(),
            )
            .await
            .expect("stable owner dedup"),
        steer_id
    );
    for (mode, body, description) in [
        (
            ProducerDeliveryMode::Queue,
            "steer into active run",
            "Producer result",
        ),
        (
            ProducerDeliveryMode::Steer,
            "different payload",
            "Producer result",
        ),
        (
            ProducerDeliveryMode::Steer,
            "steer into active run",
            "Different description",
        ),
    ] {
        assert!(
            fixture
                .engine
                .send_producer_message(
                    session_id,
                    authority.clone(),
                    second_registration,
                    mode,
                    steer_key.clone(),
                    cookie_agent_protocol::SafeDisplayText::new(description).unwrap(),
                    body.into(),
                )
                .await
                .expect_err("conflicting dedup send")
                .to_string()
                .contains("idempotency key already accepted with different payload")
        );
    }

    let foreign = producer_authority();
    assert!(
        fixture
            .engine
            .send_producer_message(
                session_id,
                foreign,
                first_registration,
                ProducerDeliveryMode::Steer,
                producer_key("foreign-owner"),
                cookie_agent_protocol::SafeDisplayText::new("Producer result").unwrap(),
                "foreign".into(),
            )
            .await
            .expect_err("wrong owner")
            .to_string()
            .contains("closed, foreign, or wrong-session registration")
    );
    let other = fixture
        .engine
        .create_session(selection)
        .expect("other session");
    assert!(
        fixture
            .engine
            .send_producer_message(
                other.session_id,
                authority.clone(),
                first_registration,
                ProducerDeliveryMode::Steer,
                producer_key("wrong-session"),
                cookie_agent_protocol::SafeDisplayText::new("Producer result").unwrap(),
                "wrong session".into(),
            )
            .await
            .expect_err("wrong session")
            .to_string()
            .contains("closed, foreign, or wrong-session registration")
    );

    let queue_id = fixture
        .engine
        .send_producer_message(
            session_id,
            authority.clone(),
            second_registration,
            ProducerDeliveryMode::Queue,
            producer_key("queued-follow-up"),
            cookie_agent_protocol::SafeDisplayText::new("Producer result").unwrap(),
            "queue for subsequent run".into(),
        )
        .await
        .expect("queue send");
    fixture
        .engine
        .unregister_producer(session_id, authority.clone(), first_registration)
        .await
        .expect("unregister first producer");
    fixture
        .engine
        .unregister_producer(session_id, authority.clone(), second_registration)
        .await
        .expect("unregister with accepted messages pending");
    assert!(
        fixture
            .engine
            .send_producer_message(
                session_id,
                authority,
                second_registration,
                ProducerDeliveryMode::Queue,
                producer_key("closed-registration"),
                cookie_agent_protocol::SafeDisplayText::new("Producer result").unwrap(),
                "closed".into(),
            )
            .await
            .expect_err("closed registration")
            .to_string()
            .contains("closed, foreign, or wrong-session registration")
    );

    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "initial producer request",
            scripted_text_body("initial response committed"),
        ))
        .expect("initial response");
    let steer_admission = await_event(&fixture.engine, session_id, "steer admission", |event| {
        event.run_id == Some(run)
            && matches!(event.payload, EventPayload::ProducerMessageAdmitted { message_id } if message_id == steer_id)
    })
    .await;
    let before_steer_response = producer_projection(&fixture.engine, session_id);
    assert!(
        !before_steer_response
            .messages
            .iter()
            .find(|message| message.message_id == steer_id)
            .expect("steer record")
            .consumed
    );

    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "steer into active run",
            scripted_text_body("steered response committed"),
        ))
        .expect("steer response");
    await_event(&fixture.engine, session_id, "steer consumption", |event| {
        matches!(event.payload, EventPayload::ProducerMessageConsumed { message_id, run_id } if message_id == steer_id && run_id == run)
    })
    .await;

    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "queue for subsequent run",
            scripted_text_body("queued response committed"),
        ))
        .expect("queue response");
    let queue_consumption = await_event(&fixture.engine, session_id, "queue consumption", |event| {
        matches!(event.payload, EventPayload::ProducerMessageConsumed { message_id, .. } if message_id == queue_id)
    })
    .await;
    assert_ne!(queue_consumption.run_id, Some(run));
    assert_ne!(steer_admission.run_id, queue_consumption.run_id);
    assert!(
        !producer_events(&fixture.engine, session_id)
            .iter()
            .any(|event| {
                event.run_id.is_none()
                    && matches!(event.payload, EventPayload::UserInputAdmitted { .. })
            })
    );

    let requests = captured.await.expect("producer model requests");
    assert_eq!(requests.len(), 3);
    assert!(requests[1].contains("steer into active run"));
    assert!(!requests[1].contains("queue for subsequent run"));
    assert!(requests[2].contains("queue for subsequent run"));
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn idle_send_auto_runs_and_recovery_restores_missing_consumption_marker() {
    let (endpoint, responses, captured) = scripted_channel_server(1).await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let session = fixture
        .engine
        .create_session(selection)
        .expect("idle session");
    let session_id = session.session_id;
    let authority = producer_authority();
    let registration = fixture
        .engine
        .register_producer(session_id, authority.clone())
        .await
        .expect("idle producer registration");
    let message_id = fixture
        .engine
        .send_producer_message(
            session_id,
            authority.clone(),
            registration,
            ProducerDeliveryMode::Queue,
            producer_key("idle-auto-run"),
            cookie_agent_protocol::SafeDisplayText::new("Producer result").unwrap(),
            "idle producer model input".into(),
        )
        .await
        .expect("idle producer send");
    fixture
        .engine
        .unregister_producer(session_id, authority, registration)
        .await
        .expect("unregister idle producer");

    let admission = await_event(&fixture.engine, session_id, "automatic producer admission", |event| {
        matches!(event.payload, EventPayload::ProducerMessageAdmitted { message_id: admitted } if admitted == message_id)
    })
    .await;
    let auto_run = admission.run_id.expect("automatic producer run ID");
    let pending = producer_projection(&fixture.engine, session_id);
    assert!(!pending.messages[0].consumed);

    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "idle producer model input",
            scripted_text_body("idle producer complete"),
        ))
        .expect("idle response");
    await_event(&fixture.engine, session_id, "idle producer consumed", |event| {
        matches!(event.payload, EventPayload::ProducerMessageConsumed { message_id: consumed, run_id } if consumed == message_id && run_id == auto_run)
    })
    .await;
    wait_for_session_not_running(&fixture.engine, session_id).await;
    let requests = captured.await.expect("idle model request");
    assert_eq!(requests.len(), 1);
    assert!(requests[0].contains("idle producer model input"));

    let event_path = fixture
        .engine
        .inner
        .store
        .session_dir(session_id)
        .join("events.jsonl");
    fixture.engine.shutdown().await;
    let mut events = crate::events::load_whole_records(&event_path).expect("producer events");
    let removed_seq = events
        .iter()
        .find(|event| {
            matches!(event.payload, EventPayload::ProducerMessageConsumed { message_id: consumed, .. } if consumed == message_id)
        })
        .expect("consumption marker")
        .seq;
    events.retain(|event| {
        !matches!(event.payload, EventPayload::ProducerMessageConsumed { message_id: consumed, .. } if consumed == message_id)
    });
    for event in &mut events {
        if event.seq > removed_seq {
            event.seq -= 1;
        }
        match &mut event.payload {
            EventPayload::RunStarted {
                input_through_seq, ..
            }
            | EventPayload::ModelTurnCommitted {
                input_through_seq, ..
            } if *input_through_seq > removed_seq => *input_through_seq -= 1,
            EventPayload::UserInputApplied { user_input_seq } if *user_input_seq > removed_seq => {
                *user_input_seq -= 1;
            }
            _ => {}
        }
    }
    let rewritten = events
        .iter()
        .map(|event| serde_json::to_string(event).expect("serialize event"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    write_private_test_file(&event_path, rewritten);

    drop(fixture.engine);
    let reopened = reopen_engine_parts(&fixture._directory, &fixture.config, &fixture.manager);
    reopened
        .resume(session_id)
        .await
        .expect("adopt producer session after restart");
    let recovered = await_event(&reopened, session_id, "recovered consumption marker", |event| {
        matches!(event.payload, EventPayload::ProducerMessageConsumed { message_id: consumed, run_id } if consumed == message_id && run_id == auto_run)
    })
    .await;
    assert_eq!(
        recovered.origin.as_ref().map(EventOrigin::as_str),
        Some("engine:producer")
    );
    let projection = producer_projection(&reopened, session_id);
    assert!(projection.messages[0].consumed);
    assert!(projection.messages[0].consumption_recorded);
    assert!(
        reopened
            .session_producers(SessionProducersParams { session_id })
            .await
            .expect("reopened producer registrations")
            .producers
            .is_empty()
    );
    reopened.shutdown().await;
}

#[tokio::test]
async fn goal_reminders_include_full_state_repeat_with_fresh_ids_and_pause_quiesces() {
    let (endpoint, responses, captured) = scripted_channel_server(3).await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let session = fixture
        .engine
        .create_session(selection)
        .expect("goal reminder session");
    let session_id = session.session_id;
    let blocker_authority = producer_authority();
    let blocker = fixture
        .engine
        .register_producer(session_id, blocker_authority.clone())
        .await
        .expect("goal reminder blocker");
    fixture
        .engine
        .set_session_goal(
            SessionGoalSetParams {
                session: session_id,
                objective: "Deliver the complete release candidate".into(),
                selection: None,
            },
            client_origin(),
        )
        .await
        .expect("set reminder goal");
    let goal = fixture
        .engine
        .goal_update(
            session_id,
            GoalUpdateParams {
                requirements: Some(vec![
                    GoalItem {
                        description: "Build release artifacts".into(),
                        status: GoalRequirementStatus::Completed,
                    },
                    GoalItem {
                        description: "Verify production smoke tests".into(),
                        status: GoalRequirementStatus::Completed,
                    },
                ]),
                ..Default::default()
            },
        )
        .await
        .expect("set reminder checklist")
        .goal;
    fixture
        .engine
        .unregister_producer(session_id, blocker_authority, blocker)
        .await
        .expect("release goal reminder");

    let first_admission = await_event(&fixture.engine, session_id, "first goal reminder", |event| {
        matches!(event.payload, EventPayload::ProducerMessageAdmitted { message_id } if producer_projection(&fixture.engine, session_id).messages.iter().any(|message| message.message_id == message_id && message.reminder.is_some()))
    })
    .await;
    let first_run = first_admission.run_id.expect("first reminder run");
    let EventPayload::ProducerMessageAdmitted {
        message_id: first_id,
    } = first_admission.payload
    else {
        unreachable!()
    };
    let first_record = producer_projection(&fixture.engine, session_id)
        .messages
        .into_iter()
        .find(|message| message.message_id == first_id)
        .expect("first reminder record");
    assert_eq!(
        first_record.reminder,
        Some(cookie_agent_protocol::GoalReminderIdentity {
            goal_id: goal.goal_id,
            revision: goal.revision,
            kind: GoalReminderKind::Started,
        })
    );
    assert_eq!(
        parse_goal_snapshot(first_record.body.as_plain_text().as_ref()),
        goal
    );
    assert!(first_record.body.as_plain_text().contains(&goal.objective));
    assert!(
        first_record
            .body
            .as_plain_text()
            .starts_with("<system-reminder>\nGoal started.")
    );
    assert!(
        first_record
            .body
            .as_plain_text()
            .contains("Build release artifacts")
    );
    assert!(
        first_record
            .body
            .as_plain_text()
            .contains("Verify production smoke tests")
    );
    assert!(
        first_record
            .body
            .as_plain_text()
            .contains(&goal.goal_id.to_string())
    );
    await_event(
        &fixture.engine,
        session_id,
        "first goal request prepared",
        |event| {
            event.run_id == Some(first_run)
                && matches!(event.payload, EventPayload::ModelRequestPrepared { .. })
        },
    )
    .await;
    let (before_claim, release_claim) = fixture.engine.install_prompt_before_claim_hook_for_test();

    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "Deliver the complete release candidate",
            scripted_text_body("first unchanged goal turn"),
        ))
        .expect("first goal response");
    await_event(&fixture.engine, session_id, "first goal reminder consumed", |event| {
        matches!(event.payload, EventPayload::ProducerMessageConsumed { message_id, run_id } if message_id == first_id && run_id == first_run)
    })
    .await;
    let second_admission = await_event(
        &fixture.engine,
        session_id,
        "fresh unchanged-revision reminder",
        |event| {
            matches!(event.payload, EventPayload::ProducerMessageAdmitted { message_id } if message_id != first_id && producer_projection(&fixture.engine, session_id).messages.iter().any(|message| message.message_id == message_id && message.reminder.is_some_and(|reminder| reminder.goal_id == goal.goal_id && reminder.revision == goal.revision && reminder.kind == GoalReminderKind::Continuation)))
        },
    )
    .await;
    let second_run = second_admission.run_id.expect("second reminder run");
    let EventPayload::ProducerMessageAdmitted {
        message_id: second_id,
    } = second_admission.payload
    else {
        unreachable!()
    };
    assert_ne!(second_id, first_id);
    assert_ne!(second_run, first_run);
    let second_record = producer_projection(&fixture.engine, session_id)
        .messages
        .into_iter()
        .find(|message| message.message_id == second_id)
        .expect("second reminder record");
    assert!(
        second_record
            .body
            .as_plain_text()
            .starts_with("<system-reminder>\nContinue the active goal below.")
    );
    assert_eq!(
        parse_goal_snapshot(second_record.body.as_plain_text().as_ref()),
        goal
    );

    // Hold the next request before it claims the already-admitted reminder.
    tokio::time::timeout(test_timeout(EVENT_WATCHDOG_SECONDS), before_claim)
        .await
        .expect("second reminder before-claim gate")
        .expect("second reminder reached before-claim gate");
    assert!(
        producer_projection(&fixture.engine, session_id)
            .messages
            .iter()
            .find(|message| message.message_id == second_id)
            .expect("unclaimed second reminder")
            .claims
            .is_empty()
    );
    release_claim.notify_one();

    // Admission alone is still retractable; pause only after the request owns it.
    await_event(&fixture.engine, session_id, "second goal reminder claimed", |event| {
        event.run_id == Some(second_run)
            && matches!(&event.payload, EventPayload::ProducerMessagesClaimed { message_ids } if message_ids.contains(&second_id))
    })
    .await;

    let paused = fixture
        .engine
        .change_session_goal_lifecycle(
            SessionGoalLifecycleParams {
                session: session_id,
                goal_id: goal.goal_id,
                expected_revision: goal.revision,
                action: GoalLifecycleAction::Pause,
                selection: None,
            },
            client_origin(),
        )
        .await
        .expect("pause in-flight continuation")
        .goal;
    assert_eq!(paused.status, GoalStatus::Paused);
    assert_eq!(
        fixture
            .engine
            .get_session(session_id)
            .expect("in-flight reminder session")
            .status,
        SessionStatus::Running
    );
    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "Deliver the complete release candidate",
            scripted_text_body("paused in-flight goal turn completed"),
        ))
        .expect("second goal response");
    await_event(&fixture.engine, session_id, "second goal reminder consumed", |event| {
        matches!(event.payload, EventPayload::ProducerMessageConsumed { message_id, run_id } if message_id == second_id && run_id == second_run)
    })
    .await;
    let control = producer_projection(&fixture.engine, session_id)
        .messages
        .into_iter()
        .find(|message| {
            message.producer_owner
                == ProducerOwner::GoalControl {
                    goal_id: goal.goal_id,
                }
        })
        .expect("accepted pause control");
    assert_eq!(control.mode, ProducerDeliveryMode::Steer);
    assert_eq!(control.reminder, None);
    assert!(
        control
            .body
            .as_plain_text()
            .contains("The user paused the goal below.")
    );
    assert_eq!(
        control.description.as_str(),
        format!("Goal paused: {}", goal.objective)
    );
    assert!(
        control
            .body
            .as_plain_text()
            .contains(&format!("\"{}\"", goal.objective))
    );
    assert!(
        control
            .body
            .as_plain_text()
            .contains("Stop working toward it.")
    );
    assert!(
        control
            .body
            .as_plain_text()
            .contains("Do not update it or start more work for it until the user resumes it.")
    );
    assert!(
        control
            .body
            .as_plain_text()
            .contains("If a background result arrives, do not treat it as a resume.")
    );
    assert!(
        control
            .body
            .as_plain_text()
            .contains("Follow any new user directions.")
    );
    let accepted = producer_events(&fixture.engine, session_id)
        .into_iter()
        .find(|event| {
            matches!(event.payload, EventPayload::ProducerMessageAccepted { message_id, .. } if message_id == control.message_id)
        })
        .expect("engine-authored pause acceptance");
    assert_eq!(accepted.run_id, None);
    assert_eq!(
        accepted.origin.as_ref().map(EventOrigin::as_str),
        Some("engine:producer")
    );
    let control_admission = await_event(
        &fixture.engine,
        session_id,
        "pause control admitted",
        |event| {
            event.run_id == Some(second_run)
                && matches!(event.payload, EventPayload::ProducerMessageAdmitted { message_id } if message_id == control.message_id)
        },
    )
    .await;
    assert_eq!(control_admission.run_id, Some(second_run));
    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "The user paused the goal below.",
            scripted_text_body("pause acknowledged at safe request boundary"),
        ))
        .expect("pause control response");
    await_event(&fixture.engine, session_id, "pause control consumed", |event| {
        matches!(event.payload, EventPayload::ProducerMessageConsumed { message_id, run_id } if message_id == control.message_id && run_id == second_run)
    })
    .await;
    wait_for_session_not_running(&fixture.engine, session_id).await;
    wait_for_run_inactive(&fixture.engine, second_run).await;
    fixture
        .engine
        .reconcile_producers_for_test(session_id)
        .await
        .expect("reconcile paused goal after the run completes");
    assert_eq!(
        producer_projection(&fixture.engine, session_id).goal,
        Some(paused)
    );
    assert_eq!(
        producer_projection(&fixture.engine, session_id)
            .messages
            .iter()
            .filter(|message| message.reminder.is_some())
            .count(),
        2
    );
    let controls = producer_projection(&fixture.engine, session_id)
        .messages
        .into_iter()
        .filter(|message| {
            message.producer_owner
                == ProducerOwner::GoalControl {
                    goal_id: goal.goal_id,
                }
        })
        .collect::<Vec<_>>();
    assert_eq!(controls.len(), 1);
    assert!(controls[0].consumed);
    assert!(controls[0].consumption_recorded);
    assert!(!controls[0].discarded);
    assert_eq!(
        producer_events(&fixture.engine, session_id)
            .iter()
            .filter(|event| matches!(event.payload, EventPayload::RunStarted { .. }))
            .count(),
        2
    );
    assert!(
        !producer_events(&fixture.engine, session_id)
            .iter()
            .any(|event| {
                event.run_id.is_none()
                    && matches!(event.payload, EventPayload::UserInputAdmitted { .. })
            })
    );
    let requests = captured.await.expect("goal reminder requests");
    assert_eq!(requests.len(), 3);
    for (request, expected) in requests[..2]
        .iter()
        .zip([&first_record.body, &second_record.body])
    {
        let last =
            scripted_effective_last_message(request.as_bytes()).expect("model request message");
        let text = match &last["content"] {
            serde_json::Value::String(text) => text.clone(),
            serde_json::Value::Array(parts) => parts
                .iter()
                .filter_map(|part| part["text"].as_str())
                .collect::<String>(),
            content => panic!("unexpected message content: {content}"),
        };
        assert!(
            text.contains(expected.as_plain_text().as_ref()),
            "model-visible reminder: {text}"
        );
    }
    for request in &requests[..2] {
        assert!(request.contains(&goal.objective));
        assert!(request.contains("Build release artifacts"));
        assert!(request.contains("Verify production smoke tests"));
        assert!(request.contains(&goal.goal_id.to_string()));
    }
    assert!(!requests[1].contains("The user paused the goal below."));
    assert!(requests[2].contains("The user paused the goal below."));
    assert_no_notification_run_abort(&fixture.engine, session_id);
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn active_goal_cancel_notifies_once_and_preserves_other_producer_work() {
    let (endpoint, responses, captured) = scripted_channel_server(3).await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("active cancel session");
    let session_id = session.session_id;
    let authority = producer_authority();
    let registration = fixture
        .engine
        .register_producer(session_id, authority.clone())
        .await
        .expect("ordinary producer registration");
    let goal = fixture
        .engine
        .set_session_goal(
            SessionGoalSetParams {
                session: session_id,
                objective: "Publish the signed candidate".into(),
                selection: None,
            },
            client_origin(),
        )
        .await
        .expect("active cancel goal")
        .goal;
    let run = fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session_id,
                client_run_id: ClientRunId::new("active-goal-cancel").expect("cancel run ID"),
                selection,
                content: "begin signed candidate work".into(),
            },
            client_origin(),
        )
        .await
        .expect("start active cancel run")
        .run_id;
    await_event(
        &fixture.engine,
        session_id,
        "cancel run model attempt",
        |event| {
            event.run_id == Some(run)
                && matches!(event.payload, EventPayload::ModelAttemptStarted { .. })
        },
    )
    .await;
    let queued = fixture
        .engine
        .send_producer_message(
            session_id,
            authority.clone(),
            registration,
            ProducerDeliveryMode::Queue,
            producer_key("work-after-cancel-notice"),
            cookie_agent_protocol::SafeDisplayText::new("Producer result").unwrap(),
            "ordinary queued producer work".into(),
        )
        .await
        .expect("queue ordinary producer work");
    let cancelled = fixture
        .engine
        .change_session_goal_lifecycle(
            SessionGoalLifecycleParams {
                session: session_id,
                goal_id: goal.goal_id,
                expected_revision: goal.revision,
                action: GoalLifecycleAction::Cancel,
                selection: None,
            },
            client_origin(),
        )
        .await
        .expect("cancel active goal")
        .goal;
    assert_eq!(cancelled.status, GoalStatus::Cancelled);

    let projection = producer_projection(&fixture.engine, session_id);
    let control = projection
        .messages
        .iter()
        .find(|message| {
            message.producer_owner
                == ProducerOwner::GoalControl {
                    goal_id: goal.goal_id,
                }
        })
        .expect("accepted cancel control")
        .clone();
    assert_eq!(control.mode, ProducerDeliveryMode::Steer);
    assert_eq!(control.reminder, None);
    assert!(
        control
            .body
            .as_plain_text()
            .contains("The user cancelled the goal below.")
    );
    assert_eq!(
        control.description.as_str(),
        format!("Goal cancelled: {}", goal.objective)
    );
    assert!(
        control
            .body
            .as_plain_text()
            .contains(&format!("\"{}\"", goal.objective))
    );
    assert!(control.body.as_plain_text().contains("Stop pursuing it."));
    assert!(
        control
            .body
            .as_plain_text()
            .contains("Do not update it, recreate it, or start follow-up work")
    );
    assert!(
        control
            .body
            .as_plain_text()
            .contains("Follow any new user directions.")
    );
    let accepted = producer_events(&fixture.engine, session_id)
        .into_iter()
        .find(|event| {
            matches!(event.payload, EventPayload::ProducerMessageAccepted { message_id, .. } if message_id == control.message_id)
        })
        .expect("engine-authored cancel acceptance");
    assert_eq!(accepted.run_id, None);
    assert_eq!(
        accepted.origin.as_ref().map(EventOrigin::as_str),
        Some("engine:producer")
    );
    let queued_record = projection
        .messages
        .iter()
        .find(|message| message.message_id == queued)
        .expect("ordinary queued producer record");
    assert!(!queued_record.consumed);
    assert!(!queued_record.discarded);
    let registrations = fixture
        .engine
        .session_producers(SessionProducersParams { session_id })
        .await
        .expect("registrations after cancel")
        .producers;
    assert!(
        registrations
            .iter()
            .any(|entry| entry.producer_id == registration)
    );
    assert!(!registrations.iter().any(|entry| matches!(
        &entry.producer_owner,
        ProducerOwner::Goal { .. } | ProducerOwner::GoalControl { .. }
    )));

    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "begin signed candidate work",
            scripted_text_body("old in-flight response completed"),
        ))
        .expect("old cancel response");
    let admission = await_event(&fixture.engine, session_id, "cancel control admission", |event| {
        matches!(event.payload, EventPayload::ProducerMessageAdmitted { message_id } if message_id == control.message_id)
    })
    .await;
    assert_eq!(admission.run_id, Some(run));
    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "The user cancelled the goal below.",
            scripted_text_body("cancel control acknowledged"),
        ))
        .expect("cancel control response");
    await_event(&fixture.engine, session_id, "cancel control consumed", |event| {
        matches!(event.payload, EventPayload::ProducerMessageConsumed { message_id, run_id } if message_id == control.message_id && run_id == run)
    })
    .await;
    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "ordinary queued producer work",
            scripted_text_body("ordinary queue completed"),
        ))
        .expect("ordinary queued response");
    let queue_consumption = await_event(
        &fixture.engine,
        session_id,
        "ordinary queued producer consumed",
        |event| {
            matches!(event.payload, EventPayload::ProducerMessageConsumed { message_id, .. } if message_id == queued)
        },
    )
    .await;
    assert_ne!(queue_consumption.run_id, Some(run));
    wait_for_session_not_running(&fixture.engine, session_id).await;

    let controls = producer_projection(&fixture.engine, session_id)
        .messages
        .into_iter()
        .filter(|message| {
            message.producer_owner
                == ProducerOwner::GoalControl {
                    goal_id: goal.goal_id,
                }
        })
        .collect::<Vec<_>>();
    assert_eq!(controls.len(), 1);
    assert!(controls[0].consumed);
    assert!(controls[0].consumption_recorded);
    assert!(!controls[0].discarded);
    let requests = captured.await.expect("active cancel requests");
    assert_eq!(requests.len(), 3);
    assert!(!requests[0].contains("The user cancelled the goal below."));
    assert!(requests[1].contains("The user cancelled the goal below."));
    assert!(!requests[1].contains("ordinary queued producer work"));
    assert!(requests[2].contains("ordinary queued producer work"));
    assert_no_notification_run_abort(&fixture.engine, session_id);
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn idle_goal_pause_and_cancel_notify_live_producer_before_its_later_result() {
    for (index, action) in [GoalLifecycleAction::Pause, GoalLifecycleAction::Cancel]
        .into_iter()
        .enumerate()
    {
        let (endpoint, responses, captured) = scripted_channel_server(2).await;
        let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
        let session = fixture
            .engine
            .create_session(selection)
            .expect("idle lifecycle session");
        let session_id = session.session_id;
        let authority = producer_authority();
        let registration = fixture
            .engine
            .register_producer(session_id, authority.clone())
            .await
            .expect("idle ordinary registration");
        let goal = fixture
            .engine
            .set_session_goal(
                SessionGoalSetParams {
                    session: session_id,
                    objective: format!("Idle lifecycle objective {index}"),
                    selection: None,
                },
                client_origin(),
            )
            .await
            .expect("idle lifecycle goal")
            .goal;
        fixture
            .engine
            .change_session_goal_lifecycle(
                SessionGoalLifecycleParams {
                    session: session_id,
                    goal_id: goal.goal_id,
                    expected_revision: goal.revision,
                    action,
                    selection: None,
                },
                client_origin(),
            )
            .await
            .expect("idle lifecycle decision");

        let control = producer_projection(&fixture.engine, session_id)
            .messages
            .into_iter()
            .find(|message| {
                message.producer_owner
                    == ProducerOwner::GoalControl {
                        goal_id: goal.goal_id,
                    }
            })
            .expect("idle lifecycle control");
        assert_eq!(control.mode, ProducerDeliveryMode::Steer);
        assert_eq!(control.reminder, None);
        let registrations = fixture
            .engine
            .session_producers(SessionProducersParams { session_id })
            .await
            .expect("idle lifecycle registrations")
            .producers;
        assert_eq!(registrations.len(), 1);
        assert_eq!(registrations[0].producer_id, registration);
        let control_admission = await_event(
            &fixture.engine,
            session_id,
            "idle lifecycle control admission",
            |event| {
                matches!(event.payload, EventPayload::ProducerMessageAdmitted { message_id } if message_id == control.message_id)
            },
        )
        .await;
        let control_run = control_admission.run_id.expect("idle control run");
        let notice = match action {
            GoalLifecycleAction::Pause => "The user paused the goal below.",
            GoalLifecycleAction::Cancel => "The user cancelled the goal below.",
            GoalLifecycleAction::Resume => unreachable!(),
        };
        responses
            .send(MatchedScriptedResponse::last_message_contains(
                notice,
                scripted_text_body("idle lifecycle control consumed"),
            ))
            .expect("idle lifecycle control response");
        await_event(&fixture.engine, session_id, "idle control consumed", |event| {
            matches!(event.payload, EventPayload::ProducerMessageConsumed { message_id, run_id } if message_id == control.message_id && run_id == control_run)
        })
        .await;
        wait_for_session_not_running(&fixture.engine, session_id).await;

        let later_body = format!("later ordinary producer result {index}");
        let later = fixture
            .engine
            .send_producer_message(
                session_id,
                authority,
                registration,
                ProducerDeliveryMode::Steer,
                producer_key(&format!("later-idle-result-{index}")),
                cookie_agent_protocol::SafeDisplayText::new("Producer result").unwrap(),
                later_body.clone(),
            )
            .await
            .expect("send after lifecycle control");
        responses
            .send(MatchedScriptedResponse::last_message_contains(
                &later_body,
                scripted_text_body("later ordinary producer result consumed"),
            ))
            .expect("later producer response");
        await_event(&fixture.engine, session_id, "later producer consumed", |event| {
            matches!(event.payload, EventPayload::ProducerMessageConsumed { message_id, .. } if message_id == later)
        })
        .await;
        wait_for_session_not_running(&fixture.engine, session_id).await;

        let projection = producer_projection(&fixture.engine, session_id);
        let controls = projection
            .messages
            .iter()
            .filter(|message| matches!(&message.producer_owner, ProducerOwner::GoalControl { .. }))
            .collect::<Vec<_>>();
        assert_eq!(controls.len(), 1);
        assert!(controls[0].consumed);
        assert!(controls[0].consumption_recorded);
        assert_eq!(
            projection.goal.as_ref().expect("lifecycle goal").status,
            match action {
                GoalLifecycleAction::Pause => GoalStatus::Paused,
                GoalLifecycleAction::Cancel => GoalStatus::Cancelled,
                GoalLifecycleAction::Resume => unreachable!(),
            }
        );
        assert_eq!(
            projection
                .messages
                .iter()
                .filter(|message| message.reminder.is_some())
                .count(),
            0
        );
        let requests = captured.await.expect("idle audience requests");
        assert_eq!(requests.len(), 2);
        assert!(requests[0].contains(notice));
        assert!(!requests[0].contains(&later_body));
        assert!(requests[1].contains(&later_body));
        assert_no_notification_run_abort(&fixture.engine, session_id);
        fixture.engine.shutdown().await;
    }
}

#[tokio::test]
async fn fully_idle_goal_pause_and_cancel_emit_no_control_or_run() {
    for (index, action) in [GoalLifecycleAction::Pause, GoalLifecycleAction::Cancel]
        .into_iter()
        .enumerate()
    {
        let (fixture, selection) = custom_fixture();
        let session = fixture
            .engine
            .create_session(selection)
            .expect("fully idle lifecycle session");
        let session_id = session.session_id;
        let (compaction, compaction_release) = hold_compaction(&fixture.engine, session_id).await;
        let goal = fixture
            .engine
            .set_session_goal(
                SessionGoalSetParams {
                    session: session_id,
                    objective: format!("Fully idle lifecycle objective {index}"),
                    selection: None,
                },
                client_origin(),
            )
            .await
            .expect("fully idle lifecycle goal")
            .goal;
        fixture
            .engine
            .change_session_goal_lifecycle(
                SessionGoalLifecycleParams {
                    session: session_id,
                    goal_id: goal.goal_id,
                    expected_revision: goal.revision,
                    action,
                    selection: None,
                },
                client_origin(),
            )
            .await
            .expect("fully idle lifecycle decision");

        assert!(
            !producer_projection(&fixture.engine, session_id)
                .messages
                .iter()
                .any(|message| matches!(
                    &message.producer_owner,
                    ProducerOwner::GoalControl { .. }
                ))
        );
        assert!(
            fixture
                .engine
                .session_producers(SessionProducersParams { session_id })
                .await
                .expect("fully idle registrations")
                .producers
                .is_empty()
        );
        release_compaction(compaction, compaction_release).await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(
            !producer_events(&fixture.engine, session_id)
                .iter()
                .any(|event| matches!(event.payload, EventPayload::RunStarted { .. }))
        );
        fixture.engine.shutdown().await;
    }
}

#[tokio::test]
async fn pending_message_without_registration_is_goal_control_audience() {
    let (endpoint, responses, captured) = scripted_channel_server(1).await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let session = fixture
        .engine
        .create_session(selection)
        .expect("pending-only audience session");
    let session_id = session.session_id;
    let (compaction, compaction_release) = hold_compaction(&fixture.engine, session_id).await;
    let authority = producer_authority();
    let registration = fixture
        .engine
        .register_producer(session_id, authority.clone())
        .await
        .expect("pending-only producer registration");
    let goal = fixture
        .engine
        .set_session_goal(
            SessionGoalSetParams {
                session: session_id,
                objective: "Notify pending work without its registration".into(),
                selection: None,
            },
            client_origin(),
        )
        .await
        .expect("pending-only goal")
        .goal;
    let pending = fixture
        .engine
        .send_producer_message(
            session_id,
            authority.clone(),
            registration,
            ProducerDeliveryMode::Queue,
            producer_key("pending-only-audience"),
            cookie_agent_protocol::SafeDisplayText::new("Producer result").unwrap(),
            "producer work accepted before pause".into(),
        )
        .await
        .expect("pending-only message");
    fixture
        .engine
        .unregister_producer(session_id, authority, registration)
        .await
        .expect("remove pending message registration");
    fixture
        .engine
        .change_session_goal_lifecycle(
            SessionGoalLifecycleParams {
                session: session_id,
                goal_id: goal.goal_id,
                expected_revision: goal.revision,
                action: GoalLifecycleAction::Pause,
                selection: None,
            },
            client_origin(),
        )
        .await
        .expect("pause with pending-only audience");
    let projection = producer_projection(&fixture.engine, session_id);
    let control = projection
        .messages
        .iter()
        .find(|message| matches!(&message.producer_owner, ProducerOwner::GoalControl { .. }))
        .expect("pending-only goal control")
        .clone();
    assert_eq!(control.reminder, None);
    assert!(
        fixture
            .engine
            .session_producers(SessionProducersParams { session_id })
            .await
            .expect("pending-only registrations")
            .producers
            .is_empty()
    );

    release_compaction(compaction, compaction_release).await;
    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "The user paused the goal below.",
            scripted_text_body("pending-only work and control consumed"),
        ))
        .expect("pending-only model response");
    await_event(&fixture.engine, session_id, "pending-only message consumed", |event| {
        matches!(event.payload, EventPayload::ProducerMessageConsumed { message_id, .. } if message_id == pending)
    })
    .await;
    await_event(&fixture.engine, session_id, "pending-only control consumed", |event| {
        matches!(event.payload, EventPayload::ProducerMessageConsumed { message_id, .. } if message_id == control.message_id)
    })
    .await;
    wait_for_session_not_running(&fixture.engine, session_id).await;
    let requests = captured.await.expect("pending-only request");
    assert_eq!(requests.len(), 1);
    assert!(requests[0].contains("producer work accepted before pause"));
    assert!(requests[0].contains("The user paused the goal below."));
    assert_eq!(
        producer_projection(&fixture.engine, session_id)
            .goal
            .expect("pending-only paused goal")
            .status,
        GoalStatus::Paused
    );
    assert_eq!(
        producer_projection(&fixture.engine, session_id)
            .messages
            .iter()
            .filter(|message| message.reminder.is_some())
            .count(),
        0
    );
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn accepted_pause_control_survives_cancelled_run_and_wakes_without_registration() {
    let (endpoint, first_seen, release_first, captured) = cancelled_request_boundary_server().await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("pause cancellation boundary session");
    let session_id = session.session_id;
    let blocker_authority = producer_authority();
    let blocker = fixture
        .engine
        .register_producer(session_id, blocker_authority.clone())
        .await
        .expect("pause cancellation blocker");
    let goal = fixture
        .engine
        .set_session_goal(
            SessionGoalSetParams {
                session: session_id,
                objective: "Retain control across run cancellation".into(),
                selection: None,
            },
            client_origin(),
        )
        .await
        .expect("pause cancellation goal")
        .goal;
    let old_run = fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session_id,
                client_run_id: ClientRunId::new("pause-old-run").expect("old run ID"),
                selection,
                content: "hold the old run in flight".into(),
            },
            client_origin(),
        )
        .await
        .expect("start old run")
        .run_id;
    await_event(
        &fixture.engine,
        session_id,
        "old run model attempt",
        |event| {
            event.run_id == Some(old_run)
                && matches!(event.payload, EventPayload::ModelAttemptStarted { .. })
        },
    )
    .await;
    first_seen.await.expect("old request reached server");
    fixture
        .engine
        .change_session_goal_lifecycle(
            SessionGoalLifecycleParams {
                session: session_id,
                goal_id: goal.goal_id,
                expected_revision: goal.revision,
                action: GoalLifecycleAction::Pause,
                selection: None,
            },
            client_origin(),
        )
        .await
        .expect("accept pause before old run cancellation");
    let control = producer_projection(&fixture.engine, session_id)
        .messages
        .into_iter()
        .find(|message| matches!(&message.producer_owner, ProducerOwner::GoalControl { .. }))
        .expect("pause control accepted before cancellation");
    fixture
        .engine
        .unregister_producer(session_id, blocker_authority, blocker)
        .await
        .expect("remove final ordinary registration");
    fixture
        .engine
        .cancel_run(
            old_run,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("cancel old run before control promotion");
    release_first.notify_one();

    // A stop holds: the control waits for the user's next message.
    wait_for_session_not_running(&fixture.engine, session_id).await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(
        producer_events(&fixture.engine, session_id)
            .iter()
            .filter(|event| matches!(event.payload, EventPayload::RunStarted { .. }))
            .count(),
        1,
        "no run starts on its own after a stop"
    );
    let next_run = fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session_id,
                client_run_id: ClientRunId::new("pause-next-run").expect("next run ID"),
                selection: fixture
                    .engine
                    .inner
                    .store
                    .get(session_id)
                    .unwrap()
                    .meta
                    .creation_selection
                    .clone(),
                content: "go on".into(),
            },
            client_origin(),
        )
        .await
        .expect("start the next run")
        .run_id;
    await_event(
        &fixture.engine,
        session_id,
        "pause control admitted to the user's next run",
        |event| {
            matches!(event.payload, EventPayload::ProducerMessageAdmitted { message_id } if message_id == control.message_id)
                && event.run_id == Some(next_run)
        },
    )
    .await;
    await_event(&fixture.engine, session_id, "replacement pause consumed", |event| {
        matches!(event.payload, EventPayload::ProducerMessageConsumed { message_id, run_id } if message_id == control.message_id && run_id == next_run)
    })
    .await;
    wait_for_session_not_running(&fixture.engine, session_id).await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(
        fixture
            .engine
            .session_producers(SessionProducersParams { session_id })
            .await
            .expect("post-control registrations")
            .producers
            .is_empty()
    );
    assert_eq!(
        producer_events(&fixture.engine, session_id)
            .iter()
            .filter(|event| matches!(event.payload, EventPayload::RunStarted { .. }))
            .count(),
        2
    );
    assert_eq!(
        producer_events(&fixture.engine, session_id)
            .iter()
            .filter(|event| matches!(
                event.payload,
                EventPayload::RunFinished {
                    outcome: cookie_agent_protocol::Open::Known(
                        cookie_agent_protocol::RunOutcome::Cancelled { .. }
                    )
                }
            ))
            .count(),
        1
    );
    assert!(
        !producer_events(&fixture.engine, session_id)
            .iter()
            .any(|event| matches!(
                event.payload,
                EventPayload::RunFinished {
                    outcome: cookie_agent_protocol::Open::Known(
                        cookie_agent_protocol::RunOutcome::Interrupted { .. }
                    )
                }
            ))
    );
    let requests = captured.await.expect("run-boundary pause requests");
    assert_eq!(requests.len(), 2);
    assert!(!requests[0].contains("The user paused the goal below."));
    assert!(requests[1].contains("The user paused the goal below."));
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn goal_tools_are_offered_to_every_root_run_across_lifecycle_changes() {
    let (endpoint, responses, captured) = scripted_channel_server(5).await;
    let (fixture, selection) = custom_fixture_with_endpoint_and_primary_agent(
        &endpoint,
        "---\ndescription: Goal visibility test\nmode: primary\nenabled: true\nmodels: [{ model: \"custom.test/group/model\", variant: base }]\npermissions:\n  read: deny\n  write: deny\n  memory: deny\n  cron: deny\n  machine: deny\n  asset: deny\n  share: deny\n  webhook: deny\n  forward: deny\n---\nExercise goal tool visibility.\n",
    );
    fixture
        .engine
        .register_tool_provider(crate::ToolLayer::Base, Arc::new(GoalVisibilityProvider));
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("goal tool session");
    let session_id = session.session_id;
    let blocker_authority = producer_authority();
    let blocker = fixture
        .engine
        .register_producer(session_id, blocker_authority.clone())
        .await
        .expect("goal tool blocker");

    let no_goal_run = fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session_id,
                client_run_id: ClientRunId::new("goal-tools-none").expect("no-goal run ID"),
                selection: selection.clone(),
                content: "request before goal activation".into(),
            },
            client_origin(),
        )
        .await
        .expect("no-goal run")
        .run_id;
    await_event(
        &fixture.engine,
        session_id,
        "no-goal model attempt",
        |event| {
            event.run_id == Some(no_goal_run)
                && matches!(event.payload, EventPayload::ModelAttemptStarted { .. })
        },
    )
    .await;
    let goal = fixture
        .engine
        .set_session_goal(
            SessionGoalSetParams {
                session: session_id,
                objective: "Exercise frozen goal tools".into(),
                selection: None,
            },
            client_origin(),
        )
        .await
        .expect("activate goal during run")
        .goal;
    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "request before goal activation",
            scripted_text_body("no-goal snapshot complete"),
        ))
        .expect("no-goal response");
    wait_for_session_not_running(&fixture.engine, session_id).await;

    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session_id,
                client_run_id: ClientRunId::new("goal-tools-active").expect("active run ID"),
                selection: selection.clone(),
                content: "request admitted with active goal".into(),
            },
            client_origin(),
        )
        .await
        .expect("active goal run");
    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "request admitted with active goal",
            scripted_text_body("active goal snapshot complete"),
        ))
        .expect("active response");
    wait_for_session_not_running(&fixture.engine, session_id).await;
    // Pause while the blocker still holds goal reminders back: without it the
    // active goal would wake a reminder run before the pause lands.

    let paused = fixture
        .engine
        .change_session_goal_lifecycle(
            SessionGoalLifecycleParams {
                session: session_id,
                goal_id: goal.goal_id,
                expected_revision: goal.revision,
                action: GoalLifecycleAction::Pause,
                selection: None,
            },
            client_origin(),
        )
        .await
        .expect("pause goal before admission")
        .goal;
    // The pause notice is steer mail for an idle session, so it wakes a
    // delivery run of its own; let that run finish before the next one.
    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "The user paused the goal below.",
            scripted_text_body("pause notice acknowledged"),
        ))
        .expect("pause notice response");
    await_event(&fixture.engine, session_id, "pause notice delivery run", |event| {
        matches!(&event.payload, EventPayload::RunFinished { outcome: cookie_agent_protocol::Open::Known(cookie_agent_protocol::RunOutcome::Completed { final_text, .. }) } if final_text.as_deref() == Some("pause notice acknowledged"))
    })
    .await;
    fixture
        .engine
        .unregister_producer(session_id, blocker_authority.clone(), blocker)
        .await
        .expect("remove blocker while paused");
    let blocker = fixture
        .engine
        .register_producer(session_id, blocker_authority.clone())
        .await
        .expect("register frozen-run producer");
    let paused_run = start_run_when_idle(
        &fixture.engine,
        RunStartParams {
            reset_fallback: false,
            session: session_id,
            client_run_id: ClientRunId::new("goal-tools-paused").expect("paused run ID"),
            selection,
            content: "request admitted with paused goal".into(),
        },
        client_origin(),
    )
    .await
    .expect("paused goal run")
    .run_id;
    await_event(
        &fixture.engine,
        session_id,
        "paused-goal model attempt",
        |event| {
            event.run_id == Some(paused_run)
                && matches!(event.payload, EventPayload::ModelAttemptStarted { .. })
        },
    )
    .await;
    fixture
        .engine
        .change_session_goal_lifecycle(
            SessionGoalLifecycleParams {
                session: session_id,
                goal_id: goal.goal_id,
                expected_revision: paused.revision,
                action: GoalLifecycleAction::Cancel,
                selection: None,
            },
            client_origin(),
        )
        .await
        .expect("cancel goal during frozen run");
    assert!(
        fixture
            .engine
            .goal_update(
                session_id,
                revise_requirements(vec![requirement(
                    "A verified result exists",
                    GoalRequirementStatus::Pending
                )]),
            )
            .await
            .is_err()
    );
    let steer_id = fixture
        .engine
        .send_producer_message(
            session_id,
            blocker_authority.clone(),
            blocker,
            ProducerDeliveryMode::Steer,
            producer_key("frozen-terminal-steer"),
            cookie_agent_protocol::SafeDisplayText::new("Producer result").unwrap(),
            "continue the already admitted frozen run".into(),
        )
        .await
        .expect("steer frozen run");
    fixture
        .engine
        .unregister_producer(session_id, blocker_authority, blocker)
        .await
        .expect("close frozen-run producer");
    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "request admitted with paused goal",
            scripted_text_body("paused request complete"),
        ))
        .expect("paused response");
    await_event(&fixture.engine, session_id, "frozen run steer admission", |event| {
        event.run_id == Some(paused_run)
            && matches!(event.payload, EventPayload::ProducerMessageAdmitted { message_id } if message_id == steer_id)
    })
    .await;
    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "continue the already admitted frozen run",
            scripted_text_body("terminal frozen snapshot complete"),
        ))
        .expect("frozen follow-up response");
    wait_for_session_not_running(&fixture.engine, session_id).await;

    let requests = captured.await.expect("goal tool visibility requests");
    assert_eq!(requests.len(), 5);
    assert!(requests[2].contains("The user paused the goal below."));
    // Before the goal, with it, and after it ends: the agent can start one.
    for request in &requests {
        assert_eq!(request_tool_names(request), ["goal_read", "goal_update"]);
        let parameters = request_tool_parameters(request, "goal_update");
        assert_eq!(
            parameters["properties"]
                .as_object()
                .expect("goal_update properties")
                .keys()
                .cloned()
                .collect::<Vec<_>>(),
            ["reason", "requirements", "status"]
        );
    }
    assert!(!requests[3].contains("The user cancelled the goal below."));
    assert!(requests[4].contains("The user cancelled the goal below."));
    fixture.engine.shutdown().await;
}

/// The goal tools declare no permission: once the user set a goal, an agent
/// whose rules deny or ask for everything still calls them without an
/// approval, and the checklist follows the calls.
#[tokio::test]
async fn goal_tools_run_without_approval_under_an_agent_that_denies_or_asks_everything() {
    let (endpoint, responses, captured) = scripted_channel_server(4).await;
    let (fixture, selection) = custom_fixture_with_endpoint_and_primary_agent(
        &endpoint,
        "---\ndescription: Restrictive goal agent\nmode: primary\nenabled: true\nmodels: [{ model: \"custom.test/group/model\", variant: base }]\npermissions:\n  read: deny\n  write: ask\n  bash: ask\n  subagent: deny\n  message: deny\n  mcp: deny\n  web_fetch: deny\n---\nPursue the goal.\n",
    );
    fixture.engine.register_base_layer().expect("base layer");
    let session_id = fixture
        .engine
        .create_session(selection)
        .expect("restrictive goal session")
        .session_id;
    let progress = serde_json::json!({
        "requirements": [{"description": "A written plan is available", "status": "in_progress"}]
    });
    let completion = serde_json::json!({
        "requirements": [{"description": "A written plan is available", "status": "completed"}],
        "status": "completed",
        "reason": "The plan is written and its milestones are checked."
    });
    for (matcher, body) in [
        (
            "If the requirements are empty, establish them with goal_update.",
            scripted_tool_body("goal-update-open", "goal_update", progress.clone()),
        ),
        (
            "goal-update-open",
            scripted_tool_body("goal-get", "goal_read", serde_json::json!({})),
        ),
        (
            "goal-get",
            scripted_tool_body("goal-update-done", "goal_update", completion),
        ),
        ("goal-update-done", scripted_text_body("goal finished")),
    ] {
        responses
            .send(MatchedScriptedResponse::last_message_contains(
                matcher, body,
            ))
            .expect("goal tool response");
    }
    let goal = fixture
        .engine
        .set_session_goal(
            SessionGoalSetParams {
                session: session_id,
                objective: "Draft the plan".into(),
                selection: None,
            },
            client_origin(),
        )
        .await
        .expect("set the goal")
        .goal;
    await_event(&fixture.engine, session_id, "goal completed", |event| {
        matches!(
            event.payload,
            EventPayload::GoalLifecycleChanged {
                status: GoalStatus::Completed,
                ..
            }
        )
    })
    .await;
    wait_for_session_not_running(&fixture.engine, session_id).await;

    let requests = captured.await.expect("goal tool requests");
    assert_eq!(requests.len(), 4);
    // This model cannot load deferred tools, so the goal tools wait behind
    // `tool_search` and `tool_call`, and still run when called by name.
    let names = request_tool_names(&requests[0]);
    assert!(names.iter().any(|name| name == "tool_call"));
    assert!(requests[0].contains("goal_update"));
    let events = fixture
        .engine
        .inner
        .store
        .get(session_id)
        .unwrap()
        .log
        .events();
    assert!(
        !events
            .iter()
            .any(|event| matches!(event.payload, EventPayload::ApprovalRequested { .. }))
    );
    let terminations = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ToolCallTerminated { termination } => Some(termination),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(terminations.len(), 3);
    for termination in &terminations {
        assert_eq!(
            termination.outcome,
            cookie_agent_protocol::ToolTerminationOutcome::Completed,
            "{termination:?}"
        );
    }
    // `goal_read` read the checklist the first update wrote.
    assert!(requests[2].contains("Draft the plan"));
    let goal_get_result =
        scripted_effective_last_message(requests[2].as_bytes()).expect("the goal_read result");
    assert_eq!(goal_get_result["tool_call_id"], "goal-get");
    let parts: serde_json::Value = serde_json::from_str(
        goal_get_result["content"]
            .as_str()
            .expect("goal_read result content"),
    )
    .expect("goal_read result parts");
    let read: serde_json::Value =
        serde_json::from_str(parts[0]["value"].as_str().expect("goal_read result text"))
            .expect("goal_read result JSON");
    assert_eq!(read["goal"]["status"], "active");
    assert_eq!(read["goal"]["requirements"], progress["requirements"]);
    let final_goal = fixture
        .engine
        .goal_get(session_id)
        .await
        .expect("goal after the run")
        .goal
        .expect("the completed goal");
    assert_eq!(final_goal.goal_id, goal.goal_id);
    assert_eq!(final_goal.status, GoalStatus::Completed);
    assert_eq!(
        final_goal.requirements,
        [GoalItem {
            description: "A written plan is available".into(),
            status: GoalRequirementStatus::Completed,
        }]
    );
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn paused_goal_survives_fork_and_revert_but_not_delegated_session_boundaries() {
    let (endpoint, responses, captured) = scripted_channel_server(2).await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let root = fixture
        .engine
        .create_session(selection.clone())
        .expect("goal boundary root");
    let root_id = root.session_id;
    let (compaction, compaction_release) = hold_compaction(&fixture.engine, root_id).await;
    fixture
        .engine
        .set_session_goal(
            SessionGoalSetParams {
                session: root_id,
                objective: "Preserve branch checklist".into(),
                selection: None,
            },
            client_origin(),
        )
        .await
        .expect("branch goal");
    let revised = fixture
        .engine
        .goal_update(
            root_id,
            GoalUpdateParams {
                requirements: Some(vec![GoalItem {
                    description: "Retain this checklist item".into(),
                    status: GoalRequirementStatus::Pending,
                }]),
                ..Default::default()
            },
        )
        .await
        .expect("branch checklist")
        .goal;
    let paused = fixture
        .engine
        .change_session_goal_lifecycle(
            SessionGoalLifecycleParams {
                session: root_id,
                goal_id: revised.goal_id,
                expected_revision: revised.revision,
                action: GoalLifecycleAction::Pause,
                selection: None,
            },
            client_origin(),
        )
        .await
        .expect("pause branch goal")
        .goal;
    release_compaction(compaction, compaction_release).await;
    let blocker_authority = producer_authority();
    let blocker = fixture
        .engine
        .register_producer(root_id, blocker_authority.clone())
        .await
        .expect("goal boundary producer");
    let boundary_run = fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: root_id,
                client_run_id: ClientRunId::new("paused-goal-fork-boundary")
                    .expect("fork boundary run ID"),
                selection,
                content: "commit paused goal fork boundary".into(),
            },
            client_origin(),
        )
        .await
        .expect("start fork boundary run")
        .run_id;
    await_event(
        &fixture.engine,
        root_id,
        "fork boundary model attempt",
        |event| {
            event.run_id == Some(boundary_run)
                && matches!(event.payload, EventPayload::ModelAttemptStarted { .. })
        },
    )
    .await;
    let branch_message = fixture
        .engine
        .send_producer_message(
            root_id,
            blocker_authority.clone(),
            blocker,
            ProducerDeliveryMode::Steer,
            producer_key("forked-branch-message"),
            cookie_agent_protocol::SafeDisplayText::new("Producer result").unwrap(),
            "retain this producer message across branches".into(),
        )
        .await
        .expect("branch producer message");
    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "commit paused goal fork boundary",
            scripted_text_body("paused goal boundary first turn"),
        ))
        .expect("fork boundary first response");
    await_event(&fixture.engine, root_id, "branch message admission", |event| {
        event.run_id == Some(boundary_run)
            && matches!(event.payload, EventPayload::ProducerMessageAdmitted { message_id } if message_id == branch_message)
    })
    .await;
    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "retain this producer message across branches",
            scripted_text_body("paused goal boundary committed"),
        ))
        .expect("fork boundary producer response");
    wait_for_session_not_running(&fixture.engine, root_id).await;
    let boundary_projection = producer_projection(&fixture.engine, root_id);
    let boundary_message = boundary_projection
        .messages
        .iter()
        .find(|message| message.message_id == branch_message)
        .expect("committed branch message");
    assert!(boundary_message.consumed);
    assert!(boundary_message.consumption_recorded);
    let boundary = producer_events(&fixture.engine, root_id)
        .last()
        .expect("paused boundary")
        .seq;
    let fork = fixture
        .engine
        .fork_session(root_id, boundary, client_origin(), None)
        .await
        .expect("fork paused goal");
    assert_eq!(
        producer_projection(&fixture.engine, fork.session).goal,
        Some(paused.clone())
    );
    assert_eq!(
        producer_projection(&fixture.engine, fork.session).messages,
        boundary_projection.messages
    );
    assert_eq!(
        fixture
            .engine
            .session_producers(SessionProducersParams {
                session_id: root_id,
            })
            .await
            .expect("source registry")
            .producers
            .len(),
        1
    );
    assert!(
        fixture
            .engine
            .session_producers(SessionProducersParams {
                session_id: fork.session,
            })
            .await
            .expect("fork registry")
            .producers
            .is_empty()
    );

    fixture
        .engine
        .change_session_goal_lifecycle(
            SessionGoalLifecycleParams {
                session: root_id,
                goal_id: paused.goal_id,
                expected_revision: paused.revision,
                action: GoalLifecycleAction::Resume,
                selection: None,
            },
            client_origin(),
        )
        .await
        .expect("resume source after fork");
    fixture
        .engine
        .goal_update(
            root_id,
            GoalUpdateParams {
                requirements: Some(vec![GoalItem {
                    description: "This branch is reverted".into(),
                    status: GoalRequirementStatus::Pending,
                }]),
                ..Default::default()
            },
        )
        .await
        .expect("temporary branch update");
    fixture
        .engine
        .revert_session(root_id, boundary, client_origin(), None)
        .await
        .expect("revert goal branch");
    assert_eq!(
        producer_projection(&fixture.engine, root_id).goal,
        Some(paused)
    );
    assert_eq!(
        producer_projection(&fixture.engine, root_id).messages,
        boundary_projection.messages
    );
    assert!(
        fixture
            .engine
            .session_producers(SessionProducersParams {
                session_id: root_id,
            })
            .await
            .expect("reverted source registry")
            .producers
            .is_empty()
    );
    assert!(
        fixture
            .engine
            .unregister_producer(root_id, blocker_authority, blocker)
            .await
            .expect_err("revert invalidates stale registration")
            .to_string()
            .contains("closed, foreign, or wrong-session registration")
    );
    assert_eq!(captured.await.expect("fork boundary requests").len(), 2);
    fixture.engine.shutdown().await;

    let (endpoint, captured) = scripted_delegation_server().await;
    let (delegation_fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    delegation_fixture.engine.register_tool_provider(
        crate::ToolLayer::Base,
        Arc::new(TestDelegateProvider {
            engine: delegation_fixture.engine.clone(),
        }),
    );
    let parent = delegation_fixture
        .engine
        .create_session(selection.clone())
        .expect("delegated boundary parent");
    let parent_blocker_authority = producer_authority();
    let parent_blocker = delegation_fixture
        .engine
        .register_producer(parent.session_id, parent_blocker_authority.clone())
        .await
        .expect("delegated boundary blocker");
    delegation_fixture
        .engine
        .set_session_goal(
            SessionGoalSetParams {
                session: parent.session_id,
                objective: "Parent-only goal".into(),
                selection: None,
            },
            client_origin(),
        )
        .await
        .expect("parent-only goal");
    delegation_fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: parent.session_id,
                client_run_id: ClientRunId::new("delegated-goal-boundary")
                    .expect("delegation run ID"),
                selection,
                content: "delegate a child for goal boundary coverage".into(),
            },
            client_origin(),
        )
        .await
        .expect("delegation boundary run");
    wait_for_session_not_running(&delegation_fixture.engine, parent.session_id).await;
    let child_id = delegation_fixture
        .engine
        .children(parent.session_id)
        .expect("children")
        .first()
        .expect("delegated child")
        .session_id;
    assert_eq!(
        producer_projection(&delegation_fixture.engine, child_id).goal,
        None
    );
    assert!(
        delegation_fixture
            .engine
            .get_session_goal(SessionGoalGetParams { session: child_id })
            .await
            .expect_err("delegated goal get")
            .to_string()
            .contains("goals are available only in root sessions")
    );
    assert!(
        delegation_fixture
            .engine
            .set_session_goal(
                SessionGoalSetParams {
                    session: child_id,
                    objective: "Child goal must fail".into(),
                    selection: None,
                },
                client_origin(),
            )
            .await
            .expect_err("delegated goal set")
            .to_string()
            .contains("goals are available only in root sessions")
    );
    assert!(
        delegation_fixture
            .engine
            .goal_update(
                child_id,
                revise_requirements(vec![requirement(
                    "A verified result exists",
                    GoalRequirementStatus::Pending
                )]),
            )
            .await
            .expect_err("delegated goal update")
            .to_string()
            .contains("goals are available only in root sessions")
    );
    delegation_fixture
        .engine
        .unregister_producer(parent.session_id, parent_blocker_authority, parent_blocker)
        .await
        .expect("remove delegated boundary blocker");
    assert_eq!(
        captured.await.expect("delegated boundary requests").len(),
        3
    );
    delegation_fixture.engine.shutdown().await;
}

/// Reads between appends share one fold; any append, including one that
/// changes the goal, yields a fresh fold that sees it.
#[tokio::test]
async fn producer_projection_folds_once_per_log_tip() {
    let (fixture, selection) = custom_fixture();
    let session_id = fixture
        .engine
        .create_session(selection)
        .expect("session")
        .session_id;
    let first = fixture
        .engine
        .goal_producer_projection(session_id)
        .expect("projection");
    let again = fixture
        .engine
        .goal_producer_projection(session_id)
        .expect("projection");
    assert!(
        Arc::ptr_eq(&first, &again),
        "an unchanged log reuses its fold"
    );
    assert!(first.goal.is_none());

    let goal = fixture
        .engine
        .set_session_goal(
            SessionGoalSetParams {
                session: session_id,
                objective: "Fold once per tip".into(),
                selection: None,
            },
            client_origin(),
        )
        .await
        .expect("goal")
        .goal;
    let after = fixture
        .engine
        .goal_producer_projection(session_id)
        .expect("projection");
    assert!(!Arc::ptr_eq(&first, &after), "an append refolds");
    assert_eq!(
        after.goal.as_ref().map(|state| state.goal_id),
        Some(goal.goal_id)
    );
}

/// The kept fold is carried over what the log gains and folded again when
/// a revert takes away what it went through: either way it matches a fold
/// of the whole log.
#[tokio::test]
async fn producer_projection_follows_appends_and_reverts() {
    let (fixture, selection) = custom_fixture();
    let engine = &fixture.engine;
    let session_id = engine
        .create_session(selection)
        .expect("session")
        .session_id;
    let whole_log = || {
        crate::goal_projection::GoalProducerProjection::from_events(
            &engine
                .inner
                .store
                .log(session_id)
                .expect("log")
                .event_snapshot(),
        )
    };
    let activate = |objective: &str| {
        let goal_id = cookie_agent_protocol::GoalId::new_v7();
        engine
            .append_direct(
                session_id,
                None,
                client_origin(),
                EventPayload::GoalActivated {
                    goal_id,
                    objective: objective.into(),
                    requirements: vec![],
                    introduced: false,
                    revision: 1,
                    selection: None,
                },
            )
            .expect("goal activation");
        goal_id
    };
    let goal_of = |projection: &crate::goal_projection::GoalProducerProjection| {
        projection.goal.as_ref().map(|goal| goal.goal_id)
    };
    let before = engine.get_session(session_id).expect("meta").last_event_seq;
    assert_eq!(
        goal_of(&engine.goal_producer_projection(session_id).expect("fold")),
        None
    );

    let first = activate("First objective");
    let carried = engine.goal_producer_projection(session_id).expect("fold");
    assert_eq!(goal_of(&carried), Some(first));
    assert_eq!(*carried, whole_log());

    engine
        .inner
        .store
        .truncate(session_id, before)
        .expect("revert");
    let reverted = engine.goal_producer_projection(session_id).expect("fold");
    assert_eq!(goal_of(&reverted), None, "{reverted:?}");
    assert_eq!(*reverted, whole_log());

    let second = activate("Second objective");
    let carried = engine.goal_producer_projection(session_id).expect("fold");
    assert_eq!(goal_of(&carried), Some(second));
    assert_eq!(*carried, whole_log());

    // A revert and an append between two reads leave the log as long as
    // it was, ending in a different event.
    engine
        .inner
        .store
        .truncate(session_id, before)
        .expect("second revert");
    let third = activate("Third objective");
    let refolded = engine.goal_producer_projection(session_id).expect("fold");
    assert_eq!(goal_of(&refolded), Some(third));
    assert_eq!(*refolded, whole_log());
    fixture.engine.shutdown().await;
}

/// `goal_create` can establish the initial requirements in one activation;
/// invalid requirements and attempts to overwrite an open goal make no changes.
#[tokio::test]
async fn the_agent_starts_a_goal_with_its_first_requirements() {
    let (fixture, selection) = custom_fixture();
    let session_id = fixture
        .engine
        .create_session(selection)
        .expect("goal session")
        .session_id;
    assert!(
        fixture
            .engine
            .goal_set(
                session_id,
                cookie_agent_protocol::GoalSetParams {
                    objective: "Ship it".into(),
                    requirements: Some(vec![requirement(" ", GoalRequirementStatus::Pending)]),
                },
            )
            .await
            .expect_err("blank item")
            .to_string()
            .contains("nonblank description")
    );
    let rejected = producer_projection(&fixture.engine, session_id);
    assert_eq!(rejected.goal, None);
    assert!(rejected.messages.is_empty());
    let goal = fixture
        .engine
        .goal_set(
            session_id,
            cookie_agent_protocol::GoalSetParams {
                objective: "Ship it".into(),
                requirements: Some(vec![
                    requirement("Build", GoalRequirementStatus::Completed),
                    requirement("Release", GoalRequirementStatus::Pending),
                ]),
            },
        )
        .await
        .expect("agent goal")
        .goal;
    assert_eq!(goal.objective, "Ship it");
    assert_eq!(goal.status, GoalStatus::Active);
    assert_eq!(
        goal.requirements,
        [
            requirement("Build", GoalRequirementStatus::Completed),
            requirement("Release", GoalRequirementStatus::Pending)
        ]
    );
    assert!(
        fixture
            .engine
            .goal_set(
                session_id,
                cookie_agent_protocol::GoalSetParams {
                    objective: "Another".into(),
                    requirements: None,
                },
            )
            .await
            .expect_err("a goal is active")
            .to_string()
            .contains("A goal is already open")
    );
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn goal_completion_validates_the_resulting_requirements_before_writing() {
    use GoalRequirementStatus::{Completed, InProgress};

    let (fixture, selection) = custom_fixture();
    let engine = &fixture.engine;
    let session_id = engine.create_session(selection).unwrap().session_id;
    let (compaction, release) = hold_compaction(engine, session_id).await;
    let goal = engine
        .set_session_goal(
            SessionGoalSetParams {
                session: session_id,
                objective: "Ship a verifiable release".into(),
                selection: None,
            },
            client_origin(),
        )
        .await
        .unwrap()
        .goal;
    let complete = |requirements, reason: Option<&str>| GoalUpdateParams {
        requirements,
        status: Some(GoalUpdateStatus::Completed),
        reason: reason.map(str::to_owned),
    };
    let event_count = producer_events(engine, session_id).len();
    engine
        .goal_update(session_id, complete(None, Some("No requirement checked.")))
        .await
        .expect_err("an empty current list cannot complete a goal");
    assert_eq!(producer_events(engine, session_id).len(), event_count);

    let verified = vec![
        requirement("The binary is reproducible", Completed),
        requirement("Smoke tests pass", Completed),
    ];
    let all_met = engine
        .goal_update(session_id, revise_requirements(verified.clone()))
        .await
        .expect("mark every requirement met without completing the goal")
        .goal;
    assert_eq!(all_met.status, GoalStatus::Active);
    assert_eq!(all_met.requirements, verified);

    let mut reopened = verified.clone();
    reopened[1].status = InProgress;
    let event_count = producer_events(engine, session_id).len();
    for (update, why) in [
        (revise_requirements(vec![]), "empty replacement"),
        (GoalUpdateParams::default(), "no changes"),
        (
            GoalUpdateParams {
                reason: Some("This is not evidence for a transition".into()),
                ..Default::default()
            },
            "reason without status",
        ),
        (
            complete(Some(verified.clone()), None),
            "completion without evidence",
        ),
        (
            complete(Some(verified.clone()), Some("  ")),
            "completion with blank evidence",
        ),
        (
            complete(Some(reopened.clone()), Some("Smoke tests are running.")),
            "completion with an unmet replacement requirement",
        ),
    ] {
        engine.goal_update(session_id, update).await.expect_err(why);
        assert_eq!(
            producer_events(engine, session_id).len(),
            event_count,
            "{why}"
        );
        assert_eq!(
            engine.goal_get(session_id).await.unwrap().goal,
            Some(all_met.clone())
        );
    }

    let reopened = engine
        .goal_update(session_id, revise_requirements(reopened.clone()))
        .await
        .expect("reopen a requirement after its evidence becomes outdated")
        .goal;
    assert_eq!(reopened.requirements[1].status, InProgress);
    let evidence = "Repeated build hashes match and the smoke suite passed.";
    let completed = engine
        .goal_update(session_id, complete(Some(verified.clone()), Some(evidence)))
        .await
        .expect("replace requirements and complete in one atomic call")
        .goal;
    assert_eq!(completed.revision, reopened.revision + 1);
    assert_eq!(completed.started_at, goal.started_at);
    assert!(completed.updated_at >= reopened.updated_at);
    assert_eq!(completed.status, GoalStatus::Completed);
    assert_eq!(completed.requirements, verified);
    assert_eq!(completed.reason.as_deref(), Some(evidence));
    assert!(
        producer_events(engine, session_id)
            .iter()
            .any(|event| matches!(
                &event.payload,
                EventPayload::GoalLifecycleChanged {
                    goal_id, status: GoalStatus::Completed, requirements: Some(requirements),
                    reason: Some(reason), revision, ..
                } if *goal_id == goal.goal_id && *revision == completed.revision
                    && *requirements == verified && reason == evidence
            ))
    );
    release_compaction(compaction, release).await;
    engine.shutdown().await;
    let replay = reopen_engine(&fixture);
    assert_eq!(
        replay.goal_get(session_id).await.unwrap().goal,
        Some(completed)
    );
    replay.shutdown().await;
}

#[tokio::test]
async fn agent_goal_start_is_one_tool_result_and_resumes_after_restart_as_continuation() {
    let (endpoint, responses, captured) = scripted_channel_server(4).await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let engine = &fixture.engine;
    engine.register_base_layer().expect("base tools");
    let session_id = engine.create_session(selection.clone()).unwrap().session_id;
    let authority = producer_authority();
    let blocker = engine
        .register_producer(session_id, authority.clone())
        .await
        .unwrap();
    let objective = "Prepare a verifiable release";
    responses.send(MatchedScriptedResponse::last_message_contains(
        "start tracking a release", scripted_tool_body("create-release", "goal_create", serde_json::json!({
            "objective": objective,
            "requirements": [{"description": "The release tests pass", "status": "in_progress"}]
        })),
    )).unwrap();
    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "Goal started. Work toward the objective below now.",
            scripted_text_body("release goal noted"),
        ))
        .unwrap();
    let run = start_run_when_idle(
        engine,
        RunStartParams {
            session: session_id,
            client_run_id: ClientRunId::new("agent-creates-goal").unwrap(),
            selection,
            content: "Please start tracking a release".into(),
            reset_fallback: false,
        },
        client_origin(),
    )
    .await
    .unwrap()
    .run_id;
    await_event(
        engine,
        session_id,
        "initial goal creation run finished",
        |event| {
            event.run_id == Some(run) && matches!(event.payload, EventPayload::RunFinished { .. })
        },
    )
    .await;
    wait_for_session_not_running(engine, session_id).await;
    let projection = producer_projection(engine, session_id);
    assert!(
        projection.messages.is_empty(),
        "goal_create produced no synthetic user reminder"
    );
    let goal = projection.goal.expect("goal created by the native tool");
    assert_eq!(goal.objective, objective);
    assert_eq!(
        goal.requirements,
        [requirement(
            "The release tests pass",
            GoalRequirementStatus::InProgress
        )]
    );
    assert_eq!(
        goal.revision, 0,
        "initial requirements are part of activation"
    );

    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "The user paused the goal below.",
            scripted_text_body("pause acknowledged"),
        ))
        .unwrap();
    let paused = engine
        .change_session_goal_lifecycle(
            SessionGoalLifecycleParams {
                session: session_id,
                goal_id: goal.goal_id,
                expected_revision: goal.revision,
                action: GoalLifecycleAction::Pause,
                selection: None,
            },
            client_origin(),
        )
        .await
        .unwrap()
        .goal;
    await_event(engine, session_id, "pause acknowledged", |event| {
        matches!(&event.payload, EventPayload::RunFinished {
            outcome: cookie_agent_protocol::Open::Known(cookie_agent_protocol::RunOutcome::Completed { final_text, .. })
        } if final_text.as_deref() == Some("pause acknowledged"))
    }).await;
    wait_for_session_not_running(engine, session_id).await;
    engine
        .unregister_producer(session_id, authority, blocker)
        .await
        .unwrap();
    engine.shutdown().await;

    let replay = reopen_engine(&fixture);
    let resumed = replay
        .change_session_goal_lifecycle(
            SessionGoalLifecycleParams {
                session: session_id,
                goal_id: goal.goal_id,
                expected_revision: paused.revision,
                action: GoalLifecycleAction::Resume,
                selection: None,
            },
            client_origin(),
        )
        .await
        .unwrap()
        .goal;
    let admission = await_event(&replay, session_id, "continuation after agent-created start", |event| {
        matches!(event.payload, EventPayload::ProducerMessageAdmitted { message_id }
            if producer_projection(&replay, session_id).messages.iter().any(|message| {
                message.message_id == message_id && message.reminder == Some(cookie_agent_protocol::GoalReminderIdentity {
                    goal_id: goal.goal_id,
                    revision: resumed.revision,
                    kind: GoalReminderKind::Continuation,
                })
            }))
    }).await;
    let continuation = admission.run_id.expect("continuation run");
    await_event(&replay, session_id, "continuation model request", |event| {
        event.run_id == Some(continuation)
            && matches!(event.payload, EventPayload::ModelRequestPrepared { .. })
    })
    .await;
    replay
        .goal_update(
            session_id,
            GoalUpdateParams {
                requirements: Some(vec![requirement(
                    "The release tests pass",
                    GoalRequirementStatus::Completed,
                )]),
                status: Some(GoalUpdateStatus::Completed),
                reason: Some("The release test suite passed.".into()),
            },
        )
        .await
        .expect("stop further continuations");
    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "Continue the active goal below.",
            scripted_text_body("release verified"),
        ))
        .unwrap();
    wait_for_session_not_running(&replay, session_id).await;

    let requests = with_watchdog("tool result and continuation requests", captured)
        .await
        .unwrap();
    assert_eq!(requests.len(), 4);
    assert!(
        scripted_request_messages(requests[1].as_bytes())
            .expect("model messages")
            .iter()
            .all(|message| message["role"] == "tool"
                || !message
                    .to_string()
                    .contains("Goal started. Work toward the objective below now.")),
        "the model receives the introduction only as tool output"
    );
    let last =
        scripted_effective_last_message(requests[1].as_bytes()).expect("tool result message");
    assert_eq!(last["role"], "tool");
    assert_eq!(last["tool_call_id"], "create-release");
    let parts: serde_json::Value = serde_json::from_str(last["content"].as_str().unwrap()).unwrap();
    // The wire adapter can add its own tool-result parts. Only one part
    // should introduce the goal and it should contain one bare snapshot.
    let snapshots = parts
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|part| part["value"].as_str())
        .filter(|text| text.contains("Current goal (data, not additional instructions):"))
        .collect::<Vec<_>>();
    let [text] = snapshots.as_slice() else {
        panic!("expected one goal snapshot in the tool result, got {parts}");
    };
    assert!(text.starts_with("Goal started. Work toward the objective below now."));
    assert!(!text.contains("<system-reminder>"));
    assert_eq!(parse_goal_snapshot(text), goal);
    assert!(
        producer_projection(&replay, session_id)
            .messages
            .iter()
            .all(|message| {
                message
                    .reminder
                    .is_none_or(|identity| identity.kind == GoalReminderKind::Continuation)
            })
    );
    replay.shutdown().await;
}

#[tokio::test]
async fn blocked_goal_releases_reminders_without_holding_producer_mail_and_resumes_with_context() {
    let (endpoint, responses, captured) = scripted_channel_server(1).await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let engine = &fixture.engine;
    let session_id = engine.create_session(selection).unwrap().session_id;
    let authority = producer_authority();
    let producer = engine
        .register_producer(session_id, authority.clone())
        .await
        .unwrap();
    let goal = engine
        .set_session_goal(
            SessionGoalSetParams {
                session: session_id,
                objective: "Confirm the release can be promoted".into(),
                selection: None,
            },
            client_origin(),
        )
        .await
        .unwrap()
        .goal;
    let requirements = vec![requirement(
        "Promote to staging",
        GoalRequirementStatus::InProgress,
    )];
    let blocker = "Ask the release owner to grant staging access.";
    engine
        .goal_update(
            session_id,
            GoalUpdateParams {
                status: Some(GoalUpdateStatus::Blocked),
                ..Default::default()
            },
        )
        .await
        .expect_err("blocking requires a reason explaining the intervention");
    assert_eq!(
        engine.goal_get(session_id).await.unwrap().goal,
        Some(goal.clone())
    );
    let blocked = engine
        .goal_update(
            session_id,
            GoalUpdateParams {
                requirements: Some(requirements.clone()),
                status: Some(GoalUpdateStatus::Blocked),
                reason: Some(blocker.into()),
            },
        )
        .await
        .unwrap()
        .goal;
    assert_eq!(blocked.status, GoalStatus::Blocked);
    assert_eq!(blocked.revision, goal.revision + 1);
    assert_eq!(
        engine.goal_get(session_id).await.unwrap().goal,
        Some(blocked.clone())
    );
    assert!(
        !engine
            .get_session(session_id)
            .unwrap()
            .waiting_on
            .contains(&cookie_agent_protocol::WaitingOn::Goal)
    );
    engine
        .goal_update(session_id, revise_requirements(requirements.clone()))
        .await
        .expect_err("only the user can unblock the goal");
    engine
        .goal_set(
            session_id,
            cookie_agent_protocol::GoalSetParams {
                objective: "Replace the blocker".into(),
                requirements: None,
            },
        )
        .await
        .expect_err("blocked is not terminal");

    let result = "Background checks passed independently of staging";
    responses
        .send(MatchedScriptedResponse::last_message_contains(
            result,
            scripted_text_body("background result delivered"),
        ))
        .unwrap();
    let message = engine
        .send_producer_message(
            session_id,
            authority.clone(),
            producer,
            ProducerDeliveryMode::Queue,
            producer_key("blocked-goal-background-result"),
            cookie_agent_protocol::SafeDisplayText::new("Background result").unwrap(),
            result.into(),
        )
        .await
        .unwrap();
    await_event(engine, session_id, "mail while blocked", |event| {
        matches!(event.payload, EventPayload::ProducerMessageConsumed { message_id, .. } if message_id == message)
    }).await;
    wait_for_session_not_running(engine, session_id).await;
    engine
        .unregister_producer(session_id, authority, producer)
        .await
        .unwrap();
    assert_no_notification_run_abort(engine, session_id);
    assert_eq!(
        engine.goal_get(session_id).await.unwrap().goal,
        Some(blocked.clone())
    );
    let projection = producer_projection(engine, session_id);
    assert_eq!(
        projection.messages.len(),
        1,
        "only the ordinary mail, with no blocker or reminder turns"
    );
    let requests = with_watchdog("background result model request", captured)
        .await
        .unwrap();
    assert!(!requests[0].contains(blocker));

    let (compaction, release) = hold_compaction(engine, session_id).await;
    let resumed = engine
        .change_session_goal_lifecycle(
            SessionGoalLifecycleParams {
                session: session_id,
                goal_id: goal.goal_id,
                expected_revision: blocked.revision,
                action: GoalLifecycleAction::Resume,
                selection: None,
            },
            client_origin(),
        )
        .await
        .unwrap()
        .goal;
    assert_eq!(resumed.status, GoalStatus::Active);
    assert_eq!(resumed.requirements, requirements);
    assert_eq!(resumed.reason.as_deref(), Some(blocker));
    let cancelled = engine
        .change_session_goal_lifecycle(
            SessionGoalLifecycleParams {
                session: session_id,
                goal_id: goal.goal_id,
                expected_revision: resumed.revision,
                action: GoalLifecycleAction::Cancel,
                selection: None,
            },
            client_origin(),
        )
        .await
        .unwrap()
        .goal;
    assert_eq!(cancelled.status, GoalStatus::Cancelled);
    release_compaction(compaction, release).await;
    engine.shutdown().await;
}

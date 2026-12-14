use std::sync::{Arc, atomic::Ordering};

use cookie_agent_protocol::{
    ApprovalDecisionSource, ApprovalFinalOutcome, ApprovalId, ApprovalInternalDecisionKind,
    ApprovalReasonCode, ApprovalRespondErrorCode, ApprovalRespondParams, ApprovalStatus,
    ApprovalUserDecision, ClientResponseId, ClientRunId, EventPayload, InternalAgentKind,
    OutputStream, PermissionAction, PermissionEffect, PermissionMode, PermissionRuleKey,
    PermissionRuleSuggestion, RunStartParams, RuntimeId, SessionStatus, ToolTerminationOutcome,
    WildcardPattern,
};

use crate::EngineError;

use super::support::*;

#[tokio::test]
async fn approval_batch_blocks_auto_allowed_tools_and_serializes_asks() {
    let (endpoint, responses, captured) = scripted_channel_server(2).await;
    responses
        .send(MatchedScriptedResponse::last_message_role(
            "user",
            scripted_tool_batch_body(&[
                (
                    "allowed-read",
                    "parallel_read",
                    serde_json::json!({"name":"allowed-read"}),
                ),
                (
                    "first-ask",
                    "parallel_bash",
                    serde_json::json!({"name":"ask-one"}),
                ),
                (
                    "denied-write",
                    "parallel_write",
                    serde_json::json!({"name":"blocked"}),
                ),
                (
                    "second-ask",
                    "parallel_bash",
                    serde_json::json!({"name":"ask-two"}),
                ),
            ]),
        ))
        .expect("approval batch response");
    responses
        .send(MatchedScriptedResponse::last_message_role(
            "tool",
            scripted_text_body("approval batch complete"),
        ))
        .expect("approval completion response");
    let (fixture, selection) = custom_fixture_with_endpoint_and_primary_agent(
        &endpoint,
        "---\ndescription: Approval batch test\nmode: primary\nenabled: true\nmodels: [{ model: \"custom.test/group/model\", variant: base }]\npermissions:\n  read: allow\n  bash: ask\n  write:\n    allowed: allow\n    \"*\": deny\n---\nResolve all asks before tools run.\n",
    );
    let state = Arc::new(ParallelToolState::default());
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestParallelToolProvider {
            state: Arc::clone(&state),
            barrier: None,
        }),
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("approval batch session");
    fixture
        .engine
        .set_permission_mode(
            session.session_id,
            PermissionMode::Ask,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("ask mode");
    let run = fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("approval-batch").expect("client run ID"),
                selection,
                content: "run approval batch".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("approval batch run")
        .run_id;

    let first = wait_for_escalated_approval(&fixture.engine, session.session_id).await;
    let first_json = serde_json::to_value(&first.request).expect("first approval JSON");
    assert_eq!(
        first_json["evaluations"][0]["trace"]["normalized_resource"],
        "ask-one"
    );
    assert_eq!(state.started.load(Ordering::SeqCst), 0);
    assert_eq!(
        fixture
            .engine
            .list_approvals(session.session_id, Some(ApprovalStatus::Escalated))
            .unwrap()
            .approvals
            .len(),
        1
    );
    approve_once(&fixture.engine, &first, "approval-batch-first").await;
    let second = wait_for_escalated_approval(&fixture.engine, session.session_id).await;
    let second_json = serde_json::to_value(&second.request).expect("second approval JSON");
    assert_eq!(
        second_json["evaluations"][0]["trace"]["normalized_resource"],
        "ask-two"
    );
    assert_eq!(state.started.load(Ordering::SeqCst), 0);
    approve_once(&fixture.engine, &second, "approval-batch-second").await;
    wait_for_session_not_running(&fixture.engine, session.session_id).await;

    assert_eq!(state.started.load(Ordering::SeqCst), 3);
    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("approval batch projection")
        .log
        .events();
    let terminations = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ToolCallTerminated { termination } if event.run_id == Some(run) => {
                Some((
                    termination.owner.model_call_id.as_str(),
                    termination.outcome,
                ))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(terminations.len(), 4);
    assert!(terminations.iter().any(|(id, outcome)| {
        *id == "denied-write" && *outcome == ToolTerminationOutcome::Failed
    }));
    assert_eq!(
        with_watchdog("captured fixture completion", captured)
            .await
            .expect("approval batch server")
            .len(),
        2
    );
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn cancellation_during_approval_terminates_batch_without_execution() {
    let (endpoint, responses, captured) = scripted_channel_server(1).await;
    responses
        .send(MatchedScriptedResponse::last_message_role(
            "user",
            scripted_tool_batch_body(&[
                (
                    "approval-cancel-read-one",
                    "parallel_read",
                    serde_json::json!({"name":"read-one"}),
                ),
                (
                    "approval-cancel-ask",
                    "parallel_bash",
                    serde_json::json!({"name":"needs-approval"}),
                ),
                (
                    "approval-cancel-read-two",
                    "parallel_read",
                    serde_json::json!({"name":"read-two"}),
                ),
            ]),
        ))
        .expect("approval cancellation response");
    let (fixture, selection) = custom_fixture_with_endpoint_and_primary_agent(
        &endpoint,
        "---\ndescription: Approval cancellation test\nmode: primary\nenabled: true\nmodels: [{ model: \"custom.test/group/model\", variant: base }]\npermissions:\n  read: allow\n  bash: ask\n---\nCancel while approval is pending.\n",
    );
    let state = Arc::new(ParallelToolState::default());
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestParallelToolProvider {
            state: Arc::clone(&state),
            barrier: None,
        }),
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("approval cancellation session");
    fixture
        .engine
        .set_permission_mode(
            session.session_id,
            PermissionMode::Ask,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("ask mode");
    let run = fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("approval-cancellation").expect("client run ID"),
                selection,
                content: "start approval batch".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("approval cancellation run")
        .run_id;
    let _approval = wait_for_escalated_approval(&fixture.engine, session.session_id).await;
    assert_eq!(state.started.load(Ordering::SeqCst), 0);
    fixture
        .engine
        .cancel_run(
            run,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("cancel run");
    wait_for_session_not_running(&fixture.engine, session.session_id).await;

    assert_eq!(state.started.load(Ordering::SeqCst), 0);
    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("approval cancellation projection")
        .log
        .events();
    let starts = events
        .iter()
        .filter(|event| {
            event.run_id == Some(run)
                && matches!(event.payload, EventPayload::ToolCallStarted { .. })
        })
        .count();
    let terminations = events
        .iter()
        .filter(|event| {
            event.run_id == Some(run)
                && matches!(event.payload, EventPayload::ToolCallTerminated { .. })
        })
        .count();
    assert_eq!((starts, terminations), (3, 3));
    assert_eq!(
        with_watchdog("captured fixture completion", captured)
            .await
            .expect("approval cancellation server")
            .len(),
        1
    );
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn internal_agent_ask_transaction_persists_escalation_and_pending_approval() {
    let (endpoint, captured) = scripted_approval_server(r#"{"decision":"ask"}"#).await;
    let (fixture, selection) = approval_fixture_with_endpoint(&endpoint);
    let executed = Arc::new(TestFlag::default());
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestWriteProvider {
            executed: Arc::clone(&executed),
        }),
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("approval session");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: cookie_agent_protocol::ClientRunId::new("ask-transaction")
                    .expect("run ID"),
                selection,
                content: "request the write tool".to_owned().into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("accepted approval run");

    let approval = wait_for_escalated_approval(&fixture.engine, session.session_id).await;
    let approval_id = approval.request.approval_id();
    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("approval projection")
        .log
        .events();
    // The request names the call it gates.
    assert!(events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::ToolCallStarted { start }
            if start.tool_call_id == approval.request.tool_call_id()
    )));
    let lifecycle =
        events
            .iter()
            .filter(|event| match &event.payload {
                EventPayload::ApprovalRequested { request } => request.approval_id() == approval_id,
                EventPayload::ApprovalStep {
                    approval_id: event_approval_id,
                    step:
                        cookie_agent_protocol::Open::Known(
                            cookie_agent_protocol::ApprovalStep::Evaluated { .. },
                        ),
                    ..
                }
                | EventPayload::ApprovalStep {
                    approval_id: event_approval_id,
                    step:
                        cookie_agent_protocol::Open::Known(
                            cookie_agent_protocol::ApprovalStep::Escalated { .. },
                        ),
                    ..
                } => *event_approval_id == approval_id,
                _ => false,
            })
            .collect::<Vec<_>>();
    assert_eq!(lifecycle.len(), 3);
    assert!(matches!(
        lifecycle[0].payload,
        EventPayload::ApprovalRequested { .. }
    ));
    assert!(matches!(
        &lifecycle[1].payload,
        EventPayload::ApprovalStep { step: cookie_agent_protocol::Open::Known(cookie_agent_protocol::ApprovalStep::Evaluated { decision, .. }), .. }
            if decision.decision == ApprovalInternalDecisionKind::Escalate
                && decision.source == ApprovalDecisionSource::InternalAgent
                && decision.reason_code == ApprovalReasonCode::Escalated
    ));
    assert!(matches!(
        lifecycle[2].payload,
        EventPayload::ApprovalStep {
            step: cookie_agent_protocol::Open::Known(
                cookie_agent_protocol::ApprovalStep::Escalated { .. }
            ),
            ..
        }
    ));
    assert!(
        fixture
            .engine
            .inner
            .approvals
            .pending
            .lock()
            .expect("pending approvals lock")
            .contains_key(&(session.session_id, approval_id))
    );
    assert_eq!(
        fixture
            .engine
            .list_approvals(session.session_id, Some(ApprovalStatus::Escalated))
            .unwrap()
            .approvals
            .len(),
        1
    );
    assert!(!events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::ToolCallTerminated { termination }
            if termination.outcome == ToolTerminationOutcome::Failed
    )));

    approve_once(&fixture.engine, &approval, "ask-transaction-approval").await;
    wait_for_tool_execution(&fixture.engine, session.session_id, &executed).await;
    captured.abort();
    fixture.engine.shutdown().await;
}

/// Headless `--verbose` subscribes to a call's output when it sees the call's
/// start event, which precedes approval. The output hub must already exist.
#[tokio::test]
async fn tool_output_is_subscribable_while_the_call_awaits_approval() {
    let (endpoint, captured) = scripted_approval_server(r#"{"decision":"ask"}"#).await;
    let (fixture, selection) = approval_fixture_with_endpoint(&endpoint);
    let executed = Arc::new(TestFlag::default());
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestWriteProvider {
            executed: Arc::clone(&executed),
        }),
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("approval session");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("output-before-approval").expect("run ID"),
                selection,
                content: "request the write tool".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("run");
    wait_for_escalated_approval(&fixture.engine, session.session_id).await;
    let call_id = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("approval projection")
        .log
        .events()
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::ToolCallStarted { start } => Some(start.tool_call_id),
            _ => None,
        })
        .expect("tool call start");

    assert!(!executed.is_set());
    assert_eq!(
        fixture.engine.tool_output_streams(call_id),
        Some(vec![OutputStream::Single])
    );
    assert!(
        fixture
            .engine
            .subscribe_tool_output(call_id, OutputStream::Single)
            .is_some()
    );
    captured.abort();
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn overlay_epoch_change_rejects_pending_tree_grant_commit() {
    let (endpoint, captured) = scripted_approval_server(r#"{"decision":"ask"}"#).await;
    let (fixture, selection) = approval_fixture_with_endpoint(&endpoint);
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestWriteProvider {
            executed: Arc::new(TestFlag::default()),
        }),
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("approval session");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("overlay-epoch").expect("run ID"),
                selection,
                content: "request the write tool".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("run");
    let approval = wait_for_escalated_approval(&fixture.engine, session.session_id).await;
    fixture
        .engine
        .set_session_permission(
            session.session_id,
            &PermissionAction::WRITE,
            None,
            WildcardPattern::new("*").expect("wildcard"),
            PermissionEffect::Deny,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("tighten overlay");
    let request_revision = serde_json::to_value(&approval.request)
        .expect("approval request JSON")
        .get("revision")
        .and_then(serde_json::Value::as_u64)
        .expect("approval request revision");

    let error = fixture
        .engine
        .approval_respond(
            ApprovalRespondParams {
                session: session.session_id,
                approval_id: approval.request.approval_id(),
                request_revision,
                operation_fingerprint: approval.request.operation_fingerprint().clone(),
                client_response_id: ClientResponseId::new("overlay-epoch-tree")
                    .expect("response ID"),
                decision: ApprovalUserDecision::ApproveTree,
                feedback: None,

                agent_option: None,
                session_rule: None,
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect_err("changed overlay must reject tree grant");

    assert!(matches!(
        error,
        EngineError::ApprovalResponse(failure)
            if failure.code == ApprovalRespondErrorCode::OperationChanged
    ));
    assert!(
        fixture
            .engine
            .inner
            .approvals
            .store
            .for_root(session.session_id)
            .is_empty()
    );
    assert!(
        !fixture
            .engine
            .inner
            .approvals
            .pending
            .lock()
            .expect("pending approvals")
            .contains_key(&(session.session_id, approval.request.approval_id()))
    );
    captured.abort();
    fixture.engine.shutdown().await;
}

/// The text of each message of a captured chat request.
fn chat_messages(request: &str) -> Vec<(String, String)> {
    request_body(request)["messages"]
        .as_array()
        .expect("chat messages")
        .iter()
        .map(|message| {
            let content = match &message["content"] {
                serde_json::Value::String(text) => text.clone(),
                serde_json::Value::Array(parts) => parts
                    .iter()
                    .filter_map(|part| part["text"].as_str())
                    .collect(),
                other => other.to_string(),
            };
            (
                message["role"].as_str().unwrap_or_default().to_owned(),
                content,
            )
        })
        .collect()
}

/// The reviewer turns a session's reviewer log holds, from its file.
fn reviewer_turns(
    engine: &crate::Engine,
    session: cookie_agent_protocol::SessionId,
) -> Vec<cookie_agent_protocol::ReviewerTurn> {
    engine
        .inner
        .store
        .reviewer_log(session)
        .expect("a lookup")
        .expect("the reviewer's log")
        .history()
        .expect("a pass")
        .filter_map(|event| match &event.expect("a record").payload {
            EventPayload::ReviewerTurnRecorded { turn } => Some((**turn).clone()),
            _ => None,
        })
        .collect()
}

/// Reviews in one session build one append-only reviewer conversation: each
/// request is the one before it, its verdict, and one more turn (approval
/// reviewer spec sections 4.1 and 12). The conversation is the reviewer's own
/// log, a hidden child session: each turn is stored as it was sent, so after
/// a restart the next review sends those bytes again, and only the first
/// review reads the session's log whole; each later one reads only what came
/// after the previous review's cut (`docs/site/specs/forever-sessions.md`
/// section 5.5). The verdict's reason is recorded as the evaluation's
/// rationale, and what the log sends is today's render of the whole log.
#[tokio::test]
async fn repeated_approvals_build_one_append_only_reviewer_conversation() {
    let (endpoint, captured) = scripted_evaluated_writes_server(
        &[r#"{"decision":"allow","reason":"Routine write."}"#],
        &[2, 1],
    )
    .await;
    let (mut fixture, selection) = custom_fixture_with_endpoint_primary_and_internal(
        &endpoint,
        "---\ndescription: Approval test agent\nmode: primary\nenabled: true\nmodels: [{ model: \"custom.test/group/model\", variant: base }]\npermissions:\n  write: ask\n---\nTest approval flow.\n",
        Some((
            "approval.md",
            "---\ndescription: Persistent approval evaluator\nmode: internal\nenabled: true\nmodels: [{ model: \"${parent_model}\" }]\nlimits: { timeout_ms: 30000, max_output_tokens: 128 }\npermissions: {}\n---\nEvaluate approval requests conservatively.\n",
        )),
        None,
        false,
    );
    let register = |engine: &crate::Engine| {
        engine.register_tool_provider(
            crate::ToolLayer::Local,
            Arc::new(TestWriteProvider {
                executed: Arc::new(TestFlag::default()),
            }),
        );
    };
    register(&fixture.engine);
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("session");
    let start = |engine: &crate::Engine, key: &str, text: &str| {
        let params = RunStartParams {
            reset_fallback: false,
            session: session.session_id,
            client_run_id: ClientRunId::new(key).expect("run ID"),
            selection: selection.clone(),
            content: text.to_owned().into(),
        };
        let engine = engine.clone();
        async move {
            engine
                .start_run(
                    params,
                    cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
                )
                .await
                .expect("run");
        }
    };
    start(&fixture.engine, "conversation", "request two writes").await;
    await_projection(
        &fixture.engine,
        session.session_id,
        "both reviews",
        |projection| projection.status == SessionStatus::Completed,
    )
    .await;
    let turns = reviewer_turns(&fixture.engine, session.session_id);
    assert_eq!(turns.len(), 2);
    assert!(turns[0].epoch.is_some(), "a log's first turn starts it");
    assert!(turns[1].epoch.is_none());
    // The first review read the session's log whole, once; the second only
    // what came after the first one's cut.
    let reads = std::mem::take(
        &mut *fixture
            .engine
            .inner
            .test_hooks
            .reviewer_reads
            .lock()
            .unwrap(),
    );
    assert_eq!(reads.len(), 2);
    assert_eq!(reads[0].0, 1);
    assert_eq!(reads[1].0, turns[0].cut_seq + 1);
    assert_eq!(
        reads[1].1 as u64,
        turns[1].cut_seq - turns[0].cut_seq,
        "the delta, and nothing before it"
    );
    // Hidden: the reviewer's log is no child of the session.
    let store = &fixture.engine.inner.store;
    assert!(
        store
            .children(session.session_id)
            .expect("children")
            .is_empty()
    );
    assert!(
        store
            .tree(session.session_id)
            .expect("a tree")
            .children
            .is_empty()
    );
    let reviewer_dir = store
        .session_dir(session.session_id)
        .join(crate::session::REVIEWER_DIR);
    assert!(reviewer_dir.join(crate::session::STATE_FILE).is_file());

    let events = store
        .get(session.session_id)
        .expect("projection")
        .log
        .events();
    let reviewed =
        events
            .iter()
            .filter_map(|event| match &event.payload {
                EventPayload::ApprovalStep {
                    approval_id,
                    step:
                        cookie_agent_protocol::Open::Known(
                            cookie_agent_protocol::ApprovalStep::Evaluated { decision },
                        ),
                } => Some((*approval_id, decision.rationale.clone(), event.seq)),
                _ => None,
            })
            .collect::<Vec<_>>();
    assert_eq!(reviewed.len(), 2);
    assert!(
        reviewed
            .iter()
            .all(|(_, rationale, _)| rationale.as_deref() == Some("Routine write."))
    );
    for (turn, (approval, _, evaluated)) in turns.iter().zip(&reviewed) {
        assert_eq!(turn.approval_id, *approval);
        assert_eq!(turn.evaluated_seq, *evaluated);
    }

    // A restarted daemon opens the reviewer's log from its state file and
    // sends what it holds, as it was sent.
    fixture.engine.shutdown().await;
    fixture.engine = reopen_engine(&fixture);
    register(&fixture.engine);
    start(&fixture.engine, "again", "one more write").await;
    await_projection(
        &fixture.engine,
        session.session_id,
        "the third review",
        |projection| projection.status == SessionStatus::Completed,
    )
    .await;
    assert!(
        fixture
            .engine
            .inner
            .store
            .reviewer_log(session.session_id)
            .expect("a lookup")
            .expect("the reviewer's log")
            .opened_from_state_for_test(),
        "the review opened the reviewer's log from its state file"
    );
    let requests = with_watchdog("captured fixture completion", captured)
        .await
        .expect("server task");
    let first = chat_messages(&requests[1]);
    let second = chat_messages(&requests[3]);
    let third = chat_messages(&requests[6]);
    assert_eq!(first.len(), 2);
    assert_eq!(first[0].1, "Evaluate approval requests conservatively.");
    assert!(first[1].1.starts_with("<context>\n[user] "));
    assert!(first[1].1.contains("request two writes"));
    assert_eq!(second.len(), 4);
    assert_eq!(
        &second[..2],
        first.as_slice(),
        "the second request extends the first"
    );
    let verdict = (
        "assistant".to_owned(),
        r#"{"decision":"allow","reason":"Routine write."}"#.to_owned(),
    );
    assert_eq!(second[2], verdict);
    assert!(
        second[3]
            .1
            .starts_with("<context_delta>\n[tool call] write")
    );
    assert_eq!(
        &third[..4],
        second.as_slice(),
        "the third extends the second"
    );
    assert_eq!(third[4], verdict);
    assert!(third[5].1.contains("one more write"));
    let turns = reviewer_turns(&fixture.engine, session.session_id);
    assert_eq!(turns.len(), 3);
    assert_eq!(turns[0].request, first[1].1);
    assert_eq!(turns[1].request, second[3].1);
    assert_eq!(turns[2].request, third[5].1);
    let reads = fixture
        .engine
        .inner
        .test_hooks
        .reviewer_reads
        .lock()
        .unwrap()
        .clone();
    assert_eq!(
        reads,
        [(
            turns[1].cut_seq + 1,
            (turns[2].cut_seq - turns[1].cut_seq) as usize
        )]
    );

    // Today's render of the whole log gives the same conversation.
    let restarted = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("reopened")
        .log
        .event_snapshot();
    let conversation = crate::runtime::approval::context::render(
        &restarted,
        None,
        turns[2].approval_id,
        crate::runtime::approval::context::Bounds::new(None, None, None, ""),
    )
    .expect("render");
    assert_eq!(conversation.reviews.len(), 2);
    assert_eq!(conversation.reviews[0].0, first[1].1);
    assert_eq!(conversation.reviews[1].0, second[3].1);
    assert_eq!(conversation.request, third[5].1);
    fixture.engine.shutdown().await;
}

/// A session's first review that gives no verdict records no turn, and the
/// next review reads on from its cut, not from the log's start again: with no
/// verdict yet, no escalated approval passes over the whole log twice
/// (`docs/site/specs/forever-sessions.md` section 5.5).
#[tokio::test]
async fn a_failed_first_review_is_read_on_from_rather_than_passed_over_again() {
    let (endpoint, captured) = scripted_evaluated_writes_server(
        &[
            "not a verdict",
            "still not a verdict",
            r#"{"decision":"allow","reason":"Routine write."}"#,
        ],
        &[3],
    )
    .await;
    let (fixture, selection) = custom_fixture_with_endpoint_primary_and_internal(
        &endpoint,
        "---\ndescription: Approval test agent\nmode: primary\nenabled: true\nmodels: [{ model: \"custom.test/group/model\", variant: base }]\npermissions:\n  write: ask\n---\nTest approval flow.\n",
        Some((
            "approval.md",
            "---\ndescription: Persistent approval evaluator\nmode: internal\nenabled: true\nmodels: [{ model: \"${parent_model}\" }]\nlimits: { timeout_ms: 30000, max_output_tokens: 128 }\npermissions: {}\n---\nEvaluate approval requests conservatively.\n",
        )),
        None,
        false,
    );
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestWriteProvider {
            executed: Arc::new(TestFlag::default()),
        }),
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("session");
    // A failed review is rejected for the user, so the run goes on.
    fixture
        .engine
        .set_permission_mode(
            session.session_id,
            PermissionMode::AutoApproveN,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("auto_approve_n");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("failing").expect("run ID"),
                selection,
                content: "three writes".to_owned().into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("run");
    await_projection(
        &fixture.engine,
        session.session_id,
        "three reviews",
        |projection| projection.status == SessionStatus::Completed,
    )
    .await;
    let requests = with_watchdog("captured fixture completion", captured)
        .await
        .expect("server task");
    let reads = fixture
        .engine
        .inner
        .test_hooks
        .reviewer_reads
        .lock()
        .unwrap()
        .clone();
    assert_eq!(reads.len(), 3);
    assert_eq!(reads[0].0, 1, "the first review reads the log whole");
    assert!(reads[1].0 > 1 && reads[2].0 > reads[1].0, "{reads:?}");
    // Each failed review sent a fresh first turn; the one that answered
    // records it, from what the passes before it kept.
    let turns = reviewer_turns(&fixture.engine, session.session_id);
    assert_eq!(turns.len(), 1);
    assert!(turns[0].epoch.is_some());
    assert_eq!(chat_messages(&requests[5])[1].1, turns[0].request);
    assert!(turns[0].request.starts_with("<context>\n"));
    assert_eq!(turns[0].request.matches("[tool call] write").count(), 2);
    let log = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("projection")
        .log
        .event_snapshot();
    assert_eq!(
        crate::runtime::approval::context::render(
            &log,
            None,
            turns[0].approval_id,
            crate::runtime::approval::context::Bounds::new(None, None, None, ""),
        )
        .expect("render")
        .request,
        turns[0].request,
        "the render of the whole log"
    );
    fixture.engine.shutdown().await;
}

/// A failed first review's turn, kept in memory, does not outlive a revert of
/// what it read: after the revert and a reopen of the session's log, whose cut
/// count starts over, the next review passes over the log as it stands rather
/// than read on from the reverted turn's cut, which would show reverted events
/// and skip new ones.
#[tokio::test]
async fn a_failed_first_reviews_turn_does_not_outlive_a_revert_and_a_reopen() {
    let (endpoint, captured) = scripted_evaluated_writes_server(
        &[
            "not a verdict",
            r#"{"decision":"allow","reason":"Routine write."}"#,
        ],
        &[1, 1],
    )
    .await;
    let (fixture, selection) = custom_fixture_with_endpoint_primary_and_internal(
        &endpoint,
        "---\ndescription: Approval test agent\nmode: primary\nenabled: true\nmodels: [{ model: \"custom.test/group/model\", variant: base }]\npermissions:\n  write: ask\n---\nTest approval flow.\n",
        Some((
            "approval.md",
            "---\ndescription: Persistent approval evaluator\nmode: internal\nenabled: true\nmodels: [{ model: \"${parent_model}\" }]\nlimits: { timeout_ms: 30000, max_output_tokens: 128 }\npermissions: {}\n---\nEvaluate approval requests conservatively.\n",
        )),
        None,
        false,
    );
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestWriteProvider {
            executed: Arc::new(TestFlag::default()),
        }),
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("session")
        .session_id;
    fixture
        .engine
        .set_permission_mode(
            session,
            PermissionMode::AutoApproveN,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("auto_approve_n");
    let start = |id: &'static str, content: &'static str| {
        let engine = fixture.engine.clone();
        let selection = selection.clone();
        async move {
            engine
                .start_run(
                    RunStartParams {
                        reset_fallback: false,
                        session,
                        client_run_id: ClientRunId::new(id).expect("run ID"),
                        selection,
                        content: content.to_owned().into(),
                    },
                    cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
                )
                .await
                .expect("run");
            await_projection(&engine, session, "the run's end", |projection| {
                projection.status == SessionStatus::Completed
            })
            .await;
        }
    };
    start("first", "the reverted request").await;
    let reads = |engine: &crate::Engine| {
        std::mem::take(&mut *engine.inner.test_hooks.reviewer_reads.lock().unwrap())
    };
    assert_eq!(reads(&fixture.engine).len(), 1, "the failed review");

    // The revert keeps the run's request and cuts its call and the review.
    let attempt = fixture
        .engine
        .inner
        .store
        .get(session)
        .expect("projection")
        .log
        .events()
        .iter()
        .find(|event| matches!(event.payload, EventPayload::ModelAttemptStarted { .. }))
        .expect("the first attempt")
        .seq;
    fixture
        .engine
        .revert_session(
            session,
            attempt,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
            None,
        )
        .await
        .expect("reverted");
    // The session leaves memory and comes back with a log of its own.
    let evicted = fixture
        .engine
        .evict_idle_roots_with(std::time::Duration::ZERO)
        .await
        .expect("evicted");
    assert!(evicted.contains(&session), "{evicted:?}");

    start("second", "the kept request").await;
    let reads = reads(&fixture.engine);
    assert_eq!(reads.len(), 1);
    assert_eq!(reads[0].0, 1, "the review passes over the log as it stands");
    let turns = reviewer_turns(&fixture.engine, session);
    assert_eq!(turns.len(), 1);
    assert!(turns[0].request.contains("the kept request"));
    assert_eq!(
        turns[0].request.matches("[tool call] write").count(),
        0,
        "the reverted call does not show: {}",
        turns[0].request
    );
    let _ = with_watchdog("captured fixture completion", captured).await;
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn ask_permission_mode_escalates_without_starting_internal_approval_agent() {
    let (endpoint, captured) = scripted_approval_server(r#"{"decision":"allow"}"#).await;
    let (fixture, selection) = approval_fixture_with_endpoint(&endpoint);
    let executed = Arc::new(TestFlag::default());
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestWriteProvider {
            executed: Arc::clone(&executed),
        }),
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("session");
    fixture
        .engine
        .set_permission_mode(
            session.session_id,
            PermissionMode::Ask,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("ask mode");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: cookie_agent_protocol::ClientRunId::new("ask-mode").expect("run ID"),
                selection,
                content: "request the write tool".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("run");

    let approval = wait_for_escalated_approval(&fixture.engine, session.session_id).await;
    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("projection")
        .log
        .events();
    assert!(!events.iter().any(|event| matches!(
        event.payload,
        EventPayload::InternalAgentStarted {
            kind: InternalAgentKind::Approval,
            ..
        }
    )));
    assert!(events.iter().any(|event| matches!(
        event.payload,
        EventPayload::ApprovalStep {
            step: cookie_agent_protocol::Open::Known(
                cookie_agent_protocol::ApprovalStep::Escalated { .. }
            ),
            ..
        }
    )));
    approve_once(&fixture.engine, &approval, "ask-mode-approval").await;
    wait_for_tool_execution(&fixture.engine, session.session_id, &executed).await;
    captured.abort();
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn the_user_window_starts_at_the_escalation() {
    let (endpoint, captured) = scripted_approval_server(r#"{"decision":"ask"}"#).await;
    let (mut fixture, selection) = approval_fixture_with_endpoint(&endpoint);
    fixture.engine.shutdown().await;
    fixture.config.runtime.approval.timeout_ms = Some(120_000);
    fixture.engine = reopen_engine(&fixture);
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestWriteProvider {
            executed: Arc::new(TestFlag::default()),
        }),
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("session");
    let mut signals = fixture.engine.subscribe_push_signals();
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("approval-window").expect("run ID"),
                selection,
                content: "request the write tool".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("run");

    let approval = wait_for_escalated_approval(&fixture.engine, session.session_id).await;
    let approval_id = approval.request.approval_id();
    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("projection")
        .log
        .events();
    let requested = events
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::ApprovalRequested { request } if request.approval_id() == approval_id => {
                Some(request)
            }
            _ => None,
        })
        .expect("approval requested event");
    // The request opens no window: the reviewer's time is not the user's.
    assert_eq!(requested.constraints().expires_at, None);
    let (escalated_at, expires_at) =
        events
            .iter()
            .find_map(|event| match &event.payload {
                EventPayload::ApprovalStep {
                    approval_id: id,
                    step:
                        cookie_agent_protocol::Open::Known(
                            cookie_agent_protocol::ApprovalStep::Escalated { expires_at, .. },
                        ),
                } if *id == approval_id => Some((event.timestamp, *expires_at)),
                _ => None,
            })
            .expect("escalated step");
    let expires_at = expires_at.expect("the escalation opens the window");
    // The window is computed just before the step is stamped.
    let window = expires_at.duration_since(escalated_at).unsigned_abs();
    assert!(
        window <= std::time::Duration::from_secs(120)
            && window > std::time::Duration::from_secs(119),
        "the window is [approval] timeout_ms from the escalation, got {window:?}"
    );
    // The record, and so `approval.list`, carries the window.
    assert_eq!(approval.request.constraints().expires_at, Some(expires_at));
    // The escalation asks the daemon to push it, with the call and its
    // window (push notifications spec section 4.1).
    let signal = with_watchdog("the approval's push signal", signals.recv())
        .await
        .expect("push signal");
    let crate::PushSignal::NeedsYou(needs) = signal else {
        panic!("expected a needs-you signal, got {signal:?}");
    };
    assert_eq!(needs.root, session.session_id);
    assert_eq!(needs.session, session.session_id);
    assert_eq!(needs.handle, None);
    assert_eq!(needs.expires_at(), Some(expires_at));
    assert!(
        matches!(&needs.item, crate::NeedsYouItem::Approval { tool, .. } if !tool.is_empty() && tool != "A tool call"),
        "{needs:?}"
    );
    captured.abort();
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn yolo_permission_mode_durably_approves_and_executes_without_escalation() {
    let (endpoint, captured) = scripted_approval_server(r#"{"decision":"deny"}"#).await;
    let (fixture, selection) = approval_fixture_with_endpoint(&endpoint);
    let executed = Arc::new(TestFlag::default());
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestWriteProvider {
            executed: Arc::clone(&executed),
        }),
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("session");
    fixture
        .engine
        .set_permission_mode(
            session.session_id,
            PermissionMode::Yolo,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("yolo mode");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: cookie_agent_protocol::ClientRunId::new("yolo-mode")
                    .expect("run ID"),
                selection,
                content: "request the write tool".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("run");
    wait_for_tool_execution(&fixture.engine, session.session_id, &executed).await;

    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("projection")
        .log
        .events();
    let approval_lifecycle = events
        .iter()
        .filter(|event| {
            matches!(
                event.payload,
                EventPayload::ApprovalRequested { .. }
                    | EventPayload::ApprovalStep {
                        step: cookie_agent_protocol::Open::Known(
                            cookie_agent_protocol::ApprovalStep::Evaluated { .. }
                        ),
                        ..
                    }
                    | EventPayload::ApprovalFinalized { .. }
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(approval_lifecycle.len(), 3);
    assert!(matches!(
        &approval_lifecycle[1].payload,
        EventPayload::ApprovalStep { step: cookie_agent_protocol::Open::Known(cookie_agent_protocol::ApprovalStep::Evaluated { decision, .. }), .. }
            if decision.decision == ApprovalInternalDecisionKind::Allow
                && decision.source == ApprovalDecisionSource::Policy
                && decision.reason_code == ApprovalReasonCode::YoloApproved
    ));
    assert!(matches!(
        &approval_lifecycle[2].payload,
        EventPayload::ApprovalFinalized { outcome: cookie_agent_protocol::Open::Known(cookie_agent_protocol::ApprovalFinalization::Decided { decision, .. }), .. }
            if decision.outcome == ApprovalFinalOutcome::Approved
                && decision.source == ApprovalDecisionSource::Policy
                && decision.reason_code == ApprovalReasonCode::YoloApproved
    ));
    assert!(!events.iter().any(|event| matches!(
        event.payload,
        EventPayload::ApprovalStep {
            step: cookie_agent_protocol::Open::Known(
                cookie_agent_protocol::ApprovalStep::Escalated { .. }
            ),
            ..
        } | EventPayload::InternalAgentStarted {
            kind: InternalAgentKind::Approval,
            ..
        }
    )));
    captured.abort();
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn auto_approve_n_rejects_classifier_escalation_with_feedback_without_prompting() {
    let (endpoint, captured) = scripted_approval_server(r#"{"decision":"ask"}"#).await;
    let (fixture, selection) = approval_fixture_with_endpoint(&endpoint);
    let executed = Arc::new(TestFlag::default());
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestWriteProvider {
            executed: Arc::clone(&executed),
        }),
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("session");
    fixture
        .engine
        .set_permission_mode(
            session.session_id,
            PermissionMode::AutoApproveN,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("auto-n mode");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("auto-n-mode").expect("run ID"),
                selection,
                content: "request the write tool".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("run");
    wait_for_session_not_running(&fixture.engine, session.session_id).await;

    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("projection")
        .log
        .events();
    assert!(!executed.is_set());
    assert!(events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::ApprovalStep { step: cookie_agent_protocol::Open::Known(cookie_agent_protocol::ApprovalStep::Evaluated { decision, .. }), .. }
            if decision.decision == ApprovalInternalDecisionKind::Escalate
                && decision.source == ApprovalDecisionSource::InternalAgent
                && decision.reason_code == ApprovalReasonCode::Escalated
    )));
    assert!(events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::ApprovalFinalized { outcome: cookie_agent_protocol::Open::Known(cookie_agent_protocol::ApprovalFinalization::Decided { decision, .. }), .. }
            if decision.outcome == ApprovalFinalOutcome::Rejected
                && decision.source == ApprovalDecisionSource::PermissionMode
                && decision.reason_code == ApprovalReasonCode::AutoApproveNRejected
                && decision.feedback.as_ref().is_some_and(|feedback| {
                    feedback.message.as_str() == "rejected by auto-approve(N) mode"
                })
                && decision.tree_grant_id.is_none()
    )));
    assert!(!events.iter().any(|event| matches!(
        event.payload,
        EventPayload::ApprovalStep {
            step: cookie_agent_protocol::Open::Known(
                cookie_agent_protocol::ApprovalStep::Escalated { .. }
            ),
            ..
        } | EventPayload::TreeApprovalGrantCommitted { .. }
    )));
    assert!(events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::ToolCallTerminated { termination }
            if termination.error.as_ref().is_some_and(|error| {
                error.message.as_str().contains("rejected by auto-approve(N) mode")
            })
    )));
    assert!(
        fixture
            .engine
            .inner
            .approvals
            .pending
            .lock()
            .expect("pending approvals lock")
            .is_empty()
    );
    let requests = with_watchdog("captured fixture completion", captured)
        .await
        .expect("approval server task");
    assert!(requests[2].contains("rejected by auto-approve(N) mode"));
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn auto_approve_y_approves_classifier_escalation_once_without_prompting() {
    let (endpoint, captured) = scripted_approval_server(r#"{"decision":"ask"}"#).await;
    let (fixture, selection) = approval_fixture_with_endpoint(&endpoint);
    let executed = Arc::new(TestFlag::default());
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestWriteProvider {
            executed: Arc::clone(&executed),
        }),
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("session");
    fixture
        .engine
        .set_permission_mode(
            session.session_id,
            PermissionMode::AutoApproveY,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("auto-y mode");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("auto-y-mode").expect("run ID"),
                selection,
                content: "request the write tool".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("run");
    wait_for_tool_execution(&fixture.engine, session.session_id, &executed).await;
    wait_for_session_not_running(&fixture.engine, session.session_id).await;

    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("projection")
        .log
        .events();
    assert!(events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::ApprovalFinalized { outcome: cookie_agent_protocol::Open::Known(cookie_agent_protocol::ApprovalFinalization::Decided { decision, .. }), .. }
            if decision.outcome == ApprovalFinalOutcome::Approved
                && decision.source == ApprovalDecisionSource::PermissionMode
                && decision.reason_code == ApprovalReasonCode::AutoApproveYApproved
                && decision.feedback.is_none()
                && decision.tree_grant_id.is_none()
    )));
    assert!(!events.iter().any(|event| matches!(
        event.payload,
        EventPayload::ApprovalStep {
            step: cookie_agent_protocol::Open::Known(
                cookie_agent_protocol::ApprovalStep::Escalated { .. }
            ),
            ..
        } | EventPayload::TreeApprovalGrantCommitted { .. }
    )));
    assert!(
        fixture
            .engine
            .inner
            .approvals
            .pending
            .lock()
            .expect("pending approvals lock")
            .is_empty()
    );
    assert_eq!(
        with_watchdog("captured fixture completion", captured)
            .await
            .expect("approval server task")
            .len(),
        3
    );
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn auto_approve_y_rechecks_identical_calls_without_creating_a_tree_grant() {
    let (endpoint, captured) = scripted_two_evaluated_writes_server(r#"{"decision":"ask"}"#).await;
    let (fixture, selection) = approval_fixture_with_endpoint(&endpoint);
    let executed = Arc::new(TestFlag::default());
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestWriteProvider {
            executed: Arc::clone(&executed),
        }),
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("session");
    fixture
        .engine
        .set_permission_mode(
            session.session_id,
            PermissionMode::AutoApproveY,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("auto-y mode");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("auto-y-identical-calls").expect("run ID"),
                selection,
                content: "request two identical writes".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("run");
    wait_for_session_not_running(&fixture.engine, session.session_id).await;

    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("projection")
        .log
        .events();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(
                &event.payload,
                EventPayload::ApprovalStep { step: cookie_agent_protocol::Open::Known(cookie_agent_protocol::ApprovalStep::Evaluated { decision, .. }), .. }
                    if decision.source == ApprovalDecisionSource::InternalAgent
            ))
            .count(),
        2
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(
                &event.payload,
                EventPayload::ToolCallTerminated { termination }
                    if termination.outcome == ToolTerminationOutcome::Completed
            ))
            .count(),
        2
    );
    assert!(!events.iter().any(|event| matches!(
        event.payload,
        EventPayload::TreeApprovalGrantCommitted { .. }
    )));
    assert_eq!(
        with_watchdog("captured fixture completion", captured)
            .await
            .expect("approval server task")
            .len(),
        5
    );
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn auto_approve_n_and_y_preserve_classifier_allow_and_deny() {
    for (mode, internal_output, should_execute, expected_reason) in [
        (
            PermissionMode::AutoApproveN,
            r#"{"decision":"allow"}"#,
            true,
            ApprovalReasonCode::InternalAgentAllowed,
        ),
        (
            PermissionMode::AutoApproveN,
            r#"{"decision":"deny"}"#,
            false,
            ApprovalReasonCode::InternalAgentDenied,
        ),
        (
            PermissionMode::AutoApproveY,
            r#"{"decision":"allow"}"#,
            true,
            ApprovalReasonCode::InternalAgentAllowed,
        ),
        (
            PermissionMode::AutoApproveY,
            r#"{"decision":"deny"}"#,
            false,
            ApprovalReasonCode::InternalAgentDenied,
        ),
    ] {
        let (endpoint, captured) = scripted_approval_server(internal_output).await;
        let (fixture, selection) = approval_fixture_with_endpoint(&endpoint);
        let executed = Arc::new(TestFlag::default());
        fixture.engine.register_tool_provider(
            crate::ToolLayer::Local,
            Arc::new(TestWriteProvider {
                executed: Arc::clone(&executed),
            }),
        );
        let session = fixture
            .engine
            .create_session(selection.clone())
            .expect("session");
        fixture
            .engine
            .set_permission_mode(
                session.session_id,
                mode,
                cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
            )
            .await
            .expect("permission mode");
        fixture
            .engine
            .start_run(
                RunStartParams {
                    reset_fallback: false,
                    session: session.session_id,
                    client_run_id: ClientRunId::new(format!(
                        "mode-agent-{mode:?}-{should_execute}"
                    ))
                    .expect("run ID"),
                    selection,
                    content: "request the write tool".into(),
                },
                cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
            )
            .await
            .expect("run");
        wait_for_session_not_running(&fixture.engine, session.session_id).await;

        assert_eq!(executed.is_set(), should_execute);
        let events = fixture
            .engine
            .inner
            .store
            .get(session.session_id)
            .expect("projection")
            .log
            .events();
        assert!(events.iter().any(|event| matches!(
            &event.payload,
            EventPayload::ApprovalFinalized { outcome: cookie_agent_protocol::Open::Known(cookie_agent_protocol::ApprovalFinalization::Decided { decision, .. }), .. }
                if decision.source == ApprovalDecisionSource::InternalAgent
                    && decision.reason_code == expected_reason
                    && (decision.outcome == ApprovalFinalOutcome::Approved) == should_execute
        )));
        assert!(!events.iter().any(|event| matches!(
            event.payload,
            EventPayload::ApprovalStep {
                step: cookie_agent_protocol::Open::Known(
                    cookie_agent_protocol::ApprovalStep::Escalated { .. }
                ),
                ..
            }
        )));
        assert_eq!(
            with_watchdog("captured fixture completion", captured)
                .await
                .expect("approval server task")
                .len(),
            3
        );
        fixture.engine.shutdown().await;
    }
}

#[tokio::test]
async fn yolo_permission_mode_does_not_override_hard_deny_rules() {
    let (endpoint, captured) = scripted_approval_server(r#"{"decision":"allow"}"#).await;
    let (fixture, selection) = denied_approval_fixture_with_endpoint(&endpoint);
    let executed = Arc::new(TestFlag::default());
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestWriteProvider {
            executed: Arc::clone(&executed),
        }),
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("session");
    fixture
        .engine
        .set_permission_mode(
            session.session_id,
            PermissionMode::Yolo,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("yolo mode");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: cookie_agent_protocol::ClientRunId::new("yolo-deny")
                    .expect("run ID"),
                selection,
                content: "request the denied write tool".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("run");
    await_event(
        &fixture.engine,
        session.session_id,
        "denied tool termination",
        |event| matches!(event.payload, EventPayload::ToolCallTerminated { .. }),
    )
    .await;

    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("projection")
        .log
        .events();
    assert!(!executed.is_set());
    assert!(!events.iter().any(|event| matches!(
        event.payload,
        EventPayload::ApprovalRequested { .. }
            | EventPayload::ApprovalStep {
                step: cookie_agent_protocol::Open::Known(
                    cookie_agent_protocol::ApprovalStep::Evaluated { .. }
                ),
                ..
            }
            | EventPayload::ApprovalFinalized { .. }
            | EventPayload::ApprovalStep {
                step: cookie_agent_protocol::Open::Known(
                    cookie_agent_protocol::ApprovalStep::Escalated { .. }
                ),
                ..
            }
    )));
    captured.abort();
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn yolo_permission_mode_still_triggers_the_doom_loop_guard() {
    let (endpoint, captured) = scripted_repeated_write_server(4).await;
    let (fixture, selection) = approval_fixture_with_endpoint(&endpoint);
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestWriteProvider {
            executed: Arc::new(TestFlag::default()),
        }),
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("session");
    fixture
        .engine
        .set_permission_mode(
            session.session_id,
            PermissionMode::Yolo,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("yolo mode");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: cookie_agent_protocol::ClientRunId::new("yolo-doom-loop")
                    .expect("run ID"),
                selection,
                content: "repeat the same write".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("run");
    await_event(
        &fixture.engine,
        session.session_id,
        "doom-loop rejection",
        |event| {
            matches!(
                &event.payload,
                EventPayload::ApprovalFinalized { outcome: cookie_agent_protocol::Open::Known(cookie_agent_protocol::ApprovalFinalization::Decided { decision, .. }), .. }
                    if decision.outcome == ApprovalFinalOutcome::Rejected
                        && decision.reason_code == ApprovalReasonCode::DoomLoopDetected
            )
        },
    )
    .await;
    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("projection")
        .log
        .events();
    assert!(events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::ApprovalFinalized { outcome: cookie_agent_protocol::Open::Known(cookie_agent_protocol::ApprovalFinalization::Decided { decision, .. }), .. }
            if decision.outcome == ApprovalFinalOutcome::Rejected
                && decision.reason_code == ApprovalReasonCode::DoomLoopDetected
    )));
    captured.abort();
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn permission_mode_change_applies_to_the_next_operation_only() {
    let (endpoint, captured) = scripted_repeated_write_server(2).await;
    let (fixture, selection) = approval_fixture_with_endpoint(&endpoint);
    let executed = Arc::new(TestFlag::default());
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestWriteProvider {
            executed: Arc::clone(&executed),
        }),
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("session");
    fixture
        .engine
        .set_permission_mode(
            session.session_id,
            PermissionMode::Ask,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("ask mode");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: cookie_agent_protocol::ClientRunId::new("live-mode-change")
                    .expect("run ID"),
                selection,
                content: "perform two writes".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("run");

    let first = wait_for_escalated_approval(&fixture.engine, session.session_id).await;
    fixture
        .engine
        .set_permission_mode(
            session.session_id,
            PermissionMode::Yolo,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("yolo mode");
    assert_eq!(
        fixture
            .engine
            .list_approvals(session.session_id, Some(ApprovalStatus::Escalated))
            .unwrap()
            .approvals
            .len(),
        1
    );
    approve_once(&fixture.engine, &first, "live-mode-first").await;
    await_event(
        &fixture.engine,
        session.session_id,
        "next operation uses yolo",
        |event| {
            matches!(
                &event.payload,
                EventPayload::ApprovalFinalized { outcome: cookie_agent_protocol::Open::Known(cookie_agent_protocol::ApprovalFinalization::Decided { decision, .. }), .. }
                    if decision.reason_code == ApprovalReasonCode::YoloApproved
            )
        },
    )
    .await;
    assert!(executed.is_set());
    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("projection")
        .log
        .events();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(
                event.payload,
                EventPayload::ApprovalStep {
                    step: cookie_agent_protocol::Open::Known(
                        cookie_agent_protocol::ApprovalStep::Escalated { .. }
                    ),
                    ..
                }
            ))
            .count(),
        1
    );
    captured.abort();
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn malformed_internal_approval_output_falls_back_to_escalation_transaction() {
    let (endpoint, captured) = scripted_approval_server("not-json").await;
    let (fixture, selection) = approval_fixture_with_endpoint(&endpoint);
    let executed = Arc::new(TestFlag::default());
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestWriteProvider {
            executed: Arc::clone(&executed),
        }),
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("approval session");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: cookie_agent_protocol::ClientRunId::new("malformed-approval")
                    .expect("run ID"),
                selection,
                content: "request the write tool".to_owned().into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("accepted approval run");

    let approval = wait_for_escalated_approval(&fixture.engine, session.session_id).await;
    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("approval projection")
        .log
        .events();
    assert!(events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::ApprovalStep { approval_id, step: cookie_agent_protocol::Open::Known(cookie_agent_protocol::ApprovalStep::Evaluated { decision, .. }), .. }
            if *approval_id == approval.request.approval_id()
                && decision.decision == ApprovalInternalDecisionKind::Escalate
                && decision.source == ApprovalDecisionSource::InternalAgent
                && decision.reason_code == ApprovalReasonCode::InternalAgentFailed
    )));

    approve_once(&fixture.engine, &approval, "malformed-approval-response").await;
    wait_for_tool_execution(&fixture.engine, session.session_id, &executed).await;
    captured.abort();
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn internal_agent_ask_escalates_to_user_approval_then_executes_tool() {
    let (endpoint, captured) = scripted_approval_server(r#"{"decision":"ask"}"#).await;
    let (fixture, selection) = approval_fixture_with_endpoint(&endpoint);
    let executed = Arc::new(TestFlag::default());
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestWriteProvider {
            executed: Arc::clone(&executed),
        }),
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("approval session");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: cookie_agent_protocol::ClientRunId::new("approval-e2e")
                    .expect("run ID"),
                selection,
                content: "request the write tool".to_owned().into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("accepted approval run");

    let approval = wait_for_escalated_approval(&fixture.engine, session.session_id).await;
    let response = approve_once(&fixture.engine, &approval, "approval-e2e-response").await;
    assert_eq!(response.approval.status, ApprovalStatus::Approved);
    wait_for_tool_execution(&fixture.engine, session.session_id, &executed).await;

    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("completed approval projection")
        .log
        .events();
    let approval_id = approval.request.approval_id();
    assert!(events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::ApprovalStep { approval_id: event_id, step: cookie_agent_protocol::Open::Known(cookie_agent_protocol::ApprovalStep::UserDecision { decision, .. }), .. }
            if *event_id == approval_id && *decision == ApprovalUserDecision::ApproveOnce
    )));
    assert!(events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::ApprovalFinalized { approval_id: event_id, outcome: cookie_agent_protocol::Open::Known(cookie_agent_protocol::ApprovalFinalization::Decided { decision, .. }), .. }
            if *event_id == approval_id
                && decision.outcome == cookie_agent_protocol::ApprovalFinalOutcome::Approved
                && decision.source == ApprovalDecisionSource::User
                && decision.reason_code == ApprovalReasonCode::UserApprovedOnce
    )));
    assert!(events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::ToolCallTerminated { termination }
            if termination.outcome == ToolTerminationOutcome::Completed
    )));
    wait_for_session_not_running(&fixture.engine, session.session_id).await;
    let requests = with_watchdog("captured fixture completion", captured)
        .await
        .expect("captured approval requests");
    // The reviewer's body, as the official `approval.md` carries it, is
    // the system prompt; the request keeps the output contract.
    let reviewer = request_body(&requests[1]);
    let system = reviewer["messages"][0]["content"].to_string();
    assert!(
        system.contains("You review tool calls that an AI agent wants to run"),
        "{system}"
    );
    assert!(!system.contains("{{default_prompt}}"));
    assert!(
        reviewer["messages"][1]["content"]
            .to_string()
            .contains("Return strict JSON only")
    );
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn session_resume_does_not_sweep_approvals_of_a_live_running_run() {
    let primary_tool_call = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"write-call\",\"type\":\"function\",\"function\":{\"name\":\"write\",\"arguments\":\"{}\"}}]},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n".to_owned();
    let internal_ask = "data: {\"choices\":[{\"delta\":{\"content\":\"{\\\"decision\\\":\\\"ask\\\"}\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n".to_owned();
    let final_text = "data: {\"choices\":[{\"delta\":{\"content\":\"approval flow complete\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n".to_owned();
    let (endpoint, captured, reached, release) =
        scripted_server_with_delayed_response(vec![primary_tool_call, internal_ask, final_text], 1)
            .await;
    let (fixture, selection) = approval_fixture_with_endpoint(&endpoint);
    let executed = Arc::new(TestFlag::default());
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestWriteProvider {
            executed: Arc::clone(&executed),
        }),
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("session");
    let run = fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("live-resume").expect("run ID"),
                selection,
                content: "request the write tool".to_owned().into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("accepted run");
    tokio::time::timeout(test_timeout(30), reached)
        .await
        .expect("internal approval evaluation started")
        .expect("evaluation reached signal");

    // The TUI resumes sessions merely to open or watch them; the still
    // Pending approval on the live run must survive the resume sweep.
    fixture
        .engine
        .resume(session.session_id)
        .await
        .expect("resume live session");
    assert_eq!(
        fixture
            .engine
            .list_approvals(session.session_id, Some(ApprovalStatus::Pending))
            .unwrap()
            .approvals
            .len(),
        1,
        "resume must not finalize a pending approval on a running run"
    );
    assert_eq!(
        fixture
            .engine
            .inner
            .store
            .get(session.session_id)
            .expect("projection")
            .runs
            .get(&run.run_id)
            .expect("run")
            .status,
        SessionStatus::Running,
        "resume must not disturb a healthy run"
    );
    release.notify_one();

    let approval = wait_for_escalated_approval(&fixture.engine, session.session_id).await;
    // An escalated (still live) approval must survive resume as well.
    fixture
        .engine
        .resume(session.session_id)
        .await
        .expect("resume live session again");
    assert_eq!(
        fixture
            .engine
            .list_approvals(session.session_id, Some(ApprovalStatus::Escalated))
            .unwrap()
            .approvals
            .len(),
        1,
        "resume must not finalize an escalated approval on a running run"
    );

    approve_once(&fixture.engine, &approval, "live-resume-approval").await;
    wait_for_tool_execution(&fixture.engine, session.session_id, &executed).await;
    captured.abort();
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn resume_sweep_finalizes_interrupted_run_approvals_and_preserves_live_ones() {
    let (fixture, selection) = custom_fixture();
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("session");
    let projection = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("projection");
    let run_started =
        |label: &str, agent: Box<cookie_agent_protocol::AgentSnapshot>| EventPayload::RunStarted {
            client_run_id: ClientRunId::new(label).expect("client run ID"),
            selection: selection.clone(),
            agent,
            revisions: Some(cookie_agent_protocol::RuntimeRevisions {
                runtime_revision: projection.meta.runtime_revision.clone(),
                catalog_revision: projection.meta.catalog_revision.clone(),
                provider_state_revision: projection.meta.provider_state_revision.clone(),
                model_revision: projection.meta.model_revision.clone(),
                agent_revision: projection.meta.agent_revision.clone(),
                recipe_registry_revision: projection.meta.recipe_registry_revision.clone(),
                manifest_revision: projection.meta.manifest_revision.clone(),
            }),
            internal_agents: crate::test_support::internal_agent_definitions(),
            input_through_seq: 1,
        };
    let dead_run = cookie_agent_protocol::RunId::new_v7();
    let live_run = cookie_agent_protocol::RunId::new_v7();
    let dead_approval = resume_sweep_test_request();
    let live_approval = resume_sweep_test_request();
    let store = &fixture.engine.inner.store;
    store
        .append(
            session.session_id,
            Some(dead_run),
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            run_started(
                "dead-run",
                Box::new(projection.creation_agent.as_ref().clone()),
            ),
        )
        .expect("start dead run");
    store
        .append(
            session.session_id,
            Some(live_run),
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            run_started(
                "live-run",
                Box::new(projection.creation_agent.as_ref().clone()),
            ),
        )
        .expect("start live run");
    for (run_id, request) in [(dead_run, &dead_approval), (live_run, &live_approval)] {
        store
            .append(
                session.session_id,
                Some(run_id),
                cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
                EventPayload::ApprovalRequested {
                    request: request.clone(),
                },
            )
            .expect("request approval");
    }
    store
        .append(
            session.session_id,
            Some(dead_run),
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::run_finished(cookie_agent_protocol::RunOutcome::Interrupted {
                reason: None,
            }),
        )
        .expect("interrupt dead run");

    fixture
        .engine
        .resume(session.session_id)
        .await
        .expect("resume after interruption");

    let records = fixture
        .engine
        .list_approvals(session.session_id, None)
        .unwrap();
    let status = |approval_id: ApprovalId| {
        records
            .approvals
            .iter()
            .find(|record| record.request.approval_id() == approval_id)
            .map(|record| record.status)
    };
    assert_eq!(
        status(dead_approval.approval_id()),
        Some(ApprovalStatus::Cancelled),
        "approvals of interrupted runs must still be swept"
    );
    assert_eq!(
        status(live_approval.approval_id()),
        Some(ApprovalStatus::Pending),
        "approvals of running runs must survive resume"
    );
    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("projection")
        .log
        .events();
    let cancelled: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ApprovalFinalized {
                approval_id,
                outcome:
                    cookie_agent_protocol::Open::Known(
                        cookie_agent_protocol::ApprovalFinalization::Cancelled {
                            reason_code, ..
                        },
                    ),
                ..
            } => Some((*approval_id, *reason_code)),
            _ => None,
        })
        .collect();
    assert_eq!(
        cancelled,
        vec![(
            dead_approval.approval_id(),
            ApprovalReasonCode::PreparedCapabilityLost
        )]
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(
                &event.payload,
                EventPayload::ApprovalFinalized { approval_id, .. }
                    if *approval_id == dead_approval.approval_id()
            ))
            .count(),
        1
    );
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn finalized_approval_during_internal_evaluation_yields_clean_denial() {
    let primary_tool_call = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"write-call\",\"type\":\"function\",\"function\":{\"name\":\"write\",\"arguments\":\"{}\"}}]},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n".to_owned();
    let internal_ask = "data: {\"choices\":[{\"delta\":{\"content\":\"{\\\"decision\\\":\\\"ask\\\"}\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n".to_owned();
    let final_text = "data: {\"choices\":[{\"delta\":{\"content\":\"approval flow complete\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n".to_owned();
    let (endpoint, captured, reached, release) =
        scripted_server_with_delayed_response(vec![primary_tool_call, internal_ask, final_text], 1)
            .await;
    let (fixture, selection) = approval_fixture_with_endpoint(&endpoint);
    let executed = Arc::new(TestFlag::default());
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestWriteProvider {
            executed: Arc::clone(&executed),
        }),
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("session");
    let run = fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("late-evaluation").expect("run ID"),
                selection,
                content: "request the write tool".to_owned().into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("accepted run");
    tokio::time::timeout(test_timeout(30), reached)
        .await
        .expect("internal approval evaluation started")
        .expect("evaluation reached signal");
    let approval = fixture
        .engine
        .list_approvals(session.session_id, Some(ApprovalStatus::Pending))
        .unwrap()
        .approvals
        .pop()
        .expect("pending approval during evaluation");
    let approval_id = approval.request.approval_id();

    // Reproduce the incident shape: a recovery-style sweep finalizes the
    // still-Pending approval while the internal approval agent is mid
    // evaluation, then the late verdict arrives at a terminal record.
    let origin = cookie_agent_protocol::EventOrigin::new("engine:recovery").unwrap();
    fixture
        .engine
        .inner
        .store
        .append(
            session.session_id,
            Some(run.run_id),
            origin,
            EventPayload::approval_finalized(
                approval_id,
                cookie_agent_protocol::ApprovalFinalization::Cancelled {
                    reason_code: ApprovalReasonCode::PreparedCapabilityLost,
                },
            ),
        )
        .expect("sweep cancellation");
    release.notify_one();

    let termination = await_event(
        &fixture.engine,
        session.session_id,
        "denied tool termination",
        |event| matches!(&event.payload, EventPayload::ToolCallTerminated { .. }),
    )
    .await;
    let EventPayload::ToolCallTerminated { termination } = &termination.payload else {
        unreachable!("matched termination");
    };
    assert_eq!(termination.outcome, ToolTerminationOutcome::Failed);
    let error = termination.error.as_ref().expect("denial error payload");
    let message = error.message.as_str();
    assert!(
        message.contains("tool_denied"),
        "tool result must reuse the denial envelope: {message}"
    );
    assert!(
        message.contains("the session was interrupted while this operation awaited approval"),
        "denial feedback must name the finalized reason: {message}"
    );
    assert!(
        !message.contains("is not pending for session"),
        "raw invariant error must never reach the tool result: {message}"
    );
    assert!(!executed.is_set(), "denied tool must not execute");
    // The late evaluation completes the approval's lifecycle exactly once.
    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("projection")
        .log
        .events();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(
                &event.payload,
                EventPayload::ApprovalFinalized { approval_id: event_approval_id, .. } if *event_approval_id == approval_id
            ))
            .count(),
        1
    );
    assert!(
        events.iter().all(
            |event| !matches!(&event.payload, EventPayload::ToolCallTerminated { termination }
                if termination.error.as_ref().is_some_and(|error| error
                    .message
                    .as_str()
                    .contains("is not pending for session")))
        ),
        "no termination may surface the raw approval invariant"
    );
    wait_for_session_not_running(&fixture.engine, session.session_id).await;
    captured.abort();
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn escalated_approval_finalized_externally_still_wakes_the_waiter() {
    let (endpoint, captured) = scripted_approval_server(r#"{"decision":"ask"}"#).await;
    let (fixture, selection) = approval_fixture_with_endpoint(&endpoint);
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestWriteProvider {
            executed: Arc::new(TestFlag::default()),
        }),
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("session");
    let run = fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("terminal-race").expect("run ID"),
                selection,
                content: "request the write tool".to_owned().into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("accepted run");
    let approval = wait_for_escalated_approval(&fixture.engine, session.session_id).await;
    let approval_id = approval.request.approval_id();

    // A terminal sweep (as performed by recovery) can finalize the record
    // without notifying the escalation responder. The later terminal pass
    // must still drain the responder so the tool wakes up.
    let origin = cookie_agent_protocol::EventOrigin::new("engine:recovery").unwrap();
    fixture
        .engine
        .inner
        .store
        .append(
            session.session_id,
            Some(run.run_id),
            origin,
            EventPayload::approval_finalized(
                approval_id,
                cookie_agent_protocol::ApprovalFinalization::Cancelled {
                    reason_code: ApprovalReasonCode::PreparedCapabilityLost,
                },
            ),
        )
        .expect("finalize cancelled");
    await_event(
        &fixture.engine,
        session.session_id,
        "externally finalized approval",
        |event| {
            matches!(
                &event.payload,
                EventPayload::ApprovalFinalized { approval_id: event_approval_id, .. } if *event_approval_id == approval_id
            )
        },
    )
    .await;

    // Cancelling the run drives the already-terminal approval through the
    // racing terminal path; without the responder drain the tool would hang.
    fixture
        .engine
        .cancel_run(
            run.run_id,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("cancel");
    tokio::time::timeout(
        test_timeout(60),
        await_event(
            &fixture.engine,
            session.session_id,
            "woken tool termination",
            |event| matches!(&event.payload, EventPayload::ToolCallTerminated { .. }),
        ),
    )
    .await
    .expect("escalated waiter must wake after an external finalize");
    wait_for_run_inactive(&fixture.engine, run.run_id).await;
    captured.abort();
    fixture.engine.shutdown().await;
}

fn scripted_request_max_tokens(request: &str) -> Option<u64> {
    let body = request.split_once("\r\n\r\n").expect("HTTP request body").1;
    serde_json::from_str::<serde_json::Value>(body)
        .expect("request JSON")
        .get("max_tokens")
        .and_then(serde_json::Value::as_u64)
}

#[tokio::test]
async fn built_in_approval_agent_request_inherits_the_parent_run_output_cap() {
    let (endpoint, captured) = scripted_approval_server(r#"{"decision":"allow"}"#).await;
    let (fixture, selection) = custom_fixture_with_endpoint_and_primary_agent(
        &endpoint,
        "---\ndescription: Output-capped approval primary\nmode: primary\nenabled: true\nmodels: [{ model: \"custom.test/group/model\", variant: base }]\nlimits: { max_output_tokens: 128 }\npermissions:\n  write: ask\n---\nTest approval flow.\n",
    );
    let executed = Arc::new(TestFlag::default());
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestWriteProvider {
            executed: Arc::clone(&executed),
        }),
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("approval session");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("inherited-output-cap").expect("run ID"),
                selection,
                content: "request the write tool".to_owned().into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("accepted approval run");

    await_projection(
        &fixture.engine,
        session.session_id,
        "approval flow completion",
        |projection| projection.status == SessionStatus::Completed,
    )
    .await;
    assert!(executed.is_set());

    let requests = with_watchdog("captured fixture completion", captured)
        .await
        .expect("approval server task");
    assert_eq!(requests.len(), 3);
    // The middle request is the built-in approval agent; it declares no document
    // cap of its own and inherits the parent run's 128-token cap.
    for (index, request) in requests.iter().enumerate() {
        assert_eq!(
            scripted_request_max_tokens(request),
            Some(128),
            "request {index} output cap"
        );
    }
    fixture.engine.shutdown().await;
}

/// A reviewer that fails (here, an unparseable reply) is never approved on
/// the user's behalf: `auto_approve_y` escalates it like `auto_approve`, and
/// `auto_approve_n` rejects it (approval reviewer spec section 10, a).
#[tokio::test]
async fn a_failed_review_escalates_under_auto_approve_y_and_is_rejected_under_n() {
    for (mode, escalates) in [
        (PermissionMode::AutoApproveY, true),
        (PermissionMode::AutoApproveN, false),
    ] {
        let (endpoint, captured) = scripted_approval_server("not-json").await;
        let (fixture, selection) = approval_fixture_with_endpoint(&endpoint);
        let executed = Arc::new(TestFlag::default());
        fixture.engine.register_tool_provider(
            crate::ToolLayer::Local,
            Arc::new(TestWriteProvider {
                executed: Arc::clone(&executed),
            }),
        );
        let session = fixture
            .engine
            .create_session(selection.clone())
            .expect("session");
        fixture
            .engine
            .set_permission_mode(
                session.session_id,
                mode,
                cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
            )
            .await
            .expect("mode");
        fixture
            .engine
            .start_run(
                RunStartParams {
                    reset_fallback: false,
                    session: session.session_id,
                    client_run_id: ClientRunId::new("failed-review").expect("run ID"),
                    selection,
                    content: "request the write tool".into(),
                },
                cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
            )
            .await
            .expect("run");
        if escalates {
            let approval = wait_for_escalated_approval(&fixture.engine, session.session_id).await;
            assert_eq!(
                approval
                    .internal_decision
                    .as_ref()
                    .map(|decision| decision.reason_code),
                Some(ApprovalReasonCode::InternalAgentFailed)
            );
            assert!(!executed.is_set());
        } else {
            wait_for_session_not_running(&fixture.engine, session.session_id).await;
            let events = fixture
                .engine
                .inner
                .store
                .get(session.session_id)
                .expect("projection")
                .log
                .events();
            assert!(events.iter().any(|event| matches!(
                &event.payload,
                EventPayload::ApprovalFinalized { outcome: cookie_agent_protocol::Open::Known(cookie_agent_protocol::ApprovalFinalization::Decided { decision, .. }), .. }
                    if decision.outcome == ApprovalFinalOutcome::Rejected
                        && decision.reason_code == ApprovalReasonCode::AutoApproveNRejected
            )));
            assert!(!executed.is_set());
        }
        captured.abort();
        fixture.engine.shutdown().await;
    }
}

/// The message a model sees for a call the approval reviewer denied names
/// the reviewer, not the user (approval reviewer spec section 10, e).
#[tokio::test]
async fn a_reviewer_denial_names_the_reviewer() {
    let (endpoint, captured) = scripted_approval_server(r#"{"decision":"deny"}"#).await;
    let (fixture, selection) = approval_fixture_with_endpoint(&endpoint);
    let executed = Arc::new(TestFlag::default());
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestWriteProvider {
            executed: Arc::clone(&executed),
        }),
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("session");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("reviewer-denial").expect("run ID"),
                selection,
                content: "request the write tool".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("run");
    let termination = await_event(
        &fixture.engine,
        session.session_id,
        "denied tool termination",
        |event| matches!(&event.payload, EventPayload::ToolCallTerminated { .. }),
    )
    .await;
    let EventPayload::ToolCallTerminated { termination } = &termination.payload else {
        unreachable!("matched termination");
    };
    let message = termination.error.as_ref().expect("denial").message.as_str();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(message).expect("denial JSON"),
        serde_json::json!({
            "kind": "tool_denied",
            "source": "approval_reviewer",
            "reason": "the approval reviewer denied this call",
            "feedback": null,
        })
    );
    assert!(!executed.is_set());
    captured.abort();
    fixture.engine.shutdown().await;
}

/// The root's log records the tree's permission mode, once per change, and
/// a restart restores it (approval reviewer spec section 10, f).
#[tokio::test]
async fn the_permission_mode_survives_a_restart() {
    let (endpoint, captured) = scripted_approval_server(r#"{"decision":"allow"}"#).await;
    let (mut fixture, selection) = approval_fixture_with_endpoint(&endpoint);
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestWriteProvider {
            executed: Arc::new(TestFlag::default()),
        }),
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("session");
    for mode in [
        PermissionMode::AutoApproveN,
        PermissionMode::AutoApproveN,
        PermissionMode::Ask,
    ] {
        fixture
            .engine
            .set_permission_mode(
                session.session_id,
                mode,
                cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
            )
            .await
            .expect("mode");
    }
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("mode-restart").expect("run ID"),
                selection,
                content: "request the write tool".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("run");
    let approval = wait_for_escalated_approval(&fixture.engine, session.session_id).await;
    approve_once(&fixture.engine, &approval, "mode-restart-approval").await;
    wait_for_session_not_running(&fixture.engine, session.session_id).await;
    let modes = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("projection")
        .log
        .events()
        .iter()
        .filter_map(|event| match event.payload {
            EventPayload::PermissionModeSet { mode } => {
                assert_eq!(event.run_id, None);
                Some(mode)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(modes, [PermissionMode::AutoApproveN, PermissionMode::Ask]);

    fixture.engine.shutdown().await;
    fixture.engine = reopen_engine(&fixture);
    assert_eq!(
        fixture.engine.permission_mode(session.session_id),
        PermissionMode::Ask
    );
    captured.abort();
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn reviewer_session_rule_persists_independently_of_the_call_verdict() {
    let (endpoint, responses, captured) = scripted_channel_server(5).await;
    let (mut fixture, selection) = custom_fixture_with_endpoint_and_primary_agent(
        &endpoint,
        "---\ndescription: Persistent reviewer rule test\nmode: primary\nenabled: true\nmodels: [{ model: \"custom.test/group/model\", variant: base }]\npermissions:\n  read: ask\n  write:\n    'results/denied.txt': deny\n    '*': ask\n---\nProcess test results.\n",
    );
    let workspace = fixture._directory.path().canonicalize().unwrap();
    let results = workspace.join("results");
    std::fs::create_dir(&results).unwrap();
    std::fs::write(results.join("unrelated.txt"), "input").unwrap();
    let context = cookie_agent_runtime_api::WorkspaceContext::new(&workspace).unwrap();
    let register = |engine: &crate::Engine| {
        engine.register_tool_provider(
            crate::ToolLayer::Local,
            Arc::new(cookie_agent_coding_runtime::read::ReadTool::new(&context)),
        );
        engine.register_tool_provider(
            crate::ToolLayer::Local,
            Arc::new(cookie_agent_coding_runtime::write::WriteTool::new(&context)),
        );
    };
    register(&fixture.engine);
    let session = fixture
        .engine
        .create_session(selection.clone())
        .unwrap()
        .session_id;
    let origin = cookie_agent_protocol::EventOrigin::new("client:test").unwrap();
    fixture
        .engine
        .set_permission_mode(session, PermissionMode::AutoApprove, origin)
        .await
        .unwrap();
    let write = |id, path| {
        (
            id,
            "write",
            serde_json::json!({"path": path, "content": "generated"}),
        )
    };
    for response in [
        MatchedScriptedResponse::last_message_contains(
            "create-rule",
            scripted_tool_batch_body(&[(
                "current",
                "read",
                serde_json::json!({"path": "results/unrelated.txt"}),
            )]),
        ),
        MatchedScriptedResponse::last_message_contains(
            "<approval_request>",
            scripted_tool_batch_body(&[(
                "new-rule",
                "permission_rule_create",
                serde_json::json!({"action": "write", "resource": "results/*", "decision": "deny",
                    "reason": "The user authorized writing generated results.",
                    "verdict_reason": "The unrelated read is not authorized."}),
            )]),
        ),
        MatchedScriptedResponse::last_message_role("tool", scripted_text_body("read refused")),
        MatchedScriptedResponse::last_message_contains(
            "use-rule-after-restart",
            scripted_tool_batch_body(&[
                write("saved-rule", "results/new.txt"),
                write("explicit-deny", "results/denied.txt"),
            ]),
        ),
        MatchedScriptedResponse::last_message_role("tool", scripted_text_body("writes processed")),
    ] {
        responses.send(response).unwrap();
    }
    run_replay_test_turn(&fixture, session, &selection, "create-rule").await;
    let approval = fixture
        .engine
        .list_approvals(session, None)
        .unwrap()
        .approvals
        .pop()
        .unwrap();
    assert_eq!(approval.status, ApprovalStatus::Rejected);
    let decision = approval.internal_decision.as_ref().unwrap();
    assert_eq!(
        decision.rationale.as_deref(),
        Some("The unrelated read is not authorized.")
    );
    fixture.engine.shutdown().await;
    fixture.engine = reopen_engine(&fixture);
    register(&fixture.engine);
    let projection = fixture.engine.inner.store.get(session).unwrap();
    let [rule] = projection.permission_overlay.reviewer_rules.as_slice() else {
        panic!("expected one persisted reviewer rule");
    };
    assert_eq!(rule.key.action, PermissionAction::WRITE);
    assert_eq!(rule.key.runtime.as_ref(), approval.request.runtime_id());
    assert!(rule.key.runtime.is_some());
    assert_eq!(rule.key.resource.as_str(), "results/*");
    assert_eq!(rule.attribution.approval_id, approval.request.approval_id());
    assert_eq!(
        rule.attribution.reason,
        "The user authorized writing generated results."
    );

    run_replay_test_turn(&fixture, session, &selection, "use-rule-after-restart").await;
    assert_eq!(
        std::fs::read_to_string(results.join("new.txt")).unwrap(),
        "generated"
    );
    assert!(!results.join("denied.txt").exists());
    assert_eq!(
        fixture
            .engine
            .list_approvals(session, None)
            .unwrap()
            .approvals
            .len(),
        1
    );
    let requests = with_watchdog("persistent rule fixture completion", captured)
        .await
        .unwrap();
    assert!(requests[1].contains("permission_rule_create"));
    assert!(!requests[0].contains("permission_rule_create"));
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn approve_once_saves_an_edited_suggested_rule_once() {
    let (endpoint, responses, captured) = scripted_channel_server(2).await;
    let (mut fixture, selection) = custom_fixture_with_endpoint_and_primary_agent(
        &endpoint,
        "---\ndescription: Editable suggestion test\nmode: primary\nenabled: true\nmodels: [{ model: \"custom.test/group/model\", variant: base }]\npermissions:\n  read: ask\n  write: ask\n---\nRead the result.\n",
    );
    let workspace = fixture._directory.path().canonicalize().unwrap();
    std::fs::create_dir_all(workspace.join("results/nested")).unwrap();
    std::fs::write(workspace.join("results/nested/input.txt"), "input").unwrap();
    let context = cookie_agent_runtime_api::WorkspaceContext::new(&workspace).unwrap();
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(cookie_agent_coding_runtime::read::ReadTool::new(&context)),
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .unwrap()
        .session_id;
    let origin = cookie_agent_protocol::EventOrigin::new("client:test").unwrap();
    fixture
        .engine
        .set_permission_mode(session, PermissionMode::Ask, origin.clone())
        .await
        .unwrap();
    let suggestion = |pattern, enabled| PermissionRuleSuggestion {
        key: PermissionRuleKey {
            action: PermissionAction::READ,
            runtime: None,
            resource: WildcardPattern::new(pattern).unwrap(),
        },
        enabled,
    };
    fixture
        .engine
        .set_session_permission_suggestions(
            session,
            vec![
                suggestion("results/*", true),
                suggestion("results/nested/*", true),
                suggestion("results/nested/input.txt", false),
                suggestion("unrelated/*", true),
            ],
            origin.clone(),
        )
        .await
        .unwrap();
    responses
        .send(MatchedScriptedResponse::last_message_role(
            "user",
            scripted_tool_batch_body(&[(
                "read-input",
                "read",
                serde_json::json!({"path": "./results/nested/../nested/input.txt"}),
            )]),
        ))
        .unwrap();
    responses
        .send(MatchedScriptedResponse::last_message_role(
            "tool",
            scripted_text_body("read complete"),
        ))
        .unwrap();
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session,
                client_run_id: ClientRunId::new("editable-rule").unwrap(),
                selection,
                content: "approve this read and save an independent scope".into(),
            },
            origin.clone(),
        )
        .await
        .unwrap();
    let approval = wait_for_escalated_approval(&fixture.engine, session).await;
    let runtime = approval
        .request
        .runtime_id()
        .cloned()
        .expect("native read runtime");
    let suggested = &approval.request.constraints().suggested_session_rules;
    assert_eq!(
        suggested
            .iter()
            .map(|key| key.resource.as_str())
            .collect::<Vec<_>>(),
        ["results/nested/*", "results/*"]
    );
    assert!(
        suggested
            .iter()
            .all(|key| key.runtime.as_ref() == Some(&runtime))
    );
    let saved = PermissionRuleKey {
        action: PermissionAction::WRITE,
        runtime: Some(runtime),
        resource: WildcardPattern::new("outputs/*").unwrap(),
    };
    let valid = ApprovalRespondParams {
        session,
        approval_id: approval.request.approval_id(),
        request_revision: approval.request.revision(),
        operation_fingerprint: approval.request.operation_fingerprint().clone(),
        client_response_id: ClientResponseId::new("accepted-edit").unwrap(),
        decision: ApprovalUserDecision::ApproveOnce,
        feedback: None,
        agent_option: None,
        session_rule: Some(saved.clone()),
    };
    let mut wrong_runtime = saved.clone();
    wrong_runtime.runtime = Some(RuntimeId::new("other_machine").unwrap());
    let disallowed = fixture
        .engine
        .approval_respond(
            ApprovalRespondParams {
                session_rule: Some(wrong_runtime),
                ..valid.clone()
            },
            origin.clone(),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(disallowed, EngineError::ApprovalResponse(failure) if failure.code == ApprovalRespondErrorCode::DecisionNotAllowed)
    );
    let mut incompatible = saved.clone();
    incompatible.action = PermissionAction::MESSAGE;
    let invalid_scope = fixture
        .engine
        .approval_respond(
            ApprovalRespondParams {
                session_rule: Some(incompatible),
                ..valid.clone()
            },
            origin.clone(),
        )
        .await
        .unwrap_err();
    assert!(matches!(invalid_scope, EngineError::Permission(_)));

    assert!(
        fixture
            .engine
            .inner
            .store
            .get(session)
            .unwrap()
            .permission_overlay
            .rules
            .is_empty()
    );
    let response = fixture
        .engine
        .approval_respond(valid.clone(), origin.clone())
        .await
        .unwrap();
    assert_eq!(response.approval.status, ApprovalStatus::Approved);
    wait_for_session_not_running(&fixture.engine, session).await;
    with_watchdog("edited rule fixture completion", captured)
        .await
        .unwrap();
    fixture.engine.shutdown().await;
    fixture.engine = reopen_engine(&fixture);
    let retry = fixture
        .engine
        .approval_respond(valid.clone(), origin.clone())
        .await
        .unwrap();
    assert_eq!(retry, response);
    let conflict = fixture
        .engine
        .approval_respond(
            ApprovalRespondParams {
                session_rule: None,
                ..valid
            },
            origin,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(conflict, EngineError::ApprovalResponse(failure) if failure.code == ApprovalRespondErrorCode::IdempotencyConflict)
    );
    let projection = fixture.engine.inner.store.get(session).unwrap();
    assert!(projection.permission_overlay.reviewer_rules.is_empty());
    assert_eq!(
        projection.permission_overlay.rules,
        [saved.with_effect(PermissionEffect::Allow)]
    );
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn reviewer_session_rule_is_discarded_after_a_permission_change() {
    let tool_call = scripted_tool_batch_body(&[("pending", "write", serde_json::json!({}))]);
    let review = scripted_tool_batch_body(&[(
        "new-rule",
        "permission_rule_create",
        serde_json::json!({"action": "write", "resource": "*", "decision": "allow", "reason": "The user requested writes."}),
    )]);
    for change_mode in [false, true] {
        let (endpoint, captured, reached, release) = scripted_server_with_delayed_response(
            vec![
                tool_call.clone(),
                review.clone(),
                scripted_text_body("write cancelled"),
            ],
            1,
        )
        .await;
        let (fixture, selection) = approval_fixture_with_endpoint(&endpoint);
        let executed = Arc::new(TestFlag::default());
        fixture.engine.register_tool_provider(
            crate::ToolLayer::Local,
            Arc::new(TestWriteProvider {
                executed: Arc::clone(&executed),
            }),
        );
        let session = fixture
            .engine
            .create_session(selection.clone())
            .unwrap()
            .session_id;
        let origin = cookie_agent_protocol::EventOrigin::new("client:test").unwrap();
        fixture
            .engine
            .start_run(
                RunStartParams {
                    reset_fallback: false,
                    session,
                    client_run_id: ClientRunId::new("stale-review").unwrap(),
                    selection,
                    content: "request the write tool".into(),
                },
                origin.clone(),
            )
            .await
            .unwrap();
        with_watchdog("review in flight", reached).await.unwrap();
        if change_mode {
            fixture
                .engine
                .set_permission_mode(session, PermissionMode::Ask, origin)
                .await
                .unwrap();
        } else {
            fixture
                .engine
                .set_session_permission(
                    session,
                    &PermissionAction::WRITE,
                    None,
                    WildcardPattern::new("*").unwrap(),
                    PermissionEffect::Deny,
                    origin,
                )
                .await
                .unwrap();
        }
        release.notify_one();
        wait_for_session_not_running(&fixture.engine, session).await;
        let requests = with_watchdog("stale rule fixture completion", captured)
            .await
            .unwrap();
        assert!(requests[1].contains("permission_rule_create"));
        assert!(!executed.is_set());
        let record = fixture
            .engine
            .list_approvals(session, None)
            .unwrap()
            .approvals
            .pop()
            .unwrap();
        assert_eq!(record.status, ApprovalStatus::Cancelled);
        assert!(
            fixture
                .engine
                .inner
                .store
                .get(session)
                .unwrap()
                .permission_overlay
                .reviewer_rules
                .is_empty()
        );
        fixture.engine.shutdown().await;
    }
}

/// The approval a mode change decided, by its final decision.
fn mode_decision(
    engine: &crate::Engine,
    session: cookie_agent_protocol::SessionId,
    approval_id: cookie_agent_protocol::ApprovalId,
) -> Option<(
    cookie_agent_protocol::ApprovalFinalOutcome,
    ApprovalReasonCode,
)> {
    engine
        .inner
        .store
        .get(session)
        .expect("projection")
        .log
        .events()
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::ApprovalFinalized {
                approval_id: event_id,
                outcome:
                    cookie_agent_protocol::Open::Known(
                        cookie_agent_protocol::ApprovalFinalization::Decided { decision, .. },
                    ),
                ..
            } if event_id == &approval_id
                && matches!(
                    decision.source,
                    ApprovalDecisionSource::PermissionMode | ApprovalDecisionSource::Policy
                ) =>
            {
                Some((decision.outcome, decision.reason_code))
            }
            _ => None,
        })
}

/// Switching the tree to `auto_approve_y` while the reviewer's escalation
/// waits on the user approves it, as the mode approves an escalation, and
/// the call runs (reported 2026-12-07: a subagent set to `auto-approve-y`
/// still asked).
#[tokio::test]
async fn switching_to_auto_approve_y_approves_an_escalation_already_waiting() {
    let (endpoint, captured) = scripted_approval_server(r#"{"decision":"ask"}"#).await;
    let (fixture, selection) = approval_fixture_with_endpoint(&endpoint);
    let executed = Arc::new(TestFlag::default());
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestWriteProvider {
            executed: Arc::clone(&executed),
        }),
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("session");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: cookie_agent_protocol::ClientRunId::new("mode-switch").unwrap(),
                selection,
                content: "request the write tool".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("run");
    let approval = wait_for_escalated_approval(&fixture.engine, session.session_id).await;
    fixture
        .engine
        .set_permission_mode(
            session.session_id,
            PermissionMode::AutoApproveY,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("auto-approve-y");
    wait_for_tool_execution(&fixture.engine, session.session_id, &executed).await;
    assert_eq!(
        mode_decision(
            &fixture.engine,
            session.session_id,
            approval.request.approval_id()
        ),
        Some((
            cookie_agent_protocol::ApprovalFinalOutcome::Approved,
            ApprovalReasonCode::AutoApproveYApproved
        ))
    );
    wait_for_session_not_running(&fixture.engine, session.session_id).await;
    captured.abort();
    fixture.engine.shutdown().await;
}

/// An approval no reviewer looked at (`ask` mode) stays with the user when
/// the tree switches to `auto_approve_y`, and `yolo` approves it.
#[tokio::test]
async fn an_unreviewed_approval_waits_through_auto_approve_y_and_yolo_approves_it() {
    let (endpoint, captured) = scripted_approval_server(r#"{"decision":"allow"}"#).await;
    let (fixture, selection) = approval_fixture_with_endpoint(&endpoint);
    let executed = Arc::new(TestFlag::default());
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestWriteProvider {
            executed: Arc::clone(&executed),
        }),
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("session");
    let origin = || cookie_agent_protocol::EventOrigin::new("client:test").unwrap();
    fixture
        .engine
        .set_permission_mode(session.session_id, PermissionMode::Ask, origin())
        .await
        .expect("ask mode");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: cookie_agent_protocol::ClientRunId::new("unreviewed").unwrap(),
                selection,
                content: "request the write tool".into(),
            },
            origin(),
        )
        .await
        .expect("run");
    let approval = wait_for_escalated_approval(&fixture.engine, session.session_id).await;
    let approval_id = approval.request.approval_id();
    fixture
        .engine
        .set_permission_mode(session.session_id, PermissionMode::AutoApproveY, origin())
        .await
        .expect("auto-approve-y");
    assert_eq!(
        mode_decision(&fixture.engine, session.session_id, approval_id),
        None
    );
    assert!(
        !executed.is_set(),
        "an unreviewed call ran without the user"
    );
    fixture
        .engine
        .set_permission_mode(session.session_id, PermissionMode::Yolo, origin())
        .await
        .expect("yolo");
    wait_for_tool_execution(&fixture.engine, session.session_id, &executed).await;
    assert_eq!(
        mode_decision(&fixture.engine, session.session_id, approval_id),
        Some((
            cookie_agent_protocol::ApprovalFinalOutcome::Approved,
            ApprovalReasonCode::YoloApproved
        ))
    );
    wait_for_session_not_running(&fixture.engine, session.session_id).await;
    captured.abort();
    fixture.engine.shutdown().await;
}

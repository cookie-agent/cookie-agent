use std::sync::Arc;

use cookie_agent_protocol::{
    ClientRunId, EventPayload, PermissionMode, RunStartParams, ToolTerminationOutcome,
};

use super::support::*;

#[tokio::test]
async fn pending_steering_promotes_after_tools_and_compaction_in_admission_order() {
    let bodies = vec![
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"write-call\",\"type\":\"function\",\"function\":{\"name\":\"write\",\"arguments\":\"{}\"}}]},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":4000,\"completion_tokens\":1,\"total_tokens\":4001}}\n\n".to_owned(),
        "data: {\"choices\":[{\"delta\":{\"content\":\"{\\\"decision\\\":\\\"ask\\\"}\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n".to_owned(),
        "data: {\"choices\":[{\"delta\":{\"content\":\"compacted before steering\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n".to_owned(),
        "data: {\"choices\":[{\"delta\":{\"content\":\"continued after steering\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n".to_owned(),
        "data: {\"choices\":[{\"delta\":{\"content\":\"answered late steering\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n".to_owned(),
    ];
    let (endpoint, captured, compaction_reached, release_compaction) =
        scripted_server_with_delayed_response(bodies, 2).await;
    // A small summary cap leaves recent-history room for the steering
    // inputs, and memory stays off for the same reason.
    let (fixture, selection) = custom_fixture_with_endpoint_primary_and_internal(
        &endpoint,
        "---\ndescription: Steering compaction test\nmode: primary\nenabled: true\nmodels: [{ model: \"custom.test/group/model\", variant: base }]\npermissions:\n  write: ask\n  memory: deny\n  cron: deny\n  asset: deny\n  share: deny\n  webhook: deny\n  forward: deny\n---\nTest steering compaction.\n",
        Some((
            "compaction.md",
            "---\ndescription: compaction\nmode: internal\nenabled: true\nmodels: [{ model: \"${parent_model}\" }]\nlimits: { timeout_ms: 30000, max_output_tokens: 64 }\npermissions: {}\n---\nSummarize.\n",
        )),
        Some(500),
        false,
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
        .expect("steering session");
    let initial_input = format!("begin {}", "historical context ".repeat(300));
    let run = fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: cookie_agent_protocol::ClientRunId::new("steering-compaction")
                    .expect("run ID"),
                selection,
                content: initial_input.clone().into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("started steering run");
    let approval = wait_for_escalated_approval(&fixture.engine, session.session_id).await;
    let origin = || cookie_agent_protocol::EventOrigin::new("client:test").unwrap();
    let steered = fixture
        .engine
        .steer(run.run_id, "recall me".into(), origin())
        .await
        .expect("first admission");
    assert!(steered.accepted);
    let recall_me = steered.user_input_seq.expect("admission seq");
    // Any client can take an input back, another client's too: the
    // content goes to the one that recalled it.
    let other = cookie_agent_protocol::EventOrigin::new("client:tui-other").unwrap();
    assert_eq!(
        fixture
            .engine
            .recall_input(session.session_id, recall_me, other.clone())
            .await
            .expect("recall another client's pending input"),
        cookie_agent_protocol::SessionRecallInputResult::Recalled {
            content: "recall me".into()
        }
    );
    let recalled = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("projection")
        .log
        .events()
        .iter()
        .find(|event| {
            matches!(
                event.payload,
                cookie_agent_protocol::EventPayload::UserInputRecalled { user_input_seq, .. }
                    if user_input_seq == recall_me
            )
        })
        .map(|event| event.origin.clone())
        .expect("the recall");
    assert_eq!(
        recalled,
        Some(other),
        "recorded under the client that recalled it"
    );
    assert_eq!(
        fixture
            .engine
            .recall_input(session.session_id, recall_me, origin())
            .await
            .expect("repeated recall"),
        cookie_agent_protocol::SessionRecallInputResult::Gone
    );
    let first_pending = "first pending input";
    let mut admitted = Vec::new();
    for input in [first_pending, "second pending", "third pending"] {
        let steered = fixture
            .engine
            .steer(run.run_id, input.into(), origin())
            .await
            .expect("admission");
        assert!(steered.accepted);
        admitted.push(steered.user_input_seq.expect("admission seq"));
    }
    // Recall targets one input by seq, not the newest.
    assert_eq!(
        fixture
            .engine
            .recall_input(session.session_id, admitted[2], origin())
            .await
            .expect("targeted recall"),
        cookie_agent_protocol::SessionRecallInputResult::Recalled {
            content: "third pending".into()
        }
    );
    assert!(
        fixture
            .engine
            .steer(
                run.run_id,
                "third pending".into(),
                cookie_agent_protocol::EventOrigin::new("client:test").unwrap()
            )
            .await
            .expect("replacement admission")
            .accepted
    );
    let before_boundary = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("pending projection")
        .log
        .events();
    assert!(before_boundary.iter().any(|event| {
        matches!(
            &event.payload,
            EventPayload::UserInputAdmitted { content: input, .. } if input == first_pending
        ) && event
            .origin
            .as_ref()
            .map(cookie_agent_protocol::EventOrigin::as_str)
            == Some("client:test")
    }));
    assert!(!before_boundary.iter().any(|event| matches!(
        &event.payload,
        EventPayload::UserInputSubmitted { content: input, .. } if input != &initial_input
    )));
    approve_once(&fixture.engine, &approval, "steering-race-approval").await;
    wait_for_tool_execution(&fixture.engine, session.session_id, &executed).await;
    with_watchdog("compaction_reached fixture completion", compaction_reached)
        .await
        .expect("usage compaction started");
    let during_reservation = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        fixture.engine.steer(
            run.run_id,
            "fourth pending".into(),
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        ),
    )
    .await
    .expect("steer is not blocked by compaction")
    .expect("steer during compaction");
    assert!(during_reservation.accepted);
    release_compaction.notify_one();
    let requests = with_watchdog("captured fixture completion", captured)
        .await
        .expect("steering server task");
    assert_eq!(requests.len(), 5);
    assert!(!requests[0].contains("first pending"));
    // Promoted before compaction, the steering inputs fit the verbatim tail.
    assert!(requests[3].contains("compacted before steering"));
    for input in [first_pending, "second pending", "third pending"] {
        assert!(
            requests[3].contains(input),
            "missing {input:?}: {}",
            requests[3]
        );
    }
    assert!(!requests[3].contains("fourth pending"));
    assert!(requests[4].contains("fourth pending"));
    assert!(!requests[3].contains("recall me"));
    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("steering projection")
        .log
        .events();
    let checkpoint = events
        .iter()
        .find(|event| {
            matches!(
                event.payload,
                EventPayload::ContextCheckpointCommitted { .. }
            )
        })
        .expect("usage checkpoint");
    assert_eq!(
        checkpoint.origin.as_ref().map(|origin| origin.as_str()),
        Some("engine:auto-compact")
    );
    let checkpoint_seq = checkpoint.seq;
    let tool_result_seq = events
        .iter()
        .find_map(|event| {
            matches!(event.payload, EventPayload::ToolCallTerminated { .. }).then_some(event.seq)
        })
        .expect("tool result");
    let submitted = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::UserInputSubmitted { content: input, .. } if input != &initial_input => {
                Some((
                    event.seq,
                    input.as_plain_text().into_owned(),
                    event.origin.as_ref(),
                ))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        submitted
            .iter()
            .map(|(_, input, _)| input.as_str())
            .collect::<Vec<_>>(),
        vec![
            first_pending,
            "second pending",
            "third pending",
            "fourth pending"
        ]
    );
    assert!(submitted.iter().all(|(_, _, origin)| {
        origin.map(cookie_agent_protocol::EventOrigin::as_str) == Some("client:test")
    }));
    let first_steering_seq = submitted[0].0;
    let next_attempt_seq = events
        .iter()
        .find_map(|event| {
            (event.seq > first_steering_seq
                && matches!(event.payload, EventPayload::ModelAttemptStarted { .. }))
            .then_some(event.seq)
        })
        .expect("next model request");
    assert!(
        tool_result_seq < first_steering_seq
            && submitted[2].0 < checkpoint_seq
            && checkpoint_seq < next_attempt_seq
            && next_attempt_seq < submitted[3].0
    );
    assert!(events.iter().any(|event| {
        matches!(
            event.payload,
            EventPayload::ApprovalStep {
                step: cookie_agent_protocol::Open::Known(
                    cookie_agent_protocol::ApprovalStep::UserDecision { .. }
                ),
                ..
            }
        ) && event
            .origin
            .as_ref()
            .map(cookie_agent_protocol::EventOrigin::as_str)
            == Some("user")
    }));
    assert!(events.iter().any(|event| {
        matches!(event.payload, EventPayload::ApprovalFinalized { .. })
            && event
                .origin
                .as_ref()
                .map(cookie_agent_protocol::EventOrigin::as_str)
                == Some("engine:approvals")
    }));
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn cancelling_a_stream_drains_chunks_before_tool_termination() {
    let (endpoint, responses, captured) = scripted_channel_server(1).await;
    responses
        .send(MatchedScriptedResponse::last_message_role(
            "user",
            scripted_tool_body(
                "stream-cancel",
                "bash",
                serde_json::json!({"command":"stream"}),
            ),
        ))
        .expect("scripted tool response");
    let (fixture, selection) = custom_fixture_with_endpoint_and_primary_agent(
        &endpoint,
        "---\ndescription: Streaming cancellation test\nmode: primary\nenabled: true\nmodels: [{ model: \"custom.test/group/model\", variant: base }]\npermissions:\n  bash: allow\n---\nTest streaming cancellation.\n",
    );
    let output_started = Arc::new(tokio::sync::Notify::new());
    let awaiting_cancellation = Arc::new(tokio::sync::Notify::new());
    let cleanup_progress_sent = Arc::new(tokio::sync::Notify::new());
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestStreamingBashProvider {
            output_started: Arc::clone(&output_started),
            awaiting_cancellation: Arc::clone(&awaiting_cancellation),
            cleanup_progress_sent,
        }),
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("streaming session");
    fixture
        .engine
        .set_permission_mode(
            session.session_id,
            PermissionMode::Yolo,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("yolo mode");
    let live = record_live_messages(&fixture.engine, session.session_id).await;
    let run = fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("stream-cancel").expect("client run id"),
                selection,
                content: "start stream".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("run started")
        .run_id;
    if tokio::time::timeout(test_timeout(2), output_started.notified())
        .await
        .is_err()
    {
        panic!(
            "first output chunk timed out: {:#?}",
            fixture
                .engine
                .inner
                .store
                .get(session.session_id)
                .expect("timed out projection")
                .log
                .events()
        );
    }
    let call_id = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("streaming projection")
        .log
        .events()
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::ToolCallStarted { start } if event.run_id == Some(run) => {
                Some(start.tool_call_id)
            }
            _ => None,
        })
        .expect("started tool call");
    tokio::time::timeout(test_timeout(2), awaiting_cancellation.notified())
        .await
        .expect("executor awaits cancellation");
    fixture
        .engine
        .cancel_run(
            run,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("cancel run");

    await_event(
        &fixture.engine,
        session.session_id,
        "tool termination after cancellation cleanup",
        |event| {
            matches!(
                &event.payload,
                EventPayload::ToolCallTerminated { termination }
                    if termination.tool_call_id == call_id
            )
        },
    )
    .await;
    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("final projection")
        .log
        .events();
    events
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::ToolCallTerminated { termination }
                if termination.tool_call_id == call_id =>
            {
                assert_eq!(termination.outcome, ToolTerminationOutcome::Cancelled);
                let result = termination.result.as_ref().expect("incomplete output");
                let retained = result.retained_output.as_ref().unwrap();
                assert!(retained.incomplete);
                assert!(
                    result
                        .output
                        .contains("authoritative start\nauthoritative cleanup\n"),
                    "{}",
                    result.output
                );
                assert_eq!(retained.streams[0].reference, None);
                assert!(!result.output.contains("before cancellation"));
                assert_eq!(
                    termination.error.as_ref().unwrap().message.as_str(),
                    "Interrupted by the user before it finished."
                );
                Some(event.seq)
            }
            _ => None,
        })
        .expect("terminal sequence");
    // Progress is live-only: every chunk, including the cleanup's, was
    // delivered ahead of the termination, and none was stored.
    assert!(!events.iter().any(|event| event.payload.is_transient()));
    assert_eq!(
        live_progress_chunks(&live, call_id).await,
        ["before cancellation", "during cancellation cleanup"]
    );

    assert_eq!(
        with_watchdog("captured fixture completion", captured)
            .await
            .expect("scripted server")
            .len(),
        1
    );
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn cancelling_non_delegate_with_session_shaped_metadata_stays_generic() {
    for command in ["session-shaped", "null-session-shaped"] {
        let (fixture, session_id, run_id, call_id, awaiting_cancellation, _, captured, _) =
            start_streaming_bash_test_run(command).await;
        tokio::time::timeout(test_timeout(2), awaiting_cancellation.notified())
            .await
            .expect("executor awaits cancellation");
        fixture
            .engine
            .cancel_run(
                run_id,
                cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
            )
            .await
            .expect("cancel external tool");
        let terminal = await_event(
            &fixture.engine,
            session_id,
            "external tool cancellation",
            |event| {
                matches!(&event.payload, EventPayload::ToolCallTerminated { termination }
                if termination.tool_call_id == call_id)
            },
        )
        .await;
        let EventPayload::ToolCallTerminated { termination } = terminal.payload else {
            unreachable!("awaited tool termination");
        };
        assert_eq!(termination.outcome, ToolTerminationOutcome::Cancelled);
        let result = termination.result.as_ref().expect("incomplete output");
        assert!(result.retained_output.as_ref().unwrap().incomplete);
        assert!(result.metadata.is_null());
        assert!(!result.output.contains("external cleanup result"));
        assert_eq!(
            termination.error.unwrap().message.as_str(),
            "Interrupted by the user before it finished."
        );
        assert_eq!(
            with_watchdog("captured fixture completion", captured)
                .await
                .expect("scripted server")
                .len(),
            1
        );
        fixture.engine.shutdown().await;
    }
}

/// The terminal error of the streaming bash call `call_id` in `session_id`.
async fn streaming_call_error(
    engine: &crate::Engine,
    session_id: cookie_agent_protocol::SessionId,
    call_id: cookie_agent_protocol::ToolCallId,
) -> String {
    let terminal = await_event(engine, session_id, "interrupted tool call", |event| {
        matches!(&event.payload, EventPayload::ToolCallTerminated { termination }
            if termination.tool_call_id == call_id)
    })
    .await;
    let EventPayload::ToolCallTerminated { termination } = terminal.payload else {
        unreachable!("awaited tool termination");
    };
    assert_eq!(termination.outcome, ToolTerminationOutcome::Cancelled);
    termination
        .error
        .expect("termination error")
        .message
        .to_string()
}

#[tokio::test]
async fn a_cancellation_the_user_did_not_ask_for_names_its_cause() {
    // Another origin than a client.
    let (fixture, session_id, run_id, call_id, awaiting_cancellation, _, _captured, _) =
        start_streaming_bash_test_run("session-shaped").await;
    with_watchdog(
        "executor awaits cancellation",
        awaiting_cancellation.notified(),
    )
    .await;
    fixture
        .engine
        .cancel_run(
            run_id,
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
        )
        .await
        .expect("cancel as the engine");
    assert_eq!(
        streaming_call_error(&fixture.engine, session_id, call_id).await,
        "Interrupted by `engine:test` before it finished."
    );
    fixture.engine.shutdown().await;

    // The engine's recorded reason, as when a parent stops its subagent.
    let (fixture, session_id, run_id, call_id, awaiting_cancellation, _, _captured, _) =
        start_streaming_bash_test_run("session-shaped").await;
    with_watchdog(
        "executor awaits cancellation",
        awaiting_cancellation.notified(),
    )
    .await;
    fixture
        .engine
        .cancel_run_durably(
            run_id,
            Some("stopped by its parent with stop_background".into()),
        )
        .expect("cancel with a reason");
    assert_eq!(
        streaming_call_error(&fixture.engine, session_id, call_id).await,
        "Interrupted before it finished: stopped by its parent with stop_background."
    );
    fixture.engine.shutdown().await;
}

#[test]
fn the_generic_interrupted_result_names_each_cause() {
    use crate::runtime::CancelCause;
    use crate::runtime::tool_execution::interrupted_message;
    assert_eq!(
        interrupted_message(Some(&CancelCause::User), true),
        "Interrupted by the user before it finished; cleanup deadline elapsed."
    );
    assert_eq!(
        interrupted_message(Some(&CancelCause::Shutdown), true),
        "Interrupted by engine shutdown before it finished; cleanup deadline elapsed."
    );
    assert_eq!(
        interrupted_message(
            Some(&CancelCause::Reason("admission failed.".into())),
            false
        ),
        "Interrupted before it finished: admission failed."
    );
    assert_eq!(
        interrupted_message(None, false),
        "Interrupted before it finished: its run was cancelled."
    );
}

#[tokio::test]
async fn cancellation_deadline_bounds_a_wedged_tool_without_hanging() {
    use futures_util::FutureExt as _;

    let (
        fixture,
        session_id,
        run_id,
        call_id,
        awaiting_cancellation,
        cleanup_progress_sent,
        captured,
        _,
    ) = start_streaming_bash_test_run("wedge").await;
    tokio::time::timeout(test_timeout(2), awaiting_cancellation.notified())
        .await
        .expect("executor awaits cancellation");
    // Hold the blocking job after it enqueues progress but before send().await can
    // resume. Progress receipt, not the producer's continuation, proves acceptance.
    let (delivery_enqueued, release_delivery) = crate::runtime::block_artifact_io_for_test(
        fixture.engine.inner.artifacts.io_test_hook(),
        "capture_delivery",
        None,
    );
    let cancelled_at = std::time::Instant::now();
    fixture
        .engine
        .cancel_run(
            run_id,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("cancel wedged run");
    tokio::time::timeout(test_timeout(1), delivery_enqueued)
        .await
        .expect("blocking delivery reached")
        .expect("blocking job enqueued progress");
    assert!(cleanup_progress_sent.notified().now_or_never().is_none());
    release_delivery
        .send(())
        .expect("release delivered I/O job");
    let terminal = await_event(
        &fixture.engine,
        session_id,
        "bounded cancellation cleanup",
        |event| {
            matches!(
                &event.payload,
                EventPayload::ToolCallTerminated { termination }
                    if termination.tool_call_id == call_id && termination.error.is_some()
            )
        },
    )
    .await;
    let EventPayload::ToolCallTerminated { termination } = terminal.payload else {
        unreachable!("awaited tool termination")
    };
    assert_eq!(termination.outcome, ToolTerminationOutcome::Cancelled);
    let result = termination
        .result
        .as_ref()
        .expect("incomplete output survives display discard");
    let retained = result.retained_output.as_ref().unwrap();
    assert!(retained.incomplete);
    assert!(
        result
            .output
            .contains("authoritative start\nauthoritative cleanup\n"),
        "{}",
        result.output
    );
    assert_eq!(retained.streams[0].reference, None);
    let error_message = termination
        .error
        .expect("termination error")
        .message
        .to_string();
    // The message shows the cleanup deadline, not the wedged tool, ended the
    // call; how long after the deadline depends on the machine's load.
    assert!(
        cancelled_at.elapsed() >= crate::runtime::tool_execution::TOOL_CANCELLATION_CLEANUP_TIMEOUT
    );
    assert_eq!(
        error_message,
        "Interrupted by the user before it finished; cleanup deadline elapsed."
    );
    assert_eq!(
        with_watchdog("captured fixture completion", captured)
            .await
            .expect("scripted server")
            .len(),
        1
    );
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn user_input_transform_audit_uses_the_final_chain_value() {
    let capabilities = r#"{"producer_messaging":false,"subscribe_events":[],"subscribe_bus":false,"publish_bus":false,"intercept":[{"hook":"user_before_input"}]}"#;
    let cases = [
        (
            "noop",
            vec![(
                "only",
                r#"{"action":"transform","content":[{"type":"text","text":"original"}]}"#,
            )],
            "original",
            None,
        ),
        (
            "returned",
            vec![
                (
                    "first",
                    r#"{"action":"transform","content":[{"type":"text","text":"intermediate"}]}"#,
                ),
                (
                    "second",
                    r#"{"action":"transform","content":[{"type":"text","text":"original"}]}"#,
                ),
            ],
            "original",
            None,
        ),
        (
            "changed",
            vec![(
                "only",
                r#"{"action":"transform","content":[{"type":"text","text":"transformed"}]}"#,
            )],
            "transformed",
            Some(("original", "transformed")),
        ),
    ];

    for (name, results, expected_input, expected_audit) in cases {
        let (endpoint, captured) = scripted_model_server().await;
        let (mut fixture, selection) = custom_fixture_with_endpoint(&endpoint);
        let plugins = results
            .into_iter()
            .map(|(plugin, result)| {
                (
                    plugin.into(),
                    interception_plugin(
                        plugin,
                        &[
                            ("FIXTURE_CAPABILITIES", capabilities.into()),
                            ("FIXTURE_USER_BEFORE_INPUT_RESULT", result.into()),
                        ],
                    ),
                )
            })
            .collect();
        reopen_with_interception_plugins(&mut fixture, plugins).await;
        let session = fixture.engine.create_session(selection.clone()).unwrap();
        fixture
            .engine
            .start_run(
                RunStartParams {
                    reset_fallback: false,
                    session: session.session_id,
                    client_run_id: ClientRunId::new(format!("user-transform-{name}")).unwrap(),
                    selection,
                    content: "original".into(),
                },
                cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
            )
            .await
            .expect("run starts after transform chain");
        wait_for_session_not_running(&fixture.engine, session.session_id).await;
        let request = with_watchdog("captured fixture completion", captured)
            .await
            .unwrap();
        assert!(request.contains(expected_input));
        let events = fixture
            .engine
            .inner
            .store
            .get(session.session_id)
            .unwrap()
            .log
            .events();
        assert!(events.iter().any(|event| matches!(
            &event.payload,
            EventPayload::UserInputSubmitted { content: input, .. } if input == expected_input
        )));
        let audits = events
            .iter()
            .filter_map(|event| match &event.payload {
                EventPayload::UserInputTransformed {
                    original_content: original_input,
                    content: input,
                } => Some((
                    original_input.as_plain_text().into_owned(),
                    input.as_plain_text().into_owned(),
                )),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            audits,
            expected_audit
                .into_iter()
                .map(|(original, input)| (original.to_owned(), input.to_owned()))
                .collect::<Vec<_>>()
        );
        fixture.engine.shutdown().await;
    }
}

#[tokio::test]
async fn active_run_steering_uses_user_input_interception_and_audit() {
    let (endpoint, responses, captured) = scripted_channel_server(2).await;
    let (mut fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let capabilities = r#"{"producer_messaging":false,"subscribe_events":[],"subscribe_bus":false,"publish_bus":false,"intercept":[{"hook":"user_before_input"}]}"#;
    reopen_with_interception_plugins(
        &mut fixture,
        vec![(
            "steer".into(),
            interception_plugin(
                "steer",
                &[
                    ("FIXTURE_CAPABILITIES", capabilities.into()),
                    ("FIXTURE_USER_TRANSFORM_FROM", "steer original".into()),
                    ("FIXTURE_USER_TRANSFORM_TO", "steer transformed".into()),
                ],
            ),
        )],
    )
    .await;
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    let started = fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("intercepted-steer").unwrap(),
                selection,
                content: "initial prompt".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .unwrap();
    let steered = fixture
        .engine
        .steer(
            started.run_id,
            "steer original".into(),
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .unwrap();
    assert!(steered.accepted);
    assert!(steered.handled_reason.is_none());
    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "initial prompt",
            scripted_text_body("first"),
        ))
        .unwrap();
    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "steer transformed",
            scripted_text_body("second"),
        ))
        .unwrap();
    wait_for_session_not_running(&fixture.engine, session.session_id).await;
    let requests = with_watchdog("captured fixture completion", captured)
        .await
        .unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests[1].contains("steer transformed"));
    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .unwrap()
        .log
        .events();
    assert!(events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::UserInputTransformed { original_content: original_input, content: input }
            if original_input == "steer original" && input == "steer transformed"
    )));
    assert!(events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::UserInputAdmitted { content: input, .. } if input == "steer transformed"
    )));
    fixture.engine.shutdown().await;
}

/// Two clients opening a session while its run starts (or it compacts) both
/// resume it once that ends: the second resume waits behind the first
/// rather than failing with "is already running" (the user, 2026-12-16).
#[tokio::test(flavor = "multi_thread")]
async fn resumes_behind_a_run_start_all_wait_and_answer() {
    let (fixture, selection) = custom_fixture();
    let engine = fixture.engine.clone();
    let session = engine
        .create_session(selection)
        .expect("session")
        .session_id;
    engine.resume(session).await.expect("first open");
    assert!(engine.reserve_compaction(session), "the barrier");
    let first = tokio::spawn({
        let engine = engine.clone();
        async move { engine.resume(session).await }
    });
    let second = tokio::spawn({
        let engine = engine.clone();
        async move { engine.resume(session).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(!first.is_finished() && !second.is_finished(), "they wait");
    engine.finish_compaction(session).await.expect("released");
    for resume in [first, second] {
        let meta = tokio::time::timeout(std::time::Duration::from_secs(10), resume)
            .await
            .expect("answered")
            .expect("joined")
            .expect("resumed");
        assert_eq!(meta.session_id, session);
    }
    fixture.engine.shutdown().await;
}

use std::sync::{Arc, atomic::Ordering};

use cookie_agent_protocol::{
    ClientRunId, EventPayload, RunStartParams, SessionId, SessionStatus, ToolTerminationOutcome,
};

use super::support::*;

#[tokio::test]
async fn background_startup_failure_releases_capacity_and_notifies() {
    let (endpoint, server) = scripted_startup_failure_delegation_server().await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Base,
        Arc::new(TestDelegateProvider {
            engine: fixture.engine.clone(),
        }),
    );
    fixture
        .engine
        .inner
        .test_hooks
        .delegate_start_failures
        .store(1, Ordering::Release);
    let parent = fixture
        .engine
        .create_session(selection.clone())
        .expect("startup failure parent");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: parent.session_id,
                client_run_id: ClientRunId::new("startup-failure-delegation").expect("run ID"),
                selection,
                content: "start five children with one injected failure".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("accepted startup failure parent");

    await_projection(
        &fixture.engine,
        parent.session_id,
        "startup failure completion",
        |parent_projection| {
            let children = fixture
                .engine
                .children(parent.session_id)
                .expect("children");
            let completed = children
                .iter()
                .filter(|child| child.status == SessionStatus::Completed)
                .count();
            let failed = children
                .iter()
                .filter(|child| child.status == SessionStatus::Failed)
                .count();
            let finished = parent_projection
                .log
                .events()
                .iter()
                .filter(|event| matches!(event.payload, EventPayload::DelegationFinished { .. }))
                .count();
            completed == 4 && failed == 1 && finished == 5
        },
    )
    .await;
    let failed = fixture
        .engine
        .children(parent.session_id)
        .expect("children")
        .into_iter()
        .find(|child| child.status == SessionStatus::Failed)
        .expect("failed startup child");
    assert!(
        fixture
            .engine
            .inner
            .delegation_events
            .entries()
            .iter()
            .find(|entry| entry.reservation.child_session_id == failed.session_id)
            .is_some_and(|entry| entry.child_run_id.is_none())
    );
    with_watchdog("server fixture completion", server)
        .await
        .expect("startup failure server");
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn fifth_background_delegate_queues_and_starts_when_a_slot_frees() {
    let (endpoint, server) = scripted_queued_delegation_server().await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    assert_eq!(fixture.config.runtime.delegation.max_concurrency, Some(4));
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Base,
        Arc::new(TestDelegateProvider {
            engine: fixture.engine.clone(),
        }),
    );
    let parent = fixture
        .engine
        .create_session(selection.clone())
        .expect("queued parent session");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: parent.session_id,
                client_run_id: ClientRunId::new("queued-delegation").expect("run ID"),
                selection,
                content: "launch five background children".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("accepted queued parent run");

    await_projection(
        &fixture.engine,
        parent.session_id,
        "queued delegation completion",
        |parent_projection| {
            let queued = parent_projection
                .log
                .events()
                .iter()
                .any(|event| is_queued(&event.payload));
            let finished = parent_projection
                .log
                .events()
                .iter()
                .filter(|event| matches!(event.payload, EventPayload::DelegationFinished { .. }))
                .count();
            let completed_children = fixture
                .engine
                .children(parent.session_id)
                .expect("children")
                .iter()
                .filter(|child| child.status == SessionStatus::Completed)
                .count();
            queued && finished == 5 && completed_children == 5
        },
    )
    .await;
    assert_eq!(
        fixture
            .engine
            .children(parent.session_id)
            .expect("children")
            .len(),
        5
    );
    with_watchdog("server fixture completion", server)
        .await
        .expect("queued delegation server");
    fixture.engine.shutdown().await;
}

/// The real `delegate_subagent` waits on a background call's handle until
/// it detaches, and a queued delegation's handle has no run yet: that wait
/// once panicked, failing the call while the queue still started the child.
#[tokio::test]
async fn a_queued_background_delegate_call_succeeds_through_the_real_tool() {
    let (endpoint, server) = scripted_queued_delegation_server().await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    fixture.engine.register_base_layer().expect("base layer");
    let parent = fixture
        .engine
        .create_session(selection.clone())
        .expect("queued parent session");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: parent.session_id,
                client_run_id: ClientRunId::new("queued-real-delegation").expect("run ID"),
                selection,
                content: "launch five background children".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("accepted queued parent run");

    let parent_projection = await_projection(
        &fixture.engine,
        parent.session_id,
        "queued delegation completion",
        |parent_projection| {
            let finished = parent_projection
                .log
                .events()
                .iter()
                .filter(|event| matches!(event.payload, EventPayload::DelegationFinished { .. }))
                .count();
            let completed_children = fixture
                .engine
                .children(parent.session_id)
                .expect("children")
                .iter()
                .filter(|child| child.status == SessionStatus::Completed)
                .count();
            finished == 5 && completed_children == 5
        },
    )
    .await;
    assert!(
        parent_projection
            .log
            .events()
            .iter()
            .any(|event| is_queued(&event.payload))
    );
    let failed = parent_projection
        .log
        .events()
        .iter()
        .filter(|event| {
            matches!(
                &event.payload,
                EventPayload::ToolCallTerminated { termination }
                    if termination.outcome == ToolTerminationOutcome::Failed
            )
        })
        .count();
    assert_eq!(failed, 0, "no delegate call fails");
    with_watchdog("server fixture completion", server)
        .await
        .expect("queued delegation server");
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn background_delegation_rejects_when_four_x_queue_is_full() {
    let (endpoint, server) = scripted_full_delegation_queue_server().await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Base,
        Arc::new(TestDelegateProvider {
            engine: fixture.engine.clone(),
        }),
    );
    let parent = fixture
        .engine
        .create_session(selection.clone())
        .expect("full queue parent");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: parent.session_id,
                client_run_id: ClientRunId::new("full-delegation-queue").expect("run ID"),
                selection,
                content: "fill the background delegation queue".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("accepted full queue parent run");

    let projection = await_projection(
        &fixture.engine,
        parent.session_id,
        "full queue parent completion",
        |projection| projection.status == SessionStatus::Completed,
    )
    .await;
    assert_eq!(
        fixture
            .engine
            .children(parent.session_id)
            .expect("children")
            .len(),
        20
    );
    assert_eq!(
        projection
            .log
            .events()
            .iter()
            .filter(|event| is_queued(&event.payload))
            .count(),
        16
    );
    assert!(projection.log.events().iter().any(|event| {
        matches!(
            &event.payload,
            EventPayload::ToolCallTerminated { termination }
                if termination.outcome == ToolTerminationOutcome::Failed
                    && termination.error.as_ref().is_some_and(|error| {
                        error.message.as_str().contains("background queue is full")
                    })
        )
    }));

    let events = projection.log.events();
    let started = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::DelegationProgressed {
                invocation_id,
                stage:
                    cookie_agent_protocol::Open::Known(
                        cookie_agent_protocol::DelegationStage::Started { child_session_id },
                    ),
            } => Some((*invocation_id, *child_session_id)),
            _ => None,
        })
        .collect::<std::collections::HashMap<_, _>>();
    let queued_ids = events
        .iter()
        .filter(|event| is_queued(&event.payload))
        .filter_map(|event| match &event.payload {
            EventPayload::DelegationProgressed { invocation_id, .. } => {
                started.get(invocation_id).copied()
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    let cancelled_id = queued_ids[0];
    let retry_id = queued_ids[1];
    fixture
        .engine
        .inner
        .test_hooks
        .delegate_terminal_append_failures
        .store(1, Ordering::Release);
    let error = fixture
        .engine
        .stop_subagent(
            parent.session_id,
            cancelled_id,
            Some("first cancellation append fails".into()),
        )
        .await
        .expect_err("injected queued cancellation append failure");
    assert!(
        error
            .to_string()
            .contains("injected delegate terminal append failure")
    );
    assert!(
        fixture
            .engine
            .delegation_queue_contains(cancelled_id)
            .expect("queued child remains in FIFO")
    );
    assert_eq!(
        fixture
            .engine
            .get_subagent_result(
                parent.session_id,
                cancelled_id,
                false,
                page_window(1, 1),
                tokio_util::sync::CancellationToken::new(),
            )
            .await
            .expect("queued child result after failed cancellation")
            .output,
        "<status>running</status>\n<content>\n</content>"
    );
    assert!(
        !fixture
            .engine
            .inner
            .store
            .get(cancelled_id)
            .expect("still queued child")
            .log
            .events()
            .iter()
            .any(|event| matches!(event.payload, EventPayload::DelegateChildTerminated { .. }))
    );
    fixture
        .engine
        .stop_subagent(
            parent.session_id,
            cancelled_id,
            Some("cancel while queued".into()),
        )
        .await
        .expect("cancel queued subagent");
    let cancelled_child = fixture
        .engine
        .inner
        .store
        .get(cancelled_id)
        .expect("cancelled queued child");
    assert_eq!(cancelled_child.status, SessionStatus::Cancelled);
    assert!(!cancelled_child.log.events().iter().any(|event| {
        matches!(
            event.payload,
            EventPayload::RunStarted { .. } | EventPayload::ModelAttemptStarted { .. }
        )
    }));
    assert!(
        fixture
            .engine
            .inner
            .delegation_events
            .entries()
            .iter()
            .find(|entry| entry.reservation.child_session_id == cancelled_id)
            .is_some_and(|entry| entry.child_run_id.is_none())
    );

    fixture
        .engine
        .inner
        .test_hooks
        .delegate_start_failures
        .store(100, Ordering::Release);
    let failure_observed = fixture
        .engine
        .inner
        .test_hooks
        .delegate_start_failure_observed
        .notified();
    let running_id = fixture
        .engine
        .children(parent.session_id)
        .expect("children")
        .into_iter()
        .find(|child| child.status == SessionStatus::Running)
        .expect("running child")
        .session_id;
    fixture
        .engine
        .stop_subagent(parent.session_id, running_id, Some("free one slot".into()))
        .await
        .expect("cancel running child");
    tokio::time::timeout(test_timeout(EVENT_WATCHDOG_SECONDS), failure_observed)
        .await
        .expect("queued startup failure injection");
    assert!(
        fixture
            .engine
            .inner
            .delegation_events
            .entries()
            .iter()
            .find(|entry| entry.reservation.child_session_id == retry_id)
            .is_some_and(|entry| entry.child_run_id.is_none())
    );
    fixture
        .engine
        .inner
        .test_hooks
        .delegate_start_failures
        .store(0, Ordering::Release);
    await_session_change(
        &fixture.engine,
        retry_id,
        "queued child retained and retried",
        || {
            fixture
                .engine
                .inner
                .delegation_events
                .entries()
                .iter()
                .find(|entry| entry.reservation.child_session_id == retry_id)
                .is_some_and(|entry| entry.child_run_id.is_some())
                .then_some(())
        },
    )
    .await;
    server.abort();
    fixture.engine.shutdown().await;
}

/// A background completion that drains the queue into a child busy with
/// another run waits for that run to end instead of retrying every 100 ms:
/// one such loop logged ten lines a second for 37 minutes.
#[tokio::test]
async fn a_queued_child_busy_with_another_run_does_not_spin_the_completion() {
    let (endpoint, server) = scripted_full_delegation_queue_server().await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Base,
        Arc::new(TestDelegateProvider {
            engine: fixture.engine.clone(),
        }),
    );
    let parent = fixture
        .engine
        .create_session(selection.clone())
        .expect("busy queue parent");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: parent.session_id,
                client_run_id: ClientRunId::new("busy-queued-child").expect("run ID"),
                selection: selection.clone(),
                content: "fill the background delegation queue".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("accepted busy queue parent run");
    let projection = await_projection(
        &fixture.engine,
        parent.session_id,
        "busy queue parent completion",
        |projection| projection.status == SessionStatus::Completed,
    )
    .await;
    let events = projection.log.events();
    let started = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::DelegationProgressed {
                invocation_id,
                stage:
                    cookie_agent_protocol::Open::Known(
                        cookie_agent_protocol::DelegationStage::Started { child_session_id },
                    ),
            } => Some((*invocation_id, *child_session_id)),
            _ => None,
        })
        .collect::<std::collections::HashMap<_, _>>();
    let first_queued = events
        .iter()
        .filter(|event| is_queued(&event.payload))
        .find_map(|event| match &event.payload {
            EventPayload::DelegationProgressed { invocation_id, .. } => {
                started.get(invocation_id).copied()
            }
            _ => None,
        })
        .expect("a queued child");

    // Someone talks to the queued child directly: it runs before its
    // delegated task could start.
    let direct = fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: first_queued,
                client_run_id: ClientRunId::new("direct-to-queued-child").expect("run ID"),
                selection,
                content: "a direct message to the queued child".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("direct run on the queued child");

    let running_id = fixture
        .engine
        .children(parent.session_id)
        .expect("children")
        .into_iter()
        .find(|child| child.status == SessionStatus::Running && child.session_id != first_queued)
        .expect("running child")
        .session_id;
    fixture
        .engine
        .stop_subagent(parent.session_id, running_id, Some("free one slot".into()))
        .await
        .expect("cancel running child");

    // The freed slot's completion now drains into the busy child. Give a
    // fixed retry loop time to show itself.
    let retries = || {
        fixture
            .engine
            .inner
            .test_hooks
            .background_completion_retries
            .load(Ordering::Acquire)
    };
    tokio::time::timeout(test_timeout(EVENT_WATCHDOG_SECONDS), async {
        while retries() == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the drain reached the busy child");
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    assert!(
        retries() <= 2,
        "the completion retried {} times while the child was busy",
        retries()
    );
    let queued_entry_started = || {
        fixture
            .engine
            .inner
            .delegation_events
            .entries()
            .iter()
            .find(|entry| entry.reservation.child_session_id == first_queued)
            .is_some_and(|entry| entry.child_run_id.is_some())
    };
    assert!(!queued_entry_started());

    // The direct run ends: the queued task starts without waiting out a
    // backoff.
    fixture
        .engine
        .cancel_run(
            direct.run_id,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("cancel the direct run");
    let ended = std::time::Instant::now();
    await_session_change(&fixture.engine, first_queued, "queued task started", || {
        queued_entry_started().then_some(())
    })
    .await;
    assert!(
        ended.elapsed() < std::time::Duration::from_secs(4),
        "the queued task started {:?} after the busy run ended",
        ended.elapsed()
    );
    server.abort();
    fixture.engine.shutdown().await;
}

fn is_queued(payload: &EventPayload) -> bool {
    matches!(
        payload,
        EventPayload::DelegationProgressed {
            stage: cookie_agent_protocol::Open::Known(
                cookie_agent_protocol::DelegationStage::Queued { .. }
            ),
            ..
        }
    )
}

/// A server for a parent that delegates five background children: the
/// first four keep running, held by the server, and every later request of
/// a child goes to the test, answered.
async fn queued_message_server() -> (
    String,
    tokio::task::JoinHandle<()>,
    tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("queued message listener");
    let address = listener.local_addr().expect("listener address");
    let (requests, received) = tokio::sync::mpsc::unbounded_channel();
    let task = tokio::spawn(async move {
        let (mut initial, _) =
            accept_scripted_planned_request(&listener, "queued message parent initial").await;
        let calls = (0..5)
            .map(|index| {
                serde_json::json!({
                    "index": index,
                    "id": format!("queued-message-delegate-{index}"),
                    "type": "function",
                    "function": {
                        "name": "delegate_subagent",
                        "arguments": serde_json::json!({
                            "agent":"worker",
                            "description":format!("Child {index}"),
                            "prompt":format!("the brief of child {index}"),
                            "background":true
                        }).to_string()
                    }
                })
            })
            .collect::<Vec<_>>();
        let initial_body = format!(
            "data: {}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\n",
            serde_json::json!({"choices":[{"delta":{"tool_calls":calls},"finish_reason":null}]})
        );
        write_scripted_sse(&mut initial, &initial_body).await;
        let mut held = Vec::new();
        loop {
            let (mut socket, request) =
                accept_scripted_planned_request(&listener, "queued message request").await;
            if MatchedScriptedResponse::last_message_role("tool", String::new()).matches(&request) {
                write_scripted_sse(&mut socket, &scripted_text_body("parent admitted them")).await;
            } else if held.len() < 4 {
                held.push(socket);
            } else {
                let _ = requests.send(request);
                write_scripted_sse(&mut socket, &scripted_text_body("child done")).await;
            }
        }
    });
    (format!("http://{address}/v1"), task, received)
}

/// Starts a parent that delegates five background children, and returns
/// it, once four run and the fifth waits in the delegation queue, with the
/// fifth child's session.
async fn parent_with_a_queued_child(
    fixture: &Fixture,
    selection: cookie_agent_protocol::RunSelection,
) -> (SessionId, SessionId) {
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Base,
        Arc::new(TestDelegateProvider {
            engine: fixture.engine.clone(),
        }),
    );
    let parent = fixture
        .engine
        .create_session(selection.clone())
        .expect("parent session")
        .session_id;
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: parent,
                client_run_id: ClientRunId::new("queued-message-parent").expect("run ID"),
                selection,
                content: "launch five background children".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("accepted parent run");
    let projection = await_projection(&fixture.engine, parent, "the parent's turn", |projection| {
        projection.status == SessionStatus::Completed
    })
    .await;
    let events = projection.log.events();
    let started = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::DelegationProgressed {
                invocation_id,
                stage:
                    cookie_agent_protocol::Open::Known(
                        cookie_agent_protocol::DelegationStage::Started { child_session_id },
                    ),
            } => Some((*invocation_id, *child_session_id)),
            _ => None,
        })
        .collect::<std::collections::HashMap<_, _>>();
    let queued = events
        .iter()
        .filter(|event| is_queued(&event.payload))
        .find_map(|event| match &event.payload {
            EventPayload::DelegationProgressed { invocation_id, .. } => {
                started.get(invocation_id).copied()
            }
            _ => None,
        })
        .expect("a queued child");
    with_watchdog("four children running", async {
        while fixture
            .engine
            .children(parent)
            .expect("children")
            .iter()
            .filter(|child| child.status == SessionStatus::Running)
            .count()
            < 4
        {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await;
    (parent, queued)
}

fn message_to(parent: SessionId, child: SessionId, body: &str) -> crate::AgentMessageInvocation {
    crate::AgentMessageInvocation {
        sender_session_id: parent,
        sender_run_id: cookie_agent_protocol::RunId::new_v7(),
        sender_tool_call_id: cookie_agent_protocol::ToolCallId::new_v7(),
        recipient_session_id: child,
        body: body.into(),
        mode: cookie_agent_protocol::ProducerDeliveryMode::Steer,
    }
}

fn runs_started(fixture: &Fixture, session: SessionId) -> Vec<cookie_agent_protocol::RunId> {
    fixture
        .engine
        .inner
        .store
        .get(session)
        .expect("session")
        .log
        .events()
        .iter()
        .filter(|event| matches!(event.payload, EventPayload::RunStarted { .. }))
        .filter_map(|event| event.run_id)
        .collect()
}

/// A message to a subagent whose delegation waits in the queue starts no
/// run: the sender learns the subagent has not started, and the run that
/// starts with its brief once a slot frees reads the message too, with no
/// run of its own.
#[tokio::test]
async fn a_message_to_a_queued_subagent_waits_for_its_brief() {
    let (endpoint, server, mut requests) = queued_message_server().await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let (parent, queued) = parent_with_a_queued_child(&fixture, selection).await;

    let handle = fixture
        .engine
        .send_agent_message(message_to(parent, queued, "a note for the queued child"))
        .await
        .expect("sent");
    assert_eq!(
        handle.recipient_state,
        crate::AgentRecipientState::NotStarted
    );
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(
        runs_started(&fixture, queued).is_empty(),
        "the message started a run"
    );

    let running = fixture
        .engine
        .children(parent)
        .expect("children")
        .into_iter()
        .find(|child| child.status == SessionStatus::Running)
        .expect("a running child")
        .session_id;
    fixture
        .engine
        .stop_subagent(parent, running, Some("free one slot".into()))
        .await
        .expect("stop a running child");

    let request = with_watchdog("the queued child's request", requests.recv())
        .await
        .expect("a request");
    let request = String::from_utf8_lossy(&request);
    assert!(request.contains("the brief of child"), "{request}");
    assert!(request.contains("a note for the queued child"), "{request}");
    await_projection(
        &fixture.engine,
        queued,
        "the queued child's turn",
        |child| child.status == SessionStatus::Completed,
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let runs = runs_started(&fixture, queued);
    assert_eq!(runs.len(), 1, "one run, the brief's");
    let events = fixture
        .engine
        .inner
        .store
        .get(queued)
        .expect("child")
        .log
        .events();
    assert!(events.iter().any(|event| event.run_id == Some(runs[0])
        && matches!(&event.payload, EventPayload::UserInputSubmitted { .. })));
    assert!(events.iter().any(|event| event.run_id == Some(runs[0])
        && matches!(
            &event.payload,
            EventPayload::ProducerMessagesClaimed { message_ids }
                if message_ids.contains(&handle.message_id)
        )));
    server.abort();
    fixture.engine.shutdown().await;
}

/// A queued subagent stopped before it started no longer waits for a
/// brief: a message sent to it meanwhile wakes it as it would any subagent
/// whose turn ended.
#[tokio::test]
async fn a_message_to_a_queued_subagent_stopped_before_it_started_wakes_it() {
    let (endpoint, server, mut requests) = queued_message_server().await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let (parent, queued) = parent_with_a_queued_child(&fixture, selection).await;

    let handle = fixture
        .engine
        .send_agent_message(message_to(parent, queued, "a note for the queued child"))
        .await
        .expect("sent");
    assert_eq!(
        handle.recipient_state,
        crate::AgentRecipientState::NotStarted
    );
    fixture
        .engine
        .stop_subagent(parent, queued, Some("not needed".into()))
        .await
        .expect("stop the queued child");

    let request = with_watchdog("the stopped child's request", requests.recv())
        .await
        .expect("a request");
    let request = String::from_utf8_lossy(&request);
    assert!(request.contains("a note for the queued child"), "{request}");
    assert!(!request.contains("the brief of child"), "{request}");
    server.abort();
    fixture.engine.shutdown().await;
}

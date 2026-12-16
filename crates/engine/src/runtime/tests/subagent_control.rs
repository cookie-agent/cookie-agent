use std::sync::Arc;

use cookie_agent_protocol::{ClientRunId, ProducerDeliveryMode, RunStartParams, SessionStatus};

use crate::{AgentMessageInvocation, Engine, EngineOptions};

use super::support::*;

#[tokio::test]
async fn running_subagent_result_is_empty_waits_and_stop_background_stops_its_turn() {
    let (endpoint, server) = scripted_cancellable_delegation_server().await;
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
        .expect("cancellable parent");
    let mut changes = fixture.engine.subscribe_session_changes();
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: parent.session_id,
                client_run_id: ClientRunId::new("cancellable-delegation").expect("run ID"),
                selection,
                content: "start a cancellable child".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("accepted cancellable parent run");

    let child_session_id = await_child(
        &fixture.engine,
        parent.session_id,
        "running child",
        |child| child.status == SessionStatus::Running,
    )
    .await
    .session_id;
    let immediate = fixture
        .engine
        .get_subagent_result(
            parent.session_id,
            child_session_id,
            false,
            page_window(1, 20),
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .expect("running result");
    assert_eq!(
        immediate.output,
        "<status>running</status>\n<content>\n</content>"
    );

    let wait_engine = fixture.engine.clone();
    let waiter = tokio::spawn(async move {
        wait_engine
            .get_subagent_result(
                parent.session_id,
                child_session_id,
                true,
                page_window(1, 20),
                tokio_util::sync::CancellationToken::new(),
            )
            .await
    });
    // The running turn lists among the parent's background calls under the
    // child's handle, and stop_background stops it by that handle.
    let handle = fixture
        .engine
        .session_short_id(child_session_id)
        .expect("child handle");
    let calls = fixture.engine.background_calls(parent.session_id);
    assert!(
        calls
            .iter()
            .any(|call| call.job == handle && call.tool == "delegate_subagent"),
        "{calls:?}"
    );
    let listed = fixture.engine.list_background_text(parent.session_id);
    assert!(listed.lines().any(|line| line.contains(&handle)
        && line.contains("delegate_subagent")
        && line.contains("turn running")));
    assert!(
        !fixture
            .engine
            .list_background_text(child_session_id)
            .contains(&handle)
    );
    // The parent waits on that turn; the child, on nothing of its own.
    await_upserted(
        &mut changes,
        parent.session_id,
        "the parent waits on its subagent",
        |meta| {
            meta.waiting_on
                .contains(&cookie_agent_protocol::WaitingOn::Subagent)
        },
    )
    .await;
    assert!(
        fixture
            .engine
            .get_session(child_session_id)
            .expect("child")
            .waiting_on
            .is_empty()
    );
    // The model names a subagent as `subagent`: as a `job`, it is refused
    // with the call that stops it.
    let error = fixture
        .engine
        .stop_background_call(
            parent.session_id,
            &handle,
            cookie_agent_protocol::BackgroundActor::Model,
        )
        .await
        .expect_err("a subagent is not a job");
    assert!(
        error
            .to_string()
            .contains(&format!("stop_background(subagent=\"{handle}\")")),
        "{error}"
    );
    fixture
        .engine
        .stop_subagent_turn(
            parent.session_id,
            &handle,
            cookie_agent_protocol::BackgroundActor::Model,
        )
        .await
        .expect("stop the subagent's turn");
    let waited = waiter
        .await
        .expect("result waiter task")
        .expect("waited result");
    // A stopped turn reports the word a stopped background call does.
    assert!(waited.output.starts_with("<status>stopped</status>"));
    // It says who stopped it, outside the paged text.
    let (head, _) = waited.output.split_once("<content>").expect("content");
    assert!(head.contains("<reason>stopped by its parent"), "{head}");
    assert!(
        fixture
            .engine
            .background_calls(parent.session_id)
            .iter()
            .all(|call| call.job != handle)
    );
    await_upserted(
        &mut changes,
        parent.session_id,
        "the parent's subagent reported",
        |meta| {
            !meta
                .waiting_on
                .contains(&cookie_agent_protocol::WaitingOn::Subagent)
        },
    )
    .await;
    // Its report names the stop and why, and is no result.
    let report = fixture
        .engine
        .inner
        .store
        .get(parent.session_id)
        .expect("parent")
        .log
        .events()
        .iter()
        .find_map(|event| match &event.payload {
            cookie_agent_protocol::EventPayload::ProducerMessageAccepted { body, .. }
                if body.as_plain_text().starts_with("<subagent_report ") =>
            {
                Some(body.as_plain_text().into_owned())
            }
            _ => None,
        })
        .expect("the stopped turn's report");
    assert!(report.contains("status=\"stopped\""), "{report}");
    assert!(report.contains("stopped by its parent"), "{report}");
    assert!(!report.contains("(no output)"), "{report}");
    // An idle child has no turn to stop.
    let error = fixture
        .engine
        .stop_background(
            parent.session_id,
            &handle,
            cookie_agent_protocol::BackgroundActor::User,
        )
        .await
        .expect_err("idle child");
    assert!(error.to_string().contains("has no turn running"), "{error}");
    server.abort();
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn running_subagent_results_are_scoped_to_the_callers_tree() {
    let (endpoint, reached, release, server) = scripted_running_steer_server().await;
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
        .expect("steer parent");
    let foreign = fixture
        .engine
        .create_session(selection.clone())
        .expect("foreign parent");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: parent.session_id,
                client_run_id: ClientRunId::new("running-subagent-steer").expect("run ID"),
                selection,
                content: "start a child to steer".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("accepted steer parent run");
    with_watchdog("reached fixture completion", reached)
        .await
        .expect("child request reached server");

    let child_session_id = await_child(
        &fixture.engine,
        parent.session_id,
        "running steer child",
        |child| child.status == SessionStatus::Running,
    )
    .await
    .session_id;
    let foreign_result_error = fixture
        .engine
        .get_subagent_result(
            foreign.session_id,
            child_session_id,
            false,
            page_window(1, 2000),
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .expect_err("foreign parent cannot read child result");
    let foreign_result_message = foreign_result_error.to_string();
    assert!(
        foreign_result_message.contains("unknown subagent reference"),
        "foreign reference must self-repair: {foreign_result_message}"
    );
    assert!(foreign_result_message.contains(&child_session_id.to_string()));
    // The child's *handle* is likewise scoped to its own tree: a foreign caller
    // that lists no children of its own must not resolve it.
    let child_handle = fixture
        .engine
        .get_session(child_session_id)
        .expect("child session")
        .short_id
        .expect("generated child handle");
    let foreign_handle_error = fixture
        .engine
        .get_subagent_result(
            foreign.session_id,
            child_handle.clone(),
            false,
            page_window(1, 2000),
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .expect_err("foreign parent cannot resolve another tree's handle");
    let foreign_handle_message = foreign_handle_error.to_string();
    assert!(foreign_handle_message.contains("unknown subagent reference"));
    assert!(foreign_handle_message.contains(&child_handle));
    release.send(()).expect("release child response");

    await_child(
        &fixture.engine,
        parent.session_id,
        "child completion",
        |child| child.status == SessionStatus::Completed,
    )
    .await;
    // The script also serves a steered follow-up turn that never comes.
    server.abort();
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn finished_subagent_woken_by_send_message_reports_running_then_new_turn_text() {
    let (endpoint, server) = scripted_finished_wake_server().await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Base,
        Arc::new(TestDelegateProvider {
            engine: fixture.engine.clone(),
        }),
    );
    let (wake_reached, wake_release) = fixture.engine.install_producer_wake_hook();
    let parent = fixture
        .engine
        .create_session(selection.clone())
        .expect("finished wake parent");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: parent.session_id,
                client_run_id: ClientRunId::new("finished-wake").expect("run ID"),
                selection,
                content: "start a child that finishes".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("accepted finished wake parent run");

    let child_session_id = await_child(
        &fixture.engine,
        parent.session_id,
        "finished wake child",
        |child| child.status == SessionStatus::Completed,
    )
    .await
    .session_id;

    let first = fixture
        .engine
        .get_subagent_result(
            parent.session_id,
            child_session_id,
            false,
            page_window(1, 2000),
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .expect("first completed result");
    assert!(first.output.starts_with("<status>completed</status>"));
    assert!(first.output.contains("child turn one"));

    fixture
        .engine
        .send_agent_message(AgentMessageInvocation {
            sender_session_id: parent.session_id,
            sender_run_id: cookie_agent_protocol::RunId::new_v7(),
            sender_tool_call_id: cookie_agent_protocol::ToolCallId::new_v7(),
            recipient_session_id: child_session_id,
            body: "next task".into(),
            mode: ProducerDeliveryMode::Steer,
        })
        .await
        .expect("wake send");

    // The wake is paused before its `RunStarted`, so the projection is still
    // terminal. Liveness must nevertheless report running, not turn-one text.
    with_watchdog("wake_reached fixture completion", wake_reached)
        .await
        .expect("producer wake paused");
    let immediate = fixture
        .engine
        .get_subagent_result(
            parent.session_id,
            child_session_id,
            false,
            page_window(1, 2000),
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .expect("running result after wake accepted");
    assert_eq!(
        immediate.output,
        "<status>running</status>\n<content>\n</content>"
    );
    assert!(!immediate.output.contains("child turn one"));

    let wait_engine = fixture.engine.clone();
    let mut waiter = tokio::spawn(async move {
        wait_engine
            .get_subagent_result(
                parent.session_id,
                child_session_id,
                true,
                page_window(1, 2000),
                tokio_util::sync::CancellationToken::new(),
            )
            .await
    });
    let premature = tokio::time::timeout(std::time::Duration::from_millis(150), &mut waiter).await;
    assert!(
        premature.is_err(),
        "wait=true must block until the steered turn ends, not return turn-one text"
    );

    wake_release.notify_one();

    let waited = waiter
        .await
        .expect("woken result waiter")
        .expect("woken result");
    assert!(waited.output.starts_with("<status>completed</status>"));
    assert!(waited.output.contains("child turn two"));
    assert!(!waited.output.contains("child turn one"));

    let requests = with_watchdog("server fixture completion", server)
        .await
        .expect("finished wake server");
    assert_eq!(requests.len(), 4);
    assert!(requests[3].contains("next task"));
    // The first turn was the foreground call's result; the woken turn
    // reports to the parent.
    let reports = |projection: &crate::session::SessionProjection| {
        projection
            .log
            .events()
            .iter()
            .filter_map(|event| match &event.payload {
                cookie_agent_protocol::EventPayload::ProducerMessageAccepted {
                    producer_owner: cookie_agent_protocol::ProducerOwner::Subagent { session_id },
                    body,
                    ..
                } if *session_id == child_session_id => Some(body.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let parent = await_projection(
        &fixture.engine,
        parent.session_id,
        "the woken turn reports",
        |projection| !reports(projection).is_empty(),
    )
    .await;
    let reports = reports(&parent);
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert!(reports[0].as_plain_text().starts_with("<subagent_report "));
    assert!(reports[0].as_plain_text().contains("child turn two"));
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn resume_settles_recovered_background_delegations_before_returning() {
    let (endpoint, reached, release, server) = scripted_running_steer_server().await;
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
        .expect("recovery settle parent");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: parent.session_id,
                client_run_id: ClientRunId::new("recovery-settle").expect("run ID"),
                selection,
                content: "start a background child".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("accepted recovery settle parent run");
    with_watchdog("reached fixture completion", reached)
        .await
        .expect("child request reached server");
    let child_session_id = await_child(
        &fixture.engine,
        parent.session_id,
        "recovery settle child",
        |child| child.status == SessionStatus::Running,
    )
    .await
    .session_id;
    // The parent run must be durably terminal before the snapshot: a parent run
    // that is still running is repaired as interrupted on adoption, which marks
    // its delegations finished without any recovery at all. The leak this test
    // guards lives in the other case, where the durable facts alone say nothing
    // about a child whose run died with the daemon.
    await_projection(
        &fixture.engine,
        parent.session_id,
        "recovery settle parent run completion",
        |session| {
            session
                .runs
                .values()
                .all(|run| run.status == SessionStatus::Completed)
        },
    )
    .await;
    assert_eq!(
        fixture
            .engine
            .running_background_delegations_for_test(parent.session_id),
        1,
        "the background child holds a slot before the restart"
    );

    let snapshot = private_tempdir();
    let cwd = fixture._directory.path().to_owned();
    let config = fixture.config.clone();
    let manager = Arc::clone(&fixture.manager);
    copy_test_tree(
        &fixture._directory.path().join("data"),
        &snapshot.path().join("data"),
    );
    fixture.engine.shutdown().await;
    release.send(()).expect("release stopped child socket");
    drop(fixture.engine);

    let reopened = Engine::open(EngineOptions {
        data_dir: snapshot.path().join("data"),
        runtimes: cookie_agent_runtime_api::RuntimeOptions::new(&cwd),
        cwd,
        config,
        model_manager: manager,
    })
    .expect("reopen background delegate snapshot");
    reopened
        .resume(parent.session_id)
        .await
        .expect("adopt parent for recovery");
    assert_eq!(
        reopened.running_background_delegations_for_test(parent.session_id),
        0,
        "resume returns only after the delegation recovery it scheduled settled"
    );
    let child = reopened
        .inner
        .store
        .get(child_session_id)
        .expect("recovered child projection");
    assert!(
        child
            .runs
            .values()
            .all(|run| run.status == SessionStatus::Interrupted),
        "the abandoned child run is terminalized by the recovery: {:?}",
        child
            .runs
            .values()
            .map(|run| run.status)
            .collect::<Vec<_>>()
    );
    reopened.shutdown().await;
    // The fixture scripts a steer that this scenario never sends, so its task
    // is abandoned rather than joined.
    server.abort();
}

#[tokio::test]
async fn recovery_settles_without_waiting_for_a_recovered_subagent_that_runs_on() {
    let (endpoint, reached, release, server) = scripted_running_steer_server().await;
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
        .expect("running recovery parent");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: parent.session_id,
                client_run_id: ClientRunId::new("recovery-runs-on").expect("run ID"),
                selection,
                content: "start a background child".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("accepted running recovery parent run");
    with_watchdog("reached fixture completion", reached)
        .await
        .expect("child request reached server");
    let child_session_id = await_child(
        &fixture.engine,
        parent.session_id,
        "running recovery child",
        |child| child.status == SessionStatus::Running,
    )
    .await
    .session_id;
    await_projection(
        &fixture.engine,
        parent.session_id,
        "running recovery parent run completion",
        |session| {
            session
                .runs
                .values()
                .all(|run| run.status == SessionStatus::Completed)
        },
    )
    .await;

    // Recovery finds the child's record running and unmonitored, as an
    // adoption after a restart does, but its run is live here: the server
    // holds the child's model request for as long as the test lasts.
    fixture
        .engine
        .inner
        .delegation
        .by_session
        .lock()
        .expect("delegation registry")
        .get_mut(&child_session_id)
        .expect("child record")
        .monitor_started = false;
    fixture
        .engine
        .rebuild_delegation_registry_for_test(parent.session_id)
        .expect("schedule recovery");
    let started = std::time::Instant::now();
    assert!(
        fixture
            .engine
            .await_delegation_recovery(parent.session_id, std::time::Duration::from_secs(5))
            .await,
        "recovery settles while the recovered child still runs"
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "settling took {:?}",
        started.elapsed()
    );
    assert_eq!(
        fixture
            .engine
            .running_background_delegations_for_test(parent.session_id),
        1,
        "the running child keeps its slot"
    );
    assert_eq!(
        fixture
            .engine
            .inner
            .store
            .get(child_session_id)
            .expect("child projection")
            .status,
        SessionStatus::Running
    );
    fixture.engine.shutdown().await;
    drop(release);
    server.abort();
}

#[tokio::test]
async fn the_user_moves_a_foreground_delegation_to_the_background() {
    let (endpoint, responses, server) = scripted_channel_server(3).await;
    responses
        .send(MatchedScriptedResponse::last_message_role(
            "user",
            scripted_tool_body(
                "detach-delegate",
                "delegate_subagent",
                serde_json::json!({
                    "agent": "worker",
                    "description": "Detached child",
                    "prompt": "slow child work"
                }),
            ),
        ))
        .expect("parent delegation response");
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    fixture.engine.register_base_layer().expect("base layer");
    let parent = fixture
        .engine
        .create_session(selection.clone())
        .expect("parent");
    let run = fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: parent.session_id,
                client_run_id: ClientRunId::new("detach-delegate").expect("run ID"),
                selection,
                content: "delegate and wait".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("parent run")
        .run_id;
    let child = await_child(
        &fixture.engine,
        parent.session_id,
        "running child",
        |child| child.status == SessionStatus::Running,
    )
    .await
    .session_id;
    let handle = fixture
        .engine
        .session_short_id(child)
        .expect("child handle");
    // A foreground delegation the call still waits for is not a background
    // call.
    assert!(
        fixture
            .engine
            .background_calls(parent.session_id)
            .is_empty()
    );
    let call = fixture
        .engine
        .inner
        .store
        .get(parent.session_id)
        .expect("parent projection")
        .log
        .events()
        .iter()
        .find_map(|event| match &event.payload {
            cookie_agent_protocol::EventPayload::ToolCallLinked { tool_call_id, .. } => {
                Some(*tool_call_id)
            }
            _ => None,
        })
        .expect("linked call");
    responses
        .send(MatchedScriptedResponse::last_message_role(
            "tool",
            scripted_text_body("parent carries on"),
        ))
        .expect("parent follow-up response");
    assert!(fixture.engine.request_detach(run, call));
    let projection = await_projection(
        &fixture.engine,
        parent.session_id,
        "the call ends with its immediate result",
        |projection| {
            projection
                .runs
                .get(&run)
                .is_some_and(|run| run.pending_calls.is_empty())
        },
    )
    .await;
    let immediate = projection
        .log
        .events()
        .iter()
        .find_map(|event| match &event.payload {
            cookie_agent_protocol::EventPayload::ToolCallTerminated { termination }
                if termination.tool_call_id == call =>
            {
                termination
                    .result
                    .as_ref()
                    .map(|result| result.output.clone())
            }
            _ => None,
        })
        .expect("immediate result");
    assert!(
        immediate.starts_with("User manually moved this call to the background;"),
        "{immediate}"
    );
    assert!(
        immediate.contains(&format!("[subagent session {handle}]")),
        "{immediate}"
    );
    let calls = fixture.engine.background_calls(parent.session_id);
    assert!(
        calls
            .iter()
            .any(|listed| listed.job == handle && listed.tool_call_id == call),
        "{calls:?}"
    );

    // The child's first turn reports like any other.
    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "slow child work",
            scripted_text_body("child finished"),
        ))
        .expect("child response");
    let reports = |projection: &crate::session::SessionProjection| {
        projection
            .log
            .events()
            .iter()
            .filter_map(|event| match &event.payload {
                cookie_agent_protocol::EventPayload::ProducerMessageAccepted {
                    producer_owner: cookie_agent_protocol::ProducerOwner::Subagent { session_id },
                    body,
                    ..
                } if *session_id == child => Some(body.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let projection = await_projection(
        &fixture.engine,
        parent.session_id,
        "the first turn reports",
        |projection| !reports(projection).is_empty(),
    )
    .await;
    let reports = reports(&projection);
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert!(
        reports[0].as_plain_text().contains("child finished"),
        "{reports:?}"
    );
    server.abort();
    fixture.engine.shutdown().await;
}

async fn accept_scripted(listener: &tokio::net::TcpListener) -> (tokio::net::TcpStream, String) {
    let (mut socket, _) = listener.accept().await.expect("scripted request");
    let request = read_scripted_http_request(&mut socket).await;
    (socket, String::from_utf8(request).expect("UTF-8 request"))
}

/// A foreground child that answers once, then, woken by a message, says
/// something, calls a tool, and fails on its next request.
async fn scripted_failed_wake_server() -> (String, tokio::task::JoinHandle<Vec<String>>) {
    use tokio::io::AsyncWriteExt as _;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("failed wake listener");
    let address = listener.local_addr().expect("listener address");
    let task = tokio::spawn(async move {
        let mut requests = Vec::new();
        let next = || accept_scripted(&listener);
        let (mut parent, request) = next().await;
        requests.push(request);
        write_scripted_sse(
            &mut parent,
            &scripted_tool_body(
                "failed-wake-delegate",
                "delegate_subagent",
                serde_json::json!({
                    "agent":"worker",
                    "description":"Failing child",
                    "prompt":"child turn one work",
                    "background":false
                }),
            ),
        )
        .await;
        let (mut child_one, request) = next().await;
        requests.push(request);
        write_scripted_sse(&mut child_one, &scripted_text_body("child turn one answer")).await;
        let (mut parent_two, request) = next().await;
        requests.push(request);
        write_scripted_sse(
            &mut parent_two,
            &scripted_text_body("parent first run done"),
        )
        .await;

        // The woken turn says where it is, calls a tool, then fails.
        let (mut child_two, request) = next().await;
        requests.push(request);
        let call = serde_json::json!({
            "index":0,
            "id":"failed-wake-call",
            "type":"function",
            "function":{"name":"no_such_tool","arguments":"{}"}
        });
        let body = format!(
            "data: {}\n\ndata: {}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\n",
            serde_json::json!({"choices":[{"delta":{"content":"working on step two"},"finish_reason":null}]}),
            serde_json::json!({"choices":[{"delta":{"tool_calls":[call]},"finish_reason":null}]}),
        );
        write_scripted_sse(&mut child_two, &body).await;
        let (mut child_three, request) = next().await;
        requests.push(request);
        let error = serde_json::json!({"error":{
            "message":"the scripted provider refused this request",
            "type":"invalid_request_error"
        }})
        .to_string();
        let response = format!(
            "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{error}",
            error.len()
        );
        child_three
            .write_all(response.as_bytes())
            .await
            .expect("scripted error response");
        // The report wakes the parent.
        let (mut parent_three, request) = next().await;
        requests.push(request);
        write_scripted_sse(&mut parent_three, &scripted_text_body("parent saw it fail")).await;
        requests
    });
    (format!("http://{address}/v1"), task)
}

#[tokio::test]
async fn a_failed_turn_reports_its_error_and_last_message_not_an_older_answer() {
    let (endpoint, server) = scripted_failed_wake_server().await;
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
        .expect("failed wake parent");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: parent.session_id,
                client_run_id: ClientRunId::new("failed-wake").expect("run ID"),
                selection,
                content: "start a child that fails later".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("accepted failed wake parent run");
    let child_session_id = await_child(
        &fixture.engine,
        parent.session_id,
        "first turn completes",
        |child| child.status == SessionStatus::Completed,
    )
    .await
    .session_id;
    await_projection(
        &fixture.engine,
        parent.session_id,
        "the parent's first run ends",
        |projection| projection.status == SessionStatus::Completed,
    )
    .await;
    fixture
        .engine
        .send_agent_message(AgentMessageInvocation {
            sender_session_id: parent.session_id,
            sender_run_id: cookie_agent_protocol::RunId::new_v7(),
            sender_tool_call_id: cookie_agent_protocol::ToolCallId::new_v7(),
            recipient_session_id: child_session_id,
            body: "next task".into(),
            mode: ProducerDeliveryMode::Steer,
        })
        .await
        .expect("wake send");
    let failed = fixture
        .engine
        .get_subagent_result(
            parent.session_id,
            child_session_id,
            true,
            page_window(1, 2000),
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .expect("failed result");
    // The status, why, outside the paged text, and the failed turn's last
    // message, never the first turn's answer.
    assert!(
        failed
            .output
            .starts_with("<status>failed</status>\n<reason>"),
        "{}",
        failed.output
    );
    let (head, content) = failed.output.split_once("<content>").expect("content");
    assert!(
        head.contains("the scripted provider refused this request"),
        "{head}"
    );
    assert!(content.contains("working on step two"), "{content}");
    assert!(!failed.output.contains("child turn one answer"));

    let reports = |projection: &crate::session::SessionProjection| {
        projection
            .log
            .events()
            .iter()
            .filter_map(|event| match &event.payload {
                cookie_agent_protocol::EventPayload::ProducerMessageAccepted {
                    producer_owner: cookie_agent_protocol::ProducerOwner::Subagent { session_id },
                    body,
                    ..
                } if *session_id == child_session_id => Some(body.as_plain_text().into_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let parent_projection = await_projection(
        &fixture.engine,
        parent.session_id,
        "the failed turn reports",
        |projection| !reports(projection).is_empty(),
    )
    .await;
    let reports = reports(&parent_projection);
    assert_eq!(reports.len(), 1, "{reports:?}");
    let report = &reports[0];
    assert!(report.starts_with("<subagent_report "), "{report}");
    assert!(report.contains("status=\"failed\""), "{report}");
    assert!(
        report.contains("the scripted provider refused this request"),
        "{report}"
    );
    assert!(report.contains("working on step two"), "{report}");
    assert!(!report.contains("child turn one answer"), "{report}");
    assert!(!report.contains("(no output)"), "{report}");

    let requests = with_watchdog("server fixture completion", server)
        .await
        .expect("failed wake server");
    assert_eq!(requests.len(), 6);
    fixture.engine.shutdown().await;
}

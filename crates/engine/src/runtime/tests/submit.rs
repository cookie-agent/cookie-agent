use std::{sync::Arc, time::Duration};

use cookie_agent_protocol::{
    ApprovalStatus, ClientRunId, EventOrigin, EventPayload, InputDelivery, PermissionMode,
    QueuedInputs, SessionStatus, SessionSubmitInputParams, SessionSubmitInputResult,
};

use super::support::*;

fn text_response(text: &str) -> String {
    format!(
        "data: {}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n",
        serde_json::json!({"choices":[{"delta":{"content":text},"finish_reason":null}]})
    )
}

fn origin(value: &str) -> EventOrigin {
    EventOrigin::new(value).unwrap()
}

fn submit(
    session_id: cookie_agent_protocol::SessionId,
    input: &str,
    delivery: InputDelivery,
    client_run_id: &str,
) -> SessionSubmitInputParams {
    SessionSubmitInputParams {
        session: session_id,
        content: input.into(),
        mode: delivery,
        selection: None,
        client_run_id: ClientRunId::new(client_run_id).unwrap(),
        reset_fallback: false,
    }
}

#[tokio::test]
async fn a_steer_whose_run_ends_on_its_way_starts_a_run() {
    let (endpoint, _captured, reached, release) = scripted_server_with_delayed_response(
        vec![text_response("first done"), text_response("late done")],
        0,
    )
    .await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let session = fixture.engine.create_session(selection).unwrap();
    let started = fixture
        .engine
        .submit_input(
            submit(session.session_id, "first", InputDelivery::Steer, "first"),
            origin("client:tui-a"),
        )
        .await
        .expect("start");
    let SessionSubmitInputResult::Started { run_id: first } = started else {
        panic!("an idle session starts a run: {started:?}");
    };
    tokio::time::timeout(Duration::from_secs(5), reached)
        .await
        .expect("first model request")
        .expect("reached");

    // The steer reads the session while its run still goes...
    let (before_steer, go_on) = fixture.engine.install_submit_before_steer_hook_for_test();
    let engine = fixture.engine.clone();
    let session_id = session.session_id;
    let late = tokio::spawn(async move {
        engine
            .submit_input(
                submit(session_id, "late", InputDelivery::Steer, "late"),
                origin("client:guest-a"),
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), before_steer)
        .await
        .expect("the steer read the session")
        .expect("reached");
    // ...and reaches it only after the run is gone.
    release.notify_one();
    await_projection(
        &fixture.engine,
        session.session_id,
        "first run completed",
        |projection| projection.status == SessionStatus::Completed,
    )
    .await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while fixture.engine.session_of_active_run(first).is_some() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the run left the active runs");
    go_on.notify_one();

    let answer = late.await.unwrap().expect("the input is no failure");
    let SessionSubmitInputResult::Started { run_id: second } = answer else {
        panic!("the ended run's steer starts a run: {answer:?}");
    };
    assert_ne!(first, second);
    let projection = await_projection(
        &fixture.engine,
        session.session_id,
        "the late run completed",
        |projection| projection.status == SessionStatus::Completed && projection.runs.len() == 2,
    )
    .await;
    assert!(projection.log.events().iter().any(|event| {
        event.run_id == Some(second)
            && event.origin == Some(origin("client:guest-a"))
            && matches!(&event.payload, EventPayload::UserInputSubmitted { content, .. }
                if content.as_plain_text() == "late")
    }));
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn a_queued_input_starts_the_next_run_as_its_author_once_the_run_completes() {
    let (endpoint, _captured, reached, release) = scripted_server_with_delayed_response(
        vec![text_response("first done"), text_response("queued done")],
        0,
    )
    .await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let session = fixture.engine.create_session(selection).unwrap();

    // Idle: either delivery starts a run, using the session's selection.
    let started = fixture
        .engine
        .submit_input(
            submit(session.session_id, "first", InputDelivery::Queue, "first"),
            origin("client:tui-a"),
        )
        .await
        .expect("start");
    assert!(matches!(started, SessionSubmitInputResult::Started { .. }));
    tokio::time::timeout(Duration::from_secs(5), reached)
        .await
        .expect("first model request")
        .expect("reached");

    let queued = fixture
        .engine
        .submit_input(
            submit(
                session.session_id,
                "after you",
                InputDelivery::Queue,
                "later",
            ),
            origin("client:tui-b"),
        )
        .await
        .expect("queue");
    let SessionSubmitInputResult::Queued { queued_seq } = queued else {
        panic!("a running session queues: {queued:?}");
    };
    // A retried submission resolves to the same entry.
    assert_eq!(
        fixture
            .engine
            .submit_input(
                submit(
                    session.session_id,
                    "after you",
                    InputDelivery::Queue,
                    "later"
                ),
                origin("client:tui-b"),
            )
            .await
            .expect("retry"),
        SessionSubmitInputResult::Queued { queued_seq }
    );
    let projection = fixture.engine.inner.store.get(session.session_id).unwrap();
    let queue = QueuedInputs::from_events(&projection.log.event_snapshot());
    assert_eq!(
        queue
            .head()
            .map(|entry| entry.content.as_plain_text().into_owned()),
        Some("after you".to_owned())
    );

    release.notify_one();
    let projection = await_projection(
        &fixture.engine,
        session.session_id,
        "queued run completed",
        |projection| projection.status == SessionStatus::Completed && projection.runs.len() == 2,
    )
    .await;
    let events = projection.log.events();
    assert!(QueuedInputs::from_events(&events).is_empty());
    let queued_run = projection
        .runs
        .values()
        .find(|run| run.client_run_id.as_str() == "later")
        .expect("the queued input started its own run");
    let submitted = events
        .iter()
        .find(|event| {
            event.run_id == Some(queued_run.id)
                && matches!(event.payload, EventPayload::UserInputSubmitted { .. })
        })
        .expect("queued input submitted");
    assert_eq!(submitted.origin, Some(origin("client:tui-b")));
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn an_input_sent_as_a_run_ends_goes_behind_the_ones_already_queued() {
    let (endpoint, _captured, _reached, release) = scripted_server_with_delayed_response(
        vec![text_response("earlier done"), text_response("late done")],
        0,
    )
    .await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    // The moment between a run's end and its queue's next start: the
    // session is idle and an input still waits.
    fixture
        .engine
        .append(
            session.session_id,
            None,
            origin("client:tui-a"),
            EventPayload::UserInputQueued {
                content: "earlier".into(),
                selection,
                client_run_id: ClientRunId::new("earlier").unwrap(),
            },
        )
        .await
        .unwrap();

    let answer = fixture
        .engine
        .submit_input(
            submit(session.session_id, "late", InputDelivery::Queue, "late"),
            origin("client:tui-b"),
        )
        .await
        .expect("submit");
    assert!(
        matches!(answer, SessionSubmitInputResult::Queued { .. }),
        "the earlier input's run goes first: {answer:?}"
    );

    release.notify_one();
    let projection = await_projection(
        &fixture.engine,
        session.session_id,
        "both runs completed",
        |projection| projection.status == SessionStatus::Completed && projection.runs.len() == 2,
    )
    .await;
    let order = projection
        .log
        .events()
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::UserInputSubmitted { content, .. } => {
                Some(content.as_plain_text().into_owned())
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(order, ["earlier", "late"]);
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn cancelling_the_run_voids_the_queue_instead_of_starting_it() {
    let (endpoint, _captured, reached, _release) =
        scripted_server_with_delayed_response(vec![text_response("never")], 0).await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let session = fixture.engine.create_session(selection).unwrap();
    let SessionSubmitInputResult::Started { run_id } = fixture
        .engine
        .submit_input(
            submit(session.session_id, "first", InputDelivery::Steer, "first"),
            origin("client:tui-a"),
        )
        .await
        .expect("start")
    else {
        panic!("an idle session starts a run");
    };
    tokio::time::timeout(Duration::from_secs(5), reached)
        .await
        .expect("first model request")
        .expect("reached");
    assert!(matches!(
        fixture
            .engine
            .submit_input(
                submit(
                    session.session_id,
                    "then this",
                    InputDelivery::Queue,
                    "then"
                ),
                origin("client:tui-b"),
            )
            .await
            .expect("queue"),
        SessionSubmitInputResult::Queued { .. }
    ));
    fixture
        .engine
        .cancel_run(run_id, origin("client:tui-a"))
        .await
        .expect("cancel");
    let projection = await_projection(
        &fixture.engine,
        session.session_id,
        "cancelled run",
        |projection| projection.status == SessionStatus::Cancelled,
    )
    .await;
    // Give a mistaken drain the chance to start a run before checking.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let projection = fixture
        .engine
        .inner
        .store
        .get(projection.meta.session_id)
        .unwrap();
    assert_eq!(projection.runs.len(), 1);
    assert!(QueuedInputs::from_events(&projection.log.event_snapshot()).is_empty());
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn a_picked_model_is_the_session_selection_every_later_run_uses() {
    let (endpoint, _captured, _reached, _release) =
        scripted_server_with_delayed_response(vec![text_response("from the pick")], usize::MAX)
            .await;
    let (fixture, selection) =
        retry_fixture_with_endpoint(&endpoint, cookie_agent_config::ModelRetryConfig::default())
            .await;
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    let mut picked = selection.clone();
    picked.model.model = "custom.test/group/fallback".parse().unwrap();

    assert!(
        fixture
            .engine
            .select_model(session.session_id, picked.clone(), origin("client:tui-a"))
            .await
            .expect("pick")
    );
    // Picking what the session already has records nothing.
    assert!(
        !fixture
            .engine
            .select_model(session.session_id, picked.clone(), origin("client:tui-b"))
            .await
            .expect("same pick")
    );
    let mut missing = selection.clone();
    missing.model.model = "custom.test/group/missing".parse().unwrap();
    assert!(
        fixture
            .engine
            .select_model(session.session_id, missing, origin("client:tui-a"))
            .await
            .is_err()
    );
    assert_eq!(
        fixture
            .engine
            .session_model_selection(session.session_id)
            .unwrap(),
        picked
    );

    // Another client's message with no selection of its own runs on the pick.
    let SessionSubmitInputResult::Started { run_id } = fixture
        .engine
        .submit_input(
            submit(
                session.session_id,
                "hello",
                InputDelivery::Steer,
                "after-pick",
            ),
            origin("client:tui-b"),
        )
        .await
        .expect("submit")
    else {
        panic!("an idle session starts a run");
    };
    let projection = await_projection(
        &fixture.engine,
        session.session_id,
        "run on the picked model",
        |projection| projection.status == SessionStatus::Completed,
    )
    .await;
    let events = projection.log.events();
    let started = events
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::RunStarted { selection, .. } if event.run_id == Some(run_id) => {
                Some(selection.clone())
            }
            _ => None,
        })
        .expect("run started");
    assert_eq!(started.model, picked.model);
    // The pick is the session's setting, not a record of its log.
    assert!(
        !events
            .iter()
            .any(|event| matches!(event.payload, EventPayload::SessionModelSelected { .. }))
    );
    assert_eq!(
        projection
            .settings()
            .model
            .as_ref()
            .map(|model| &model.selection.model),
        Some(&picked.model)
    );
    fixture.engine.shutdown().await;
}

/// Any client can take back an input another client queued: the queue
/// loses it, the recall is recorded under the client that recalled it, and
/// the content comes back to that client.
#[tokio::test]
async fn any_client_recalls_another_clients_queued_input() {
    let (endpoint, _captured, reached, release) =
        scripted_server_with_delayed_response(vec![text_response("first done")], 0).await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let session = fixture.engine.create_session(selection).unwrap();
    fixture
        .engine
        .submit_input(
            submit(session.session_id, "first", InputDelivery::Queue, "first"),
            origin("client:tui-a"),
        )
        .await
        .expect("start");
    tokio::time::timeout(Duration::from_secs(5), reached)
        .await
        .expect("first model request")
        .expect("reached");
    let SessionSubmitInputResult::Queued { queued_seq } = fixture
        .engine
        .submit_input(
            submit(session.session_id, "later", InputDelivery::Queue, "later"),
            origin("client:web-b"),
        )
        .await
        .expect("queue")
    else {
        panic!("a running session queues");
    };

    assert_eq!(
        fixture
            .engine
            .recall_input(session.session_id, queued_seq, origin("client:tui-a"))
            .await
            .expect("recall"),
        cookie_agent_protocol::SessionRecallInputResult::Recalled {
            content: "later".into()
        }
    );
    let projection = fixture.engine.inner.store.get(session.session_id).unwrap();
    let events = projection.log.event_snapshot();
    assert!(QueuedInputs::from_events(&events).head().is_none());
    let recall = events
        .iter()
        .find(|event| matches!(event.payload, EventPayload::UserInputQueueRecalled { .. }))
        .expect("the recall");
    assert_eq!(recall.origin, Some(origin("client:tui-a")));
    release.notify_one();
}

#[tokio::test]
async fn model_pick_waits_for_the_run_with_a_pending_tool_approval() {
    let (endpoint, captured, _, _) = scripted_server_with_delayed_response(
        vec![
            scripted_tool_batch_body(&[("call-write", "write", serde_json::json!({}))]),
            text_response("tool round done"),
            text_response("first queued turn done"),
            text_response("second queued turn done"),
        ],
        usize::MAX,
    )
    .await;
    let (fixture, selection) = custom_fixture_with_endpoint_and_primary_agent(
        &endpoint,
        "---\ndescription: Model pick with a live approval\nmode: primary\nenabled: true\nmodels:\n  - { model: \"custom.test/group/model\", variant: base }\n  - { model: \"custom.test/group/fallback\", variant: base }\npermissions: { write: ask }\n---\nTest model selection boundaries.\n",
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
        .unwrap()
        .session_id;
    fixture
        .engine
        .set_permission_mode(session, PermissionMode::Ask, origin("client:test"))
        .await
        .unwrap();
    let SessionSubmitInputResult::Started { run_id } = fixture
        .engine
        .submit_input(
            submit(session, "write once", InputDelivery::Queue, "first"),
            origin("client:test"),
        )
        .await
        .unwrap()
    else {
        panic!("expected a new run");
    };
    let approval = wait_for_escalated_approval(&fixture.engine, session).await;
    assert!(matches!(
        fixture
            .engine
            .submit_input(
                submit(
                    session,
                    "queued before the pick",
                    InputDelivery::Queue,
                    "before-pick"
                ),
                origin("client:test"),
            )
            .await
            .unwrap(),
        SessionSubmitInputResult::Queued { .. }
    ));

    let mut picked = selection;
    picked.model.model = "custom.test/group/fallback".parse().unwrap();
    assert!(
        fixture
            .engine
            .select_model(session, picked, origin("client:other"))
            .await
            .unwrap()
    );
    assert!(matches!(
        fixture
            .engine
            .submit_input(
                submit(session, "after the approval", InputDelivery::Queue, "next"),
                origin("client:other")
            )
            .await
            .unwrap(),
        SessionSubmitInputResult::Queued { .. }
    ));
    assert_eq!(fixture.engine.session_of_active_run(run_id), Some(session));
    assert!(!executed.is_set());
    assert_eq!(
        approve_once(&fixture.engine, &approval, "approve-original-run")
            .await
            .approval
            .status,
        ApprovalStatus::Approved
    );

    let requests = with_watchdog("tool continuation and queued turn", captured)
        .await
        .unwrap();
    assert!(executed.is_set());
    let models = requests
        .iter()
        .map(|request| request_body(request)["model"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        models,
        [
            "group/model",
            "group/model",
            "group/model",
            "group/fallback"
        ],
        "the active round and the already-queued input use the original model"
    );
    assert!(
        request_body(&requests[1])["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["role"] == "tool" && message["tool_call_id"] == "call-write")
    );
    await_projection(
        &fixture.engine,
        session,
        "all three runs completed",
        |projection| {
            projection.runs.len() == 3
                && projection
                    .runs
                    .values()
                    .all(|run| run.status == SessionStatus::Completed)
        },
    )
    .await;
    fixture.engine.shutdown().await;
}

/// A client that resends an input with the key it first sent it under
/// (`docs/site/specs/send-feedback.md`) gets what the first submission did,
/// whatever the mode, and the session records the input once.
#[tokio::test]
async fn a_resent_input_resolves_to_what_its_first_submission_did() {
    let (endpoint, _captured, reached, release) = scripted_server_with_delayed_response(
        vec![
            text_response("first done"),
            text_response("steer done"),
            text_response("queued done"),
        ],
        0,
    )
    .await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let session = fixture.engine.create_session(selection).unwrap();
    let id = session.session_id;
    let send = |input: &str, delivery, key: &str| {
        let engine = fixture.engine.clone();
        let params = submit(id, input, delivery, key);
        async move { engine.submit_input(params, origin("client:tui-a")).await }
    };
    let started = send("first", InputDelivery::Steer, "k-start")
        .await
        .unwrap();
    let SessionSubmitInputResult::Started { run_id } = started else {
        panic!("an idle session starts a run: {started:?}");
    };
    tokio::time::timeout(Duration::from_secs(5), reached)
        .await
        .expect("first model request")
        .expect("reached");
    // The start's resend arrives while its run goes: it does not steer.
    assert_eq!(
        send("first", InputDelivery::Steer, "k-start")
            .await
            .unwrap(),
        started
    );
    let steered = send("also", InputDelivery::Steer, "k-steer").await.unwrap();
    assert!(
        matches!(steered, SessionSubmitInputResult::Steered { run_id: run, .. } if run == run_id),
        "{steered:?}"
    );
    assert_eq!(
        send("also", InputDelivery::Steer, "k-steer").await.unwrap(),
        steered
    );
    let queued = send("later", InputDelivery::Queue, "k-queue")
        .await
        .unwrap();
    assert!(
        matches!(queued, SessionSubmitInputResult::Queued { .. }),
        "{queued:?}"
    );
    assert_eq!(
        send("later", InputDelivery::Queue, "k-queue")
            .await
            .unwrap(),
        queued
    );
    let records = |key: &str| {
        let key = ClientRunId::new(key).unwrap();
        let projection = fixture.engine.inner.store.get(id).unwrap();
        projection
            .log
            .events()
            .iter()
            .filter(|event| match &event.payload {
                EventPayload::UserInputSubmitted {
                    client_input_id, ..
                }
                | EventPayload::UserInputAdmitted {
                    client_input_id, ..
                } => client_input_id.as_ref() == Some(&key),
                EventPayload::UserInputQueued { client_run_id, .. } => client_run_id == &key,
                _ => false,
            })
            .count()
    };
    assert_eq!(records("k-start"), 1);
    assert_eq!(records("k-steer"), 1);
    assert_eq!(records("k-queue"), 1);

    // Once the runs are over, a resend still resolves.
    release.notify_one();
    await_projection(
        &fixture.engine,
        id,
        "the queued run completed",
        |projection| projection.status == SessionStatus::Completed && projection.runs.len() == 2,
    )
    .await;
    assert_eq!(
        send("first", InputDelivery::Steer, "k-start")
            .await
            .unwrap(),
        started
    );
    assert_eq!(
        send("also", InputDelivery::Steer, "k-steer").await.unwrap(),
        steered
    );
    assert!(matches!(
        send("later", InputDelivery::Queue, "k-queue")
            .await
            .unwrap(),
        SessionSubmitInputResult::Started { .. }
    ));
    assert_eq!(fixture.engine.inner.store.get(id).unwrap().runs.len(), 2);
    fixture.engine.shutdown().await;
}

/// A step of preparing a client's run that keeps it waiting tells the
/// session's clients what it waits on; a quick one says nothing.
#[tokio::test]
async fn a_slow_preparing_step_tells_the_clients_what_the_input_waits_on() {
    let (fixture, selection) = custom_fixture_with_endpoint("http://127.0.0.1:9/v1");
    let session = fixture.engine.create_session(selection).unwrap();
    let (_, mut live) = fixture
        .engine
        .subscribe(session.session_id, None)
        .await
        .expect("subscribe");
    let key = ClientRunId::new("k").unwrap();
    let stage = cookie_agent_protocol::RunPreparingStage::ReadingInstructions {};
    fixture
        .engine
        .preparing(session.session_id, &key, stage.clone(), async {})
        .await;
    assert!(live.try_recv().is_err(), "a quick step publishes nothing");
    fixture
        .engine
        .preparing(
            session.session_id,
            &key,
            stage.clone(),
            tokio::time::sleep(Duration::from_millis(600)),
        )
        .await;
    let message = live.try_recv().expect("the slow step's stage");
    let cookie_agent_protocol::EventSubscriptionMessage::Transient { event } = message else {
        panic!("a live-only event: {message:?}");
    };
    event.validate().expect("valid transient event");
    assert_eq!(event.run_id, None);
    assert_eq!(
        event.payload,
        EventPayload::RunPreparing {
            client_run_id: key,
            stage: cookie_agent_protocol::Open::Known(stage),
        }
    );
    fixture.engine.shutdown().await;
}

/// A start is answered once its input is recorded, before the rest of the
/// run's setup, which then goes on (`docs/site/specs/send-feedback.md`).
#[tokio::test]
async fn a_start_is_answered_once_its_input_is_recorded() {
    // Only a second request would wait; the run makes one.
    let (endpoint, _captured, _reached, _release) =
        scripted_server_with_delayed_response(vec![text_response("done")], 1).await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let session = fixture.engine.create_session(selection).unwrap();
    let (admitted, go_on) = fixture.engine.install_run_admitted_hook_for_test();
    let started = tokio::time::timeout(
        Duration::from_secs(10),
        fixture.engine.submit_input(
            submit(session.session_id, "hello", InputDelivery::Steer, "early"),
            origin("client:web-a"),
        ),
    )
    .await
    .expect("answered while the setup waits")
    .expect("start");
    assert!(
        matches!(started, SessionSubmitInputResult::Started { .. }),
        "{started:?}"
    );
    tokio::time::timeout(Duration::from_secs(5), admitted)
        .await
        .expect("the setup is held")
        .expect("reached");
    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .unwrap()
        .log
        .events();
    assert!(matches!(
        events.last().map(|event| &event.payload),
        Some(EventPayload::UserInputSubmitted { .. })
    ));
    go_on.notify_one();
    wait_for_session_not_running(&fixture.engine, session.session_id).await;
    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .unwrap()
        .log
        .events();
    assert!(
        events
            .iter()
            .any(|event| matches!(event.payload, EventPayload::UserInputApplied { .. }))
    );
    fixture.engine.shutdown().await;
}

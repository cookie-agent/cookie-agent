//! Restart recovery (`docs/site/specs/restart-recovery.md`, phase 1): a run
//! a daemon restart ended, by a crash (a store dropped mid-run) or by a
//! clean shutdown, holds its root session with `restarted`, leaves one
//! restart notice, and keeps the user's queued and unreached steered input
//! for the run Resume or the user's next message starts; the startup scan
//! adopts the cut-off roots inside its window and nothing else.

use std::time::Duration;

use cookie_agent_protocol::{
    ClientRunId, EventOrigin, EventPayload, HeldReason, InputDelivery, Open, ProducerDeliveryMode,
    ProducerIdempotencyKey, ProducerMessageId, ProducerOwner, RestartHow, RunId, RunSelection,
    RunStartParams, SafeDisplayText, SessionId, SessionStatus, SessionSubmitInputParams,
    SessionSubmitInputResult, StoredEvent,
};

use super::support::*;
use crate::runtime::messaging::producers::ProducerAuthority;
use crate::{Engine, EngineError};

fn client() -> EventOrigin {
    EventOrigin::new("client:test").unwrap()
}

fn events(engine: &Engine, session: SessionId) -> Vec<StoredEvent> {
    engine.inner.store.get(session).unwrap().log.events()
}

pub(super) fn outcomes(engine: &Engine, session: SessionId) -> Vec<&'static str> {
    events(engine, session)
        .into_iter()
        .filter_map(|event| match event.payload {
            EventPayload::RunFinished {
                outcome: Open::Known(outcome),
            } => Some(match outcome {
                cookie_agent_protocol::RunOutcome::Completed { .. } => "completed",
                cookie_agent_protocol::RunOutcome::Failed { .. } => "failed",
                cookie_agent_protocol::RunOutcome::Cancelled { .. } => "cancelled",
                cookie_agent_protocol::RunOutcome::Interrupted { .. } => "interrupted",
            }),
            _ => None,
        })
        .collect()
}

/// The restart notices in `session`'s log: their message IDs and bodies.
fn notices(engine: &Engine, session: SessionId) -> Vec<(ProducerMessageId, String)> {
    events(engine, session)
        .into_iter()
        .filter_map(|event| match event.payload {
            EventPayload::ProducerMessageAccepted {
                message_id,
                producer_owner: ProducerOwner::Restart {},
                body,
                ..
            } => Some((message_id, body.as_plain_text().into_owned())),
            _ => None,
        })
        .collect()
}

fn hold_events(engine: &Engine, session: SessionId) -> usize {
    events(engine, session)
        .iter()
        .filter(|event| matches!(event.payload, EventPayload::AutomaticRunsHeld { .. }))
        .count()
}

fn held(engine: &Engine, session: SessionId) -> Option<Open<HeldReason>> {
    engine.inner.store.get(session).unwrap().meta.held.clone()
}

fn restarted(how: RestartHow, subagents: u32) -> Option<Open<HeldReason>> {
    Some(Open::Known(HeldReason::Restarted {
        how,
        background_calls: 0,
        subagents,
    }))
}

/// What `run` was given, in order: each admitted producer message as
/// `notice` or `message`, and each submitted input as its text.
pub(super) fn run_inputs(engine: &Engine, session: SessionId, run: RunId) -> Vec<String> {
    let all = events(engine, session);
    let restart_notices = notices(engine, session)
        .into_iter()
        .map(|(id, _)| id)
        .collect::<Vec<_>>();
    all.into_iter()
        .filter(|event| event.run_id == Some(run))
        .filter_map(|event| match event.payload {
            EventPayload::ProducerMessageAdmitted { message_id, .. } => {
                Some(if restart_notices.contains(&message_id) {
                    "notice".to_owned()
                } else {
                    "message".to_owned()
                })
            }
            EventPayload::UserInputSubmitted { content, .. } => {
                Some(content.as_plain_text().into_owned())
            }
            _ => None,
        })
        .collect()
}

/// The latest run of `session`.
pub(super) fn latest_run(engine: &Engine, session: SessionId) -> RunId {
    events(engine, session)
        .into_iter()
        .rev()
        .find_map(|event| match event.payload {
            EventPayload::RunStarted { .. } => event.run_id,
            _ => None,
        })
        .expect("a run")
}

fn delegation() -> ProducerAuthority {
    ProducerAuthority {
        owner: ProducerOwner::Delegation {
            invocation_id: cookie_agent_protocol::InvocationId::new_v7(),
        },
        connection_epoch: None,
    }
}

async fn send(
    engine: &Engine,
    session: SessionId,
    authority: ProducerAuthority,
    key: &str,
    body: &str,
) -> Result<ProducerMessageId, EngineError> {
    let registration = engine.register_producer(session, authority.clone()).await?;
    let sent = engine
        .send_producer_message(
            session,
            authority.clone(),
            registration,
            ProducerDeliveryMode::Steer,
            ProducerIdempotencyKey::new(key).unwrap(),
            SafeDisplayText::new("Producer result").unwrap(),
            body.into(),
        )
        .await;
    let _ = engine
        .unregister_producer(session, authority, registration)
        .await;
    sent
}

/// Leaves `session` as a crash leaves it: a run started and given its
/// input, with, when `inputs`, a message queued behind it and one steered
/// into it that it never reached, and nothing that ends it.
pub(super) fn crash_mid_run(
    engine: &Engine,
    session: SessionId,
    selection: &RunSelection,
    inputs: bool,
) {
    let run = RunId::new_v7();
    let origin = || EventOrigin::new("engine:test").unwrap();
    let append = |run_id: Option<RunId>, payload: EventPayload| {
        engine
            .inner
            .store
            .append(session, run_id, origin(), payload)
            .expect("append to the run the crash cuts off");
    };
    append(
        Some(run),
        EventPayload::RunStarted {
            client_run_id: ClientRunId::new(format!("cut-off-{run}")).unwrap(),
            selection: selection.clone(),
            agent: None,
            revisions: None,
            internal_agents: crate::test_support::internal_agent_definitions(),
            input_through_seq: 1,
        },
    );
    append(
        Some(run),
        EventPayload::UserInputSubmitted {
            content: "the cut-off run's input".into(),
            client_input_id: None,
        },
    );
    if inputs {
        append(
            None,
            EventPayload::UserInputQueued {
                content: "queued behind".into(),
                selection: selection.clone(),
                client_run_id: ClientRunId::new("queued-behind").unwrap(),
            },
        );
        append(
            Some(run),
            EventPayload::UserInputAdmitted {
                content: "steered in".into(),
                client_input_id: None,
            },
        );
    }
}

/// `fixture`'s engine stopped and a new one opened on its store.
pub(super) async fn restart(fixture: &mut Fixture) {
    fixture.engine.shutdown().await;
    fixture.engine = reopen_engine(fixture);
}

/// A crash holds the root with `restarted`, leaves one notice, keeps the
/// queued and steered input, and starts no run. Before the session is
/// adopted the list shows it interrupted, how unknown. Adopting it again
/// after another restart adds nothing.
#[tokio::test]
async fn a_crash_holds_the_root_with_one_notice_and_starts_no_run() {
    let (mut fixture, selection) = custom_fixture();
    let session = fixture
        .engine
        .create_session(selection.clone())
        .unwrap()
        .session_id;
    crash_mid_run(&fixture.engine, session, &selection, true);
    restart(&mut fixture).await;

    let listed = fixture
        .engine
        .list_sessions()
        .into_iter()
        .find(|meta| meta.session_id == session)
        .expect("listed");
    assert_eq!(listed.status, SessionStatus::Interrupted);
    assert_eq!(listed.held, restarted(RestartHow::Unknown, 0));

    fixture.engine.resume(session).await.expect("adopted");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let engine = &fixture.engine;
    assert_eq!(held(engine, session), restarted(RestartHow::Crash, 0));
    assert_eq!(outcomes(engine, session), ["interrupted"]);
    assert_ne!(
        engine.inner.store.get(session).unwrap().status,
        SessionStatus::Running
    );
    let notices_now = notices(engine, session);
    assert_eq!(notices_now.len(), 1);
    assert!(notices_now[0].1.contains("how=\"crash\""));
    let state = engine.inner.store.get(session).unwrap().log.state();
    assert!(state.queue().carried());
    assert_eq!(
        crate::runtime::messaging::producers::carried_inputs(&state)
            .into_iter()
            .map(|input| input.content.as_plain_text().into_owned())
            .collect::<Vec<_>>(),
        ["queued behind", "steered in"]
    );

    restart(&mut fixture).await;
    fixture.engine.resume(session).await.expect("adopted again");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(notices(&fixture.engine, session).len(), 1);
    assert_eq!(hold_events(&fixture.engine, session), 1);
    assert_eq!(outcomes(&fixture.engine, session), ["interrupted"]);
    fixture.engine.shutdown().await;
}

/// Resume after a crash starts one run that takes the notice, then the
/// queued message, then the steered one, in that order, and clears the
/// hold and the queue.
#[tokio::test]
async fn resume_after_a_crash_runs_the_notice_then_the_carried_input() {
    let (endpoint, captured) = retry_model_server(vec![RetryModelResponse::Success]).await;
    let (mut fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let session = fixture
        .engine
        .create_session(selection.clone())
        .unwrap()
        .session_id;
    crash_mid_run(&fixture.engine, session, &selection, true);
    restart(&mut fixture).await;
    let engine = &fixture.engine;
    engine.resume(session).await.expect("adopted");
    assert!(engine.resume_held_session(session, client()).await.unwrap());
    await_projection(engine, session, "the resumed run's end", |projection| {
        projection.runs.len() == 2 && projection.status != SessionStatus::Running
    })
    .await;
    assert_eq!(outcomes(engine, session), ["interrupted", "completed"]);
    let run = latest_run(engine, session);
    assert_eq!(
        run_inputs(engine, session, run),
        ["notice", "queued behind", "steered in"]
    );
    assert_eq!(held(engine, session), None);
    let state = engine.inner.store.get(session).unwrap().log.state();
    assert!(state.queue().is_empty() && !state.queue().carried());
    assert!(state.carried_inputs().is_empty());
    let request = captured.await.unwrap().remove(0);
    let at = |text: &str| request.find(text).unwrap_or_else(|| panic!("{text} sent"));
    assert!(at("daemon_restarted") < at("queued behind"));
    assert!(at("queued behind") < at("steered in"));
    fixture.engine.shutdown().await;
}

/// The user's next message after a crash starts one run, carrying the
/// notice, a report that waited in the hold, the carried input, and then
/// the message itself.
#[tokio::test]
async fn a_message_after_a_crash_runs_after_the_notice_reports_and_queue() {
    let (endpoint, _captured) = retry_model_server(vec![RetryModelResponse::Success]).await;
    let (mut fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let session = fixture
        .engine
        .create_session(selection.clone())
        .unwrap()
        .session_id;
    crash_mid_run(&fixture.engine, session, &selection, true);
    restart(&mut fixture).await;
    let engine = &fixture.engine;
    engine.resume(session).await.expect("adopted");
    // A report from the session's own work is taken and waits (D3).
    send(engine, session, delegation(), "report", "a report")
        .await
        .expect("the report waits");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(outcomes(engine, session), ["interrupted"]);

    let started = engine
        .submit_input(
            SessionSubmitInputParams {
                session,
                content: "and now this".into(),
                mode: InputDelivery::Steer,
                selection: None,
                client_run_id: ClientRunId::new("now").unwrap(),
                reset_fallback: false,
            },
            client(),
        )
        .await
        .unwrap();
    let SessionSubmitInputResult::Started { run_id } = started else {
        panic!("a run starts: {started:?}");
    };
    wait_for_session_not_running(engine, session).await;
    assert_eq!(
        run_inputs(engine, session, run_id),
        [
            "notice",
            "message",
            "queued behind",
            "steered in",
            "and now this"
        ]
    );
    assert_eq!(held(engine, session), None);
    fixture.engine.shutdown().await;
}

/// A clean shutdown mid-run records the hold before the store closes: the
/// run ends cancelled, the session is held with `how: shutdown`, the queued
/// and the steered message the run never reached wait, and the next daemon
/// adds nothing when it adopts it. Resume then runs them after the notice.
#[tokio::test]
async fn a_clean_shutdown_holds_the_root_and_keeps_the_queue() {
    let (endpoint, first_seen, release_first, captured) =
        super::producers::cancelled_request_boundary_server().await;
    let (mut fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let session = fixture
        .engine
        .create_session(selection.clone())
        .unwrap()
        .session_id;
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session,
                client_run_id: ClientRunId::new("first").unwrap(),
                selection: selection.clone(),
                content: "the first run".into(),
            },
            client(),
        )
        .await
        .unwrap();
    first_seen.await.unwrap();
    for (key, text, mode) in [
        ("steered", "steered in", InputDelivery::Steer),
        ("queued", "queued behind", InputDelivery::Queue),
    ] {
        fixture
            .engine
            .submit_input(
                SessionSubmitInputParams {
                    session,
                    content: text.into(),
                    mode,
                    selection: None,
                    client_run_id: ClientRunId::new(key).unwrap(),
                    reset_fallback: false,
                },
                client(),
            )
            .await
            .unwrap();
    }
    fixture.engine.shutdown().await;
    release_first.notify_one();

    let engine = &fixture.engine;
    assert_eq!(outcomes(engine, session), ["cancelled"]);
    assert_eq!(held(engine, session), restarted(RestartHow::Shutdown, 0));
    assert_eq!(notices(engine, session).len(), 1);
    assert!(notices(engine, session)[0].1.contains("how=\"shutdown\""));
    let state = engine.inner.store.get(session).unwrap().log.state();
    assert!(state.queue().carried());

    fixture.engine = reopen_engine(&fixture);
    let engine = &fixture.engine;
    engine.resume(session).await.expect("adopted");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(outcomes(engine, session), ["cancelled"]);
    assert_eq!(notices(engine, session).len(), 1);
    assert_eq!(hold_events(engine, session), 1);

    assert!(engine.resume_held_session(session, client()).await.unwrap());
    await_projection(engine, session, "the resumed run's end", |projection| {
        projection.runs.len() == 2 && projection.status != SessionStatus::Running
    })
    .await;
    let run = latest_run(engine, session);
    assert_eq!(
        run_inputs(engine, session, run),
        ["notice", "steered in", "queued behind"]
    );
    let requests = captured.await.unwrap();
    let resumed = &requests[1];
    let at = |text: &str| resumed.rfind(text).unwrap_or_else(|| panic!("{text} sent"));
    assert!(at("daemon_restarted") < at("steered in"));
    assert!(at("steered in") < at("queued behind"));
    fixture.engine.shutdown().await;
}

/// Into a restart-held root, another agent's mail is refused, as for a
/// `stopped` hold, and a report from its own work is taken and waits (D3).
#[tokio::test]
async fn a_restart_hold_refuses_mail_and_keeps_reports_waiting() {
    let (mut fixture, selection) = custom_fixture();
    let session = fixture
        .engine
        .create_session(selection.clone())
        .unwrap()
        .session_id;
    let other = fixture
        .engine
        .create_session(selection.clone())
        .unwrap()
        .session_id;
    crash_mid_run(&fixture.engine, session, &selection, false);
    restart(&mut fixture).await;
    let engine = &fixture.engine;
    engine.resume(session).await.expect("adopted");

    let authority = ProducerAuthority {
        owner: ProducerOwner::Agent { session_id: other },
        connection_epoch: None,
    };
    let producer = engine
        .register_producer(session, authority.clone())
        .await
        .unwrap();
    let refused = engine.accept_agent_message_direct_for_test(
        session,
        &authority,
        producer,
        ProducerDeliveryMode::Queue,
        ProducerIdempotencyKey::new("mail").unwrap(),
        SafeDisplayText::new("mail").unwrap(),
        other,
        "test",
        "a note".into(),
        0,
    );
    match refused {
        Err(EngineError::Messaging { code, detail }) => {
            assert_eq!(code, crate::runtime::messaging::api::MESSAGE_RECIPIENT_HELD);
            assert!(detail.contains("daemon restart"), "{detail}");
        }
        other => panic!("another agent's mail is refused: {other:?}"),
    }
    send(engine, session, delegation(), "report", "a report")
        .await
        .expect("the report waits");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(outcomes(engine, session), ["interrupted"]);
    assert_eq!(held(engine, session), restarted(RestartHow::Crash, 0));
    fixture.engine.shutdown().await;
}

/// The notice can be dismissed once, and nothing else can: dismissing it
/// records a discard and leaves the hold.
#[tokio::test]
async fn only_the_restart_notice_can_be_dismissed() {
    let (mut fixture, selection) = custom_fixture();
    let session = fixture
        .engine
        .create_session(selection.clone())
        .unwrap()
        .session_id;
    crash_mid_run(&fixture.engine, session, &selection, false);
    restart(&mut fixture).await;
    let engine = &fixture.engine;
    engine.resume(session).await.expect("adopted");
    let (notice, _) = notices(engine, session).remove(0);
    let report = send(engine, session, delegation(), "report", "a report")
        .await
        .unwrap();

    let refused = engine
        .dismiss_queue_item(session, report, client())
        .await
        .expect_err("a report is no notice");
    assert!(matches!(refused, EngineError::Producer(_)), "{refused}");
    assert!(
        engine
            .dismiss_queue_item(session, notice, client())
            .await
            .unwrap()
    );
    assert!(
        !engine
            .dismiss_queue_item(session, notice, client())
            .await
            .unwrap()
    );
    assert!(events(engine, session).iter().any(|event| matches!(
        &event.payload,
        EventPayload::ProducerMessageDiscarded { message_id, .. } if *message_id == notice
    )));
    assert_eq!(held(engine, session), restarted(RestartHow::Crash, 0));
    fixture.engine.shutdown().await;
}

fn assert_subagent_restart(engine: &Engine, session: SessionId, how: RestartHow) {
    assert_eq!(outcomes(engine, session), ["interrupted"]);
    assert_eq!(held(engine, session), None);
    assert!(notices(engine, session).is_empty());
    assert!(events(engine, session).iter().any(|event| matches!(
        &event.payload,
        EventPayload::RunFinished { outcome }
            if cookie_agent_protocol::restart_end(event.origin.as_ref(), outcome) == Some(how)
    )));
}

#[tokio::test]
async fn adopting_the_root_interrupts_nested_subagents_without_opening_them() {
    let (mut fixture, selection) = custom_fixture();
    let root = fixture
        .engine
        .create_session(selection.clone())
        .unwrap()
        .session_id;
    let child = super::messaging::tree_session(&fixture.engine, root, root, 1);
    let grandchild = super::messaging::tree_session(&fixture.engine, root, child, 2);
    for session in [root, child, grandchild] {
        crash_mid_run(&fixture.engine, session, &selection, false);
    }
    restart(&mut fixture).await;
    let engine = &fixture.engine;
    engine
        .ensure_session_owned(root)
        .expect("only adopt the root");
    let (_, body) = notices(engine, root).remove(0);
    assert!(body.contains("test_00000000"), "{body}");

    // Recovery appends before root adoption returns. Reading either result
    // here uses no child actor and does not trigger child adoption.
    for session in [child, grandchild] {
        assert!(!engine.inner.store.is_owned(session));
        assert_subagent_restart(engine, session, RestartHow::Crash);
    }
    // A transcript subscription requires an owned session. Watch list
    // changes instead: the report itself, not the test, opens its parent.
    let mut changes = engine.subscribe_session_changes();
    with_watchdog("the nested interruption report", async {
        loop {
            if events(engine, child).iter().any(|event| {
                matches!(
                    &event.payload,
                    EventPayload::ProducerMessageAccepted {
                        producer_owner: ProducerOwner::Subagent { session_id }, ..
                    } if *session_id == grandchild
                )
            }) {
                break;
            }
            changes.recv().await.unwrap();
        }
    })
    .await;
    // Put a command behind the report's producer reconciliation. Its report
    // is queued, not a reason to start the child again by itself.
    engine
        .on_actor_unreconciled(child, move |engine| {
            assert!(
                engine
                    .inner
                    .store
                    .get(child)?
                    .log
                    .state()
                    .producers()
                    .messages
                    .iter()
                    .any(|message| message.producer_owner
                        == ProducerOwner::Subagent {
                            session_id: grandchild
                        }
                        && message.admission.is_none())
            );
            assert!(!engine.producer_wake_in_flight(child));
            assert_subagent_restart(engine, child, RestartHow::Crash);
            Ok(())
        })
        .await
        .unwrap();
    assert!(!engine.inner.store.is_owned(grandchild));
    fixture.engine.shutdown().await;
}

/// A subagent a restart cut off waits for its parent (D7; the user,
/// 2026-12-15): a background call's result and a sibling's mail start no
/// run, and its parent's message starts one run that takes all three.
#[tokio::test]
async fn a_subagent_the_restart_cut_off_waits_for_its_parent() {
    let (endpoint, _captured) = retry_model_server(vec![RetryModelResponse::Success]).await;
    let (mut fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let root = fixture
        .engine
        .create_session(selection.clone())
        .unwrap()
        .session_id;
    let child = super::messaging::tree_session(&fixture.engine, root, root, 1);
    let sibling = super::messaging::tree_session(&fixture.engine, root, root, 1);
    crash_mid_run(&fixture.engine, root, &selection, false);
    crash_mid_run(&fixture.engine, child, &selection, false);
    restart(&mut fixture).await;
    let engine = &fixture.engine;
    engine.resume(root).await.expect("adopted");
    assert_subagent_restart(engine, child, RestartHow::Crash);

    let background = ProducerAuthority {
        owner: ProducerOwner::Tool {
            tool_call_id: cookie_agent_protocol::ToolCallId::new_v7(),
        },
        connection_epoch: None,
    };
    send(
        engine,
        child,
        background,
        "background",
        "a background result",
    )
    .await
    .expect("the result waits");
    let mail = |sender: SessionId, key: &str| {
        let engine = engine.clone();
        let key = key.to_owned();
        async move {
            let authority = ProducerAuthority {
                owner: ProducerOwner::Agent { session_id: sender },
                connection_epoch: None,
            };
            let producer = engine
                .register_producer(child, authority.clone())
                .await
                .unwrap();
            // On the recipient's actor, as `send_message` delivers it, so the
            // command's end wakes the recipient if anything may.
            engine
                .on_actor(child, move |engine| {
                    engine.accept_agent_message_direct_for_test(
                        child,
                        &authority,
                        producer,
                        ProducerDeliveryMode::Queue,
                        ProducerIdempotencyKey::new(key).unwrap(),
                        SafeDisplayText::new("mail").unwrap(),
                        sender,
                        "test",
                        "a note".into(),
                        0,
                    )
                })
                .await
                .expect("the mail is taken")
        }
    };
    mail(sibling, "sibling").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        outcomes(engine, child),
        ["interrupted"],
        "it woke on its own"
    );
    assert!(!engine.producer_wake_in_flight(child));

    mail(root, "parent").await;
    await_projection(engine, child, "the parent's run", |projection| {
        projection.runs.len() == 2 && projection.status != SessionStatus::Running
    })
    .await;
    assert_eq!(outcomes(engine, child), ["interrupted", "completed"]);
    let run = latest_run(engine, child);
    assert_eq!(
        run_inputs(engine, child, run),
        ["message", "message", "message"]
    );
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn root_adoption_does_not_write_a_render_only_descendant() {
    let (fixture, selection) = custom_fixture();
    let engine = &fixture.engine;
    let root = engine.create_session(selection.clone()).unwrap().session_id;
    let child = super::messaging::tree_session(engine, root, root, 1);
    let grandchild = super::messaging::tree_session(engine, root, child, 2);
    crash_mid_run(engine, root, &selection, false);
    crash_mid_run(engine, child, &selection, false);
    crash_mid_run(engine, grandchild, &selection, false);
    let log = engine.inner.store.log(grandchild).unwrap();
    let path = log.path().to_owned();
    let tip = log.event_snapshot().last().unwrap().clone();
    drop(log);
    engine.shutdown().await;
    let mut future = serde_json::to_value(&*tip).unwrap();
    future["seq"] = serde_json::json!(tip.seq + 1);
    future["payload"] = serde_json::json!({"type": "future_state", "value": 1});
    let mut history = std::fs::read_to_string(&path).unwrap();
    history.push_str(&serde_json::to_string(&future).unwrap());
    history.push('\n');
    std::fs::write(&path, &history).unwrap();

    let engine = reopen_engine(&fixture);
    engine
        .ensure_session_owned(root)
        .expect("adopt writable root");
    assert_subagent_restart(&engine, child, RestartHow::Crash);
    assert!(engine.inner.store.log(grandchild).unwrap().is_render_only());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), history);
    engine.shutdown().await;
}

#[tokio::test]
async fn root_adoption_leaves_a_live_descendant_on_its_actor() {
    let (endpoint, seen, release, _) = super::producers::cancelled_request_boundary_server().await;
    let (mut fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let root = fixture
        .engine
        .create_session(selection.clone())
        .unwrap()
        .session_id;
    let child = super::messaging::tree_session(&fixture.engine, root, root, 1);
    let grandchild = super::messaging::tree_session(&fixture.engine, root, child, 2);
    crash_mid_run(&fixture.engine, root, &selection, false);
    for session in [child, grandchild] {
        fixture
            .engine
            .inner
            .store
            .persist_buffered_session(session)
            .unwrap();
    }
    restart(&mut fixture).await;
    let engine = &fixture.engine;
    engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: grandchild,
                client_run_id: ClientRunId::new("already-live").unwrap(),
                selection,
                content: "already live in this daemon".into(),
            },
            client(),
        )
        .await
        .unwrap();
    with_watchdog("live descendant's request", async { seen.await.unwrap() }).await;

    engine.resume(root).await.expect("adopt the crashed root");
    assert_eq!(
        engine.inner.store.get(grandchild).unwrap().status,
        SessionStatus::Running
    );
    assert!(outcomes(engine, grandchild).is_empty());
    engine.shutdown().await;
    release.notify_one();
}

#[tokio::test]
async fn clean_shutdown_interrupts_a_nested_model_run() {
    let (endpoint, seen, release, _) = super::producers::cancelled_request_boundary_server().await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let engine = &fixture.engine;
    let root = engine.create_session(selection.clone()).unwrap().session_id;
    let child = super::messaging::tree_session(engine, root, root, 1);
    let grandchild = super::messaging::tree_session(engine, root, child, 2);
    engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: grandchild,
                client_run_id: ClientRunId::new("nested-native").unwrap(),
                selection,
                content: "a nested model run".into(),
            },
            client(),
        )
        .await
        .unwrap();
    with_watchdog("nested model request in flight", async {
        seen.await.unwrap()
    })
    .await;
    engine.shutdown().await;
    release.notify_one();
    assert_subagent_restart(engine, grandchild, RestartHow::Shutdown);
}

/// The startup scan adopts only the roots whose journal says running and
/// whose last activity lies inside the window, and opens no other log; one
/// outside it stays as it is until it is opened, and is held then (D8).
/// With `auto_resume` it resumes exactly what it held, once; a window of 0
/// touches nothing.
#[tokio::test]
async fn the_startup_scan_adopts_only_running_roots_inside_its_window() {
    let (endpoint, _captured) = retry_model_server(vec![
        RetryModelResponse::Success,
        RetryModelResponse::Success,
    ])
    .await;
    let (mut fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let create = |fixture: &Fixture| {
        fixture
            .engine
            .create_session(selection.clone())
            .unwrap()
            .session_id
    };
    let old = create(&fixture);
    crash_mid_run(&fixture.engine, old, &selection, false);
    tokio::time::sleep(Duration::from_secs(4)).await;
    let cut = create(&fixture);
    crash_mid_run(&fixture.engine, cut, &selection, false);
    let idle = create(&fixture);

    // Off: nothing is read or adopted.
    fixture.config.runtime.restart_recovery = cookie_agent_config::RestartRecoveryConfig {
        auto_resume: true,
        scan_window: cookie_agent_config::ScanWindow::new(Duration::ZERO),
    };
    restart(&mut fixture).await;
    assert_eq!(fixture.engine.restart_scan().await, (vec![], vec![]));
    for session in [old, cut, idle] {
        assert_eq!(fixture.engine.inner.store.log_open_count(session), 0);
    }

    fixture.config.runtime.restart_recovery = cookie_agent_config::RestartRecoveryConfig {
        auto_resume: false,
        scan_window: cookie_agent_config::ScanWindow::new(Duration::from_secs(3)),
    };
    restart(&mut fixture).await;
    let engine = &fixture.engine;
    assert_eq!(engine.restart_scan().await, (vec![cut], vec![]));
    assert_eq!(engine.inner.store.log_open_count(old), 0);
    assert_eq!(engine.inner.store.log_open_count(idle), 0);
    assert_eq!(held(engine, cut), restarted(RestartHow::Crash, 0));
    assert_eq!(outcomes(engine, cut), ["interrupted"]);

    // Opened later, the one outside the window is held too.
    engine.resume(old).await.expect("adopted");
    assert_eq!(held(engine, old), restarted(RestartHow::Crash, 0));

    fixture.config.runtime.restart_recovery = cookie_agent_config::RestartRecoveryConfig {
        auto_resume: true,
        scan_window: cookie_agent_config::ScanWindow::new(Duration::from_secs(600)),
    };
    restart(&mut fixture).await;
    let engine = &fixture.engine;
    let (adopted, resumed) = engine.restart_scan().await;
    assert!(adopted.is_empty(), "nothing is still running: {adopted:?}");
    let mut expected = vec![old, cut];
    expected.sort();
    assert_eq!(resumed, expected);
    for session in [old, cut] {
        await_projection(engine, session, "the resumed run's end", |projection| {
            projection.runs.len() == 2 && projection.status != SessionStatus::Running
        })
        .await;
    }
    assert_eq!(engine.inner.store.log_open_count(idle), 0);
    // Once: what it resumed is no longer held.
    assert_eq!(engine.restart_scan().await, (vec![], vec![]));
    fixture.engine.shutdown().await;
}

/// A clean shutdown while a background call runs on names the call in the
/// notice, by its tool and job, and counts it in the hold.
#[tokio::test(flavor = "multi_thread")]
async fn the_notice_names_the_background_call_the_restart_ended() {
    let run = super::background_tasks::start_job_run(
        serde_json::json!({"command": "finish", "background": true}),
        Vec::new(),
        // A third request that never comes keeps the script server waiting,
        // so the run's second request stays open until the shutdown ends it
        // instead of failing the run first.
        3,
    )
    .await;
    let engine = &run.fixture.engine;
    with_watchdog("detach point", run.control.detachable.notified()).await;
    await_projection(engine, run.session_id, "the call's detach", |projection| {
        projection.log.events().iter().any(|event| {
            matches!(
                &event.payload,
                EventPayload::ToolCallTerminated { termination }
                    if termination
                        .result
                        .as_ref()
                        .and_then(|result| result.background.as_ref())
                        .is_some_and(|background| background.job.is_some())
            )
        })
    })
    .await;
    engine.shutdown().await;
    let Some(Open::Known(HeldReason::Restarted {
        how,
        background_calls,
        subagents,
    })) = held(engine, run.session_id)
    else {
        panic!(
            "held by the restart: {:?}; events: {:#?}",
            held(engine, run.session_id),
            events(engine, run.session_id)
                .into_iter()
                .map(|event| format!("{:?} {:?}", event.origin, event.payload))
                .map(|line| line.chars().take(300).collect::<String>())
                .collect::<Vec<_>>()
        );
    };
    assert_eq!(
        (how, background_calls, subagents),
        (RestartHow::Shutdown, 1, 0)
    );
    let (_, body) = notices(engine, run.session_id).remove(0);
    assert!(body.contains("- background calls: job `"), "{body}");
    assert!(body.contains("(job "), "{body}");
    run.control.release.notify_one();
}

/// Nothing was running in the root when the daemon stopped: the previous
/// turn stays completed, but its detached call is gone and needs attention.
#[tokio::test]
async fn shutdown_holds_a_waiting_root_without_rewriting_its_completed_turn() {
    let run = super::background_tasks::start_job_run(
        serde_json::json!({"command": "finish", "background": true}),
        vec![MatchedScriptedResponse::last_message_role(
            "tool",
            scripted_text_body("waiting"),
        )],
        2,
    )
    .await;
    let engine = &run.fixture.engine;
    let root = run.session_id;
    with_watchdog("detach point", run.control.detachable.notified()).await;
    wait_for_run_inactive(engine, run.run_id).await;
    assert_eq!(outcomes(engine, root), ["completed"]);
    assert!(engine.inner.store.restart_wait(root).unwrap().is_some());
    engine.evict_idle_roots_with(Duration::ZERO).await.unwrap();
    engine.shutdown().await;
    assert_eq!(outcomes(engine, root), ["completed"]);
    assert_eq!(hold_events(engine, root), 1);
    let messages = notices(engine, root);
    assert_eq!(messages.len(), 1);
    assert!(messages[0].1.contains("while you were waiting"));
    assert!(messages[0].1.contains("- background calls: job"));
    assert!(!messages[0].1.contains("last turn was cut off"));
    assert!(engine.inner.store.restart_wait(root).unwrap().is_none());
    run.control.release.notify_one();
}

/// A crash leaves the marker, not a run to cancel. The marker causes the
/// scan to adopt the root even when only its child had a turn.
#[tokio::test]
async fn a_crash_during_a_subagent_wait_holds_only_the_root_once() {
    let (mut fixture, selection) = custom_fixture();
    let root = fixture
        .engine
        .create_session(selection.clone())
        .unwrap()
        .session_id;
    let child = super::messaging::tree_session(&fixture.engine, root, root, 1);
    crash_mid_run(&fixture.engine, child, &selection, false);
    fixture
        .engine
        .inner
        .store
        .persist_buffered_session(root)
        .unwrap();
    fixture
        .engine
        .inner
        .store
        .set_restart_wait(root, true)
        .unwrap();
    let append = |payload| {
        fixture
            .engine
            .inner
            .store
            .append(root, None, client(), payload)
            .unwrap()
    };
    // An ACP wake in flight listened to the previous process. It must
    // not bypass the hold, and genuine queued input must not wake it either.
    let wake = ProducerMessageId::new_v7();
    append(EventPayload::ProducerMessageAccepted {
        message_id: wake,
        producer_owner: ProducerOwner::AcpAgent {
            agent: selection.agent.clone(),
            sender: None,
        },
        mode: ProducerDeliveryMode::Steer,
        idempotency_key: ProducerIdempotencyKey::new("wake").unwrap(),
        description: SafeDisplayText::new("Woke on its own").unwrap(),
        body: "wake".into(),
        reminder: None,
        agent_hop: None,
        retained_output: None,
    });
    append(EventPayload::UserInputQueued {
        content: "queued".into(),
        selection: selection.clone(),
        client_run_id: ClientRunId::new("waiting-queue").unwrap(),
    });
    restart(&mut fixture).await;
    let engine = &fixture.engine;
    assert_eq!(engine.restart_scan().await, (vec![root], vec![]));
    assert_eq!(held(engine, root), restarted(RestartHow::Crash, 1));
    assert_eq!(notices(engine, root).len(), 1);
    assert!(
        engine
            .inner
            .store
            .get(root)
            .unwrap()
            .log
            .state()
            .queue()
            .carried()
    );
    assert!(events(engine, root).iter().any(|e| matches!(e.payload, EventPayload::ProducerMessageDiscarded { message_id, .. } if message_id == wake)));
    assert!(outcomes(engine, root).is_empty());
    assert!(engine.inner.store.restart_wait(root).unwrap().is_none());
    engine.resume(child).await.unwrap();
    assert_eq!(held(engine, child), None);
    assert!(notices(engine, child).is_empty());
    assert_eq!(outcomes(engine, child), ["interrupted"]);
    restart(&mut fixture).await;
    fixture.engine.resume(root).await.unwrap();
    assert_eq!(hold_events(&fixture.engine, root), 1);
    assert_eq!(notices(&fixture.engine, root).len(), 1);
    fixture.engine.shutdown().await;
}

/// A restart hold's queue lists the notice first, which reads whole and is
/// the one item that can be dismissed, then the queued message and the
/// steered one the run never reached; only the queued one goes back to the
/// composer, as a recall takes only that one.
#[tokio::test]
async fn a_restart_holds_queue_lists_the_notice_then_the_carried_input() {
    use cookie_agent_protocol::{QueueItemKind, SessionQueueReadResult};
    let (mut fixture, selection) = custom_fixture();
    let session = fixture
        .engine
        .create_session(selection.clone())
        .unwrap()
        .session_id;
    crash_mid_run(&fixture.engine, session, &selection, true);
    restart(&mut fixture).await;
    let engine = &fixture.engine;
    engine.resume(session).await.expect("adopted");
    let queue = engine.get_session(session).unwrap().queue;
    assert_eq!(
        queue
            .iter()
            .map(|item| (item.kind, item.mode, item.take_back, item.dismiss))
            .collect::<Vec<_>>(),
        [
            (
                QueueItemKind::RestartNotice,
                InputDelivery::Queue,
                false,
                true
            ),
            (QueueItemKind::User, InputDelivery::Queue, true, false),
            (QueueItemKind::User, InputDelivery::Queue, false, false),
        ]
    );
    assert_eq!(
        queue[1..]
            .iter()
            .map(|item| item.title.as_str())
            .collect::<Vec<_>>(),
        ["queued behind", "steered in"]
    );
    let notice = queue[0].message.expect("the notice's message");
    let SessionQueueReadResult::Read { content, .. } =
        engine.read_queue_item(session, notice).await.unwrap()
    else {
        panic!("the notice reads");
    };
    assert!(content.as_plain_text().contains("daemon_restarted"));
    assert!(
        engine
            .dismiss_queue_item(session, notice, client())
            .await
            .unwrap()
    );
    let queue = engine.get_session(session).unwrap().queue;
    assert_eq!(queue.len(), 2);
    assert!(queue.iter().all(|item| item.kind == QueueItemKind::User));
    assert_eq!(
        engine.read_queue_item(session, notice).await.unwrap(),
        SessionQueueReadResult::Gone
    );
    fixture.engine.shutdown().await;
}

/// A list read before a session's log is loaded has no queue for it:
/// opening the session tells every client what waits in it, whoever read
/// its metadata in between.
#[tokio::test]
async fn opening_a_held_session_after_a_restart_announces_its_queue() {
    use cookie_agent_protocol::{QueueItemKind, SessionsChangedNotification};
    let (mut fixture, selection) = custom_fixture();
    let session = fixture
        .engine
        .create_session(selection.clone())
        .unwrap()
        .session_id;
    crash_mid_run(&fixture.engine, session, &selection, false);
    restart(&mut fixture).await;
    fixture.engine.resume(session).await.expect("adopted");
    assert_eq!(notices(&fixture.engine, session).len(), 1);

    restart(&mut fixture).await;
    let engine = &fixture.engine;
    let listed = engine.list_sessions();
    let listed = listed
        .iter()
        .find(|meta| meta.session_id == session)
        .expect("listed");
    assert!(listed.queue.is_empty(), "the log is not loaded yet");
    let mut changes = engine.subscribe_session_changes();
    engine.resume(session).await.expect("adopted");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut told = None;
    while let Ok(change) = changes.try_recv() {
        if let SessionsChangedNotification::Upserted { session: meta } = change
            && meta.session_id == session
        {
            told = Some(meta.queue.iter().map(|item| item.kind).collect::<Vec<_>>());
        }
    }
    assert_eq!(told, Some(vec![QueueItemKind::RestartNotice]));
    fixture.engine.shutdown().await;
}

/// The summary of a server-side compaction runs on after its run ended
/// (`docs/site/specs/chatgpt-sign-in.md` section 7.4). A restart that cut
/// it off leaves its start open in an idle session: adopting the session
/// writes its end as interrupted, once, and holds nothing.
#[tokio::test]
async fn adopting_a_session_ends_a_summary_its_run_outlived() {
    let (mut fixture, selection) = custom_fixture();
    let session = fixture
        .engine
        .create_session(selection.clone())
        .unwrap()
        .session_id;
    let projection = fixture.engine.inner.store.get(session).unwrap();
    let run = RunId::new_v7();
    let invocation = cookie_agent_protocol::InternalAgentInvocationId::new_v7();
    let append = |run_id: Option<RunId>, payload: EventPayload| {
        fixture
            .engine
            .inner
            .store
            .append(
                session,
                run_id,
                EventOrigin::new("engine:test").unwrap(),
                payload,
            )
            .expect("append");
    };
    append(
        Some(run),
        EventPayload::RunStarted {
            client_run_id: ClientRunId::new("outlived").unwrap(),
            selection: selection.clone(),
            agent: Some(Box::new(super::support::creation_snapshot(
                &fixture.engine,
                projection.meta.session_id,
            ))),
            revisions: None,
            internal_agents: crate::test_support::internal_agent_definitions(),
            input_through_seq: 1,
        },
    );
    append(
        Some(run),
        EventPayload::UserInputSubmitted {
            content: "compact in the stream".into(),
            client_input_id: None,
        },
    );
    append(
        Some(run),
        EventPayload::InternalAgentStarted {
            invocation_id: invocation,
            internal_run_id: cookie_agent_protocol::InternalAgentRunId::new_v7(),
            kind: cookie_agent_protocol::InternalAgentKind::ContextCompaction,
            backend: cookie_agent_protocol::InternalAgentBackend::Builtin {
                name: cookie_agent_protocol::SafeCode::new("test").unwrap(),
                revision: SafeDisplayText::new("1").unwrap(),
            },
            call: cookie_agent_protocol::SafeInternalAgentCall {
                name: cookie_agent_protocol::SafeCode::new("context_compaction").unwrap(),
                input_summary: SafeDisplayText::new("bounded input").unwrap(),
                input_digest: cookie_agent_protocol::Sha256Digest::of_bytes(b"input"),
            },
        },
    );
    append(
        Some(run),
        EventPayload::RunFinished {
            outcome: Open::Known(cookie_agent_protocol::RunOutcome::Completed {
                final_text: None,
                silent: false,
            }),
        },
    );
    let interrupted = |engine: &Engine| {
        events(engine, session)
            .iter()
            .filter(|event| {
                matches!(
                    &event.payload,
                    EventPayload::InternalAgentFinished {
                        invocation_id,
                        outcome: Open::Known(
                            cookie_agent_protocol::InternalAgentOutcome::Interrupted { .. }
                        ),
                        ..
                    } if *invocation_id == invocation
                )
            })
            .count()
    };

    restart(&mut fixture).await;
    fixture.engine.resume(session).await.expect("adopted");
    assert_eq!(interrupted(&fixture.engine), 1);
    assert_eq!(held(&fixture.engine, session), None);
    assert_eq!(outcomes(&fixture.engine, session), ["completed"]);

    restart(&mut fixture).await;
    fixture.engine.resume(session).await.expect("adopted again");
    assert_eq!(interrupted(&fixture.engine), 1);
    fixture.engine.shutdown().await;
}

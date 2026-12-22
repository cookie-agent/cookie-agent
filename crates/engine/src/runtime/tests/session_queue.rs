//! `SessionMeta::queue` (`docs/site/specs/restart-recovery.md` section 5):
//! every input that came in for a session and was not sent to its model yet,
//! in the order the model gets it, for every state the session is in; items
//! leave as runs take them, and every client sees the same list.

use cookie_agent_protocol::{
    ClientRunId, EventOrigin, EventPayload, HeldReason, InputDelivery, Open, ProducerDeliveryMode,
    ProducerIdempotencyKey, ProducerMessageId, ProducerName, ProducerOwner, ProducerSource,
    QueueItem, QueueItemKind, RunId, RunSelection, SafeDisplayText, SessionId,
    SessionQueueReadResult, SessionsChangedNotification,
};

use super::support::*;
use crate::Engine;

fn append(engine: &Engine, session: SessionId, run: Option<RunId>, payload: EventPayload) -> u64 {
    engine
        .inner
        .store
        .append(
            session,
            run,
            EventOrigin::new("engine:test").unwrap(),
            payload,
        )
        .expect("append")
        .seq
}

/// Starts a run of `session` and gives it its input, leaving it running.
fn start_run(engine: &Engine, session: SessionId, selection: &RunSelection) -> RunId {
    let projection = engine.inner.store.get(session).unwrap();
    let run = RunId::new_v7();
    append(
        engine,
        session,
        Some(run),
        EventPayload::RunStarted {
            client_run_id: ClientRunId::new(format!("run-{run}")).unwrap(),
            selection: selection.clone(),
            agent: Some(Box::new(super::support::creation_snapshot(
                engine,
                projection.meta.session_id,
            ))),
            revisions: None,
            internal_agents: crate::test_support::internal_agent_definitions(),
            input_through_seq: 1,
        },
    );
    append(
        engine,
        session,
        Some(run),
        EventPayload::UserInputSubmitted {
            content: "the run's input".into(),
            client_input_id: None,
        },
    );
    run
}

fn queued(engine: &Engine, session: SessionId, selection: &RunSelection, text: &str) -> u64 {
    append(
        engine,
        session,
        None,
        EventPayload::UserInputQueued {
            content: text.into(),
            selection: selection.clone(),
            client_run_id: ClientRunId::new(format!("queued-{text}").replace(' ', "-")).unwrap(),
        },
    )
}

/// Accepts a producer message from `owner` for `session`.
fn accepted(
    engine: &Engine,
    session: SessionId,
    owner: ProducerOwner,
    mode: ProducerDeliveryMode,
    description: &str,
    body: &str,
) -> ProducerMessageId {
    let message_id = ProducerMessageId::new_v7();
    append(
        engine,
        session,
        None,
        EventPayload::ProducerMessageAccepted {
            message_id,
            producer_owner: owner,
            mode,
            idempotency_key: ProducerIdempotencyKey::new(message_id.to_string()).unwrap(),
            // A message without a description is titled by its body.
            description: if description.is_empty() {
                serde_json::from_value::<EventPayload>(serde_json::json!({
                    "type": "producer_message_accepted",
                    "message_id": message_id,
                    "producer_owner": {"type": "goal", "goal_id": cookie_agent_protocol::GoalId::new_v7()},
                    "mode": "queue",
                    "idempotency_key": "untitled",
                    "body": [{"type": "text", "text": "x"}],
                }))
                .ok()
                .and_then(|payload| match payload {
                    EventPayload::ProducerMessageAccepted { description, .. } => Some(description),
                    _ => None,
                })
                .expect("a message reads without a description")
            } else {
                SafeDisplayText::new(description).unwrap()
            },
            body: body.into(),
            reminder: None,
            agent_hop: None,
            retained_output: None,
        },
    );
    message_id
}

fn report_owner() -> ProducerOwner {
    ProducerOwner::Delegation {
        invocation_id: cookie_agent_protocol::InvocationId::new_v7(),
    }
}

fn plugin_owner() -> ProducerOwner {
    ProducerOwner::external(
        ProducerSource::new("plugin:jobs").unwrap(),
        ProducerName::new("jobs").unwrap(),
    )
}

fn queue(engine: &Engine, session: SessionId) -> Vec<QueueItem> {
    engine.get_session(session).expect("the session").queue
}

/// Each item as its kind, mode, and title, in order.
fn rows(queue: &[QueueItem]) -> Vec<(QueueItemKind, InputDelivery, String)> {
    queue
        .iter()
        .map(|item| (item.kind, item.mode, item.title.clone()))
        .collect()
}

fn row(
    kind: QueueItemKind,
    mode: InputDelivery,
    title: &str,
) -> (QueueItemKind, InputDelivery, String) {
    (kind, mode, title.to_owned())
}

/// While a run goes, what its next step takes leads: a steered message and
/// a report that came in mid-tool-call, by when they came; then what waits
/// for the run's end: a producer's queued message, then the user's queued
/// one. Each leaves as the run takes it, and every listener is told, the
/// same list for each.
#[tokio::test]
async fn a_running_session_lists_its_steers_then_what_waits_for_its_end() {
    let (fixture, selection) = custom_fixture();
    let engine = &fixture.engine;
    let session = engine.create_session(selection.clone()).unwrap().session_id;
    let run = start_run(engine, session, &selection);
    let queued_seq = queued(engine, session, &selection, "after the run");
    let steered_seq = append(
        engine,
        session,
        Some(run),
        EventPayload::UserInputAdmitted {
            content: "look here\nand more".into(),
            client_input_id: None,
        },
    );
    let report = accepted(
        engine,
        session,
        report_owner(),
        ProducerDeliveryMode::Steer,
        "Delegation completed: parity sweep",
        "the report",
    );
    let later = accepted(
        engine,
        session,
        plugin_owner(),
        ProducerDeliveryMode::Queue,
        "",
        "\n  a plugin's line\nits second",
    );
    let items = queue(engine, session);
    assert_eq!(
        rows(&items),
        [
            row(QueueItemKind::User, InputDelivery::Steer, "look here"),
            row(
                QueueItemKind::SubagentReport,
                InputDelivery::Steer,
                "Delegation completed: parity sweep"
            ),
            row(
                QueueItemKind::Plugin,
                InputDelivery::Queue,
                "a plugin's line"
            ),
            row(QueueItemKind::User, InputDelivery::Queue, "after the run"),
        ]
    );
    // Only the user's items go back to the composer, and nothing here can
    // be dismissed.
    assert_eq!(
        items.iter().map(|item| item.take_back).collect::<Vec<_>>(),
        [true, false, false, true]
    );
    assert!(items.iter().all(|item| !item.dismiss));
    assert_eq!(items[0].seq, Some(steered_seq));
    assert_eq!(items[3].seq, Some(queued_seq));
    assert_eq!(items[1].message, Some(report));
    assert_eq!(items[2].message, Some(later));
    assert!(items.iter().all(|item| item.delayed_until.is_none()));

    let mut first = engine.inner.store.subscribe_index_changes();
    let mut second = engine.inner.store.subscribe_index_changes();
    // The next step takes the report, then the steered message.
    append(
        engine,
        session,
        Some(run),
        EventPayload::ProducerMessageAdmitted { message_id: report },
    );
    append(
        engine,
        session,
        Some(run),
        EventPayload::UserInputSubmitted {
            content: "look here\nand more".into(),
            client_input_id: None,
        },
    );
    assert_eq!(
        rows(&queue(engine, session)),
        [
            row(
                QueueItemKind::Plugin,
                InputDelivery::Queue,
                "a plugin's line"
            ),
            row(QueueItemKind::User, InputDelivery::Queue, "after the run"),
        ]
    );
    let told = |receiver: &mut tokio::sync::broadcast::Receiver<SessionsChangedNotification>| {
        let mut queues = Vec::new();
        while let Ok(change) = receiver.try_recv() {
            if let SessionsChangedNotification::Upserted { session: meta } = change
                && meta.session_id == session
            {
                queues.push(rows(&meta.queue));
            }
        }
        queues
    };
    let first = told(&mut first);
    assert_eq!(first.last(), Some(&rows(&queue(engine, session))));
    assert!(first.len() >= 2, "each change is told: {first:?}");
    assert_eq!(told(&mut second), first);
    fixture.engine.shutdown().await;
}

/// A held session, stopped or failing, lists the report that waits in the
/// hold and the user's queued message, the report first.
#[tokio::test]
async fn a_held_session_lists_what_waits_in_the_hold() {
    for reason in [
        HeldReason::Stopped {},
        HeldReason::Failing {
            failures: 3,
            error: None,
        },
    ] {
        let (fixture, selection) = custom_fixture();
        let engine = &fixture.engine;
        let session = engine.create_session(selection.clone()).unwrap().session_id;
        append(
            engine,
            session,
            None,
            EventPayload::AutomaticRunsHeld {
                reason: Open::Known(reason.clone()),
            },
        );
        queued(engine, session, &selection, "my next step");
        let report = accepted(
            engine,
            session,
            report_owner(),
            ProducerDeliveryMode::Steer,
            "Delegation completed: worker",
            "done",
        );
        let items = queue(engine, session);
        assert_eq!(
            rows(&items),
            [
                row(
                    QueueItemKind::SubagentReport,
                    InputDelivery::Steer,
                    "Delegation completed: worker"
                ),
                row(QueueItemKind::User, InputDelivery::Queue, "my next step"),
            ],
            "{reason:?}"
        );
        // A waiting message reads whole; it cannot be dismissed.
        assert_eq!(
            engine.read_queue_item(session, report).await.unwrap(),
            SessionQueueReadResult::Read {
                title: "Delegation completed: worker".to_owned(),
                content: "done".into(),
            }
        );
        assert!(
            engine
                .dismiss_queue_item(session, report, EventOrigin::new("client:test").unwrap())
                .await
                .is_err()
        );
        fixture.engine.shutdown().await;
    }
}

/// An idle session whose wake a retry's backoff delays shows when it
/// starts on every item; a running one shows no delay.
#[tokio::test]
async fn a_delayed_wake_shows_when_it_starts() {
    let (fixture, selection) = custom_fixture();
    let engine = &fixture.engine;
    let session = engine.create_session(selection.clone()).unwrap().session_id;
    accepted(
        engine,
        session,
        report_owner(),
        ProducerDeliveryMode::Steer,
        "Delegation completed: worker",
        "done",
    );
    queued(engine, session, &selection, "then this");
    let until = jiff::Timestamp::now() + jiff::SignedDuration::from_secs(30);
    assert!(engine.inner.store.record_wake_delay(session, Some(until)));
    let items = queue(engine, session);
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(|item| item.delayed_until == Some(until)));
    start_run(engine, session, &selection);
    assert!(
        queue(engine, session)
            .iter()
            .all(|item| item.delayed_until.is_none())
    );
    assert!(engine.inner.store.record_wake_delay(session, None));
    fixture.engine.shutdown().await;
}

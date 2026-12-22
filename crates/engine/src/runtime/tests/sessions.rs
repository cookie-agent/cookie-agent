use std::{collections::BTreeSet, fs, sync::Arc};

use cookie_agent_protocol::{
    AgentId, ClientRenameId, ClientRunId, EventPayload, EventSubscriptionMessage, ModelSelection,
    PermissionMode, RunSelection, RunStartParams, SessionTitle, SessionTitleChange,
};

use crate::EngineError;

use super::support::*;

#[tokio::test]
async fn direct_store_appends_share_the_subscription_handoff() {
    let (fixture, selection) = custom_fixture();
    let session = fixture.engine.create_session(selection).expect("session");
    let session_id = session.session_id;
    let cursor = session.last_event_seq;
    let gate = Arc::new(std::sync::Barrier::new(2));
    let writer_gate = Arc::clone(&gate);
    let writer_store = Arc::clone(&fixture.engine.inner.store);
    let writer = tokio::task::spawn_blocking(move || {
        writer_gate.wait();
        for index in 0..32 {
            writer_store
                .append(
                    session_id,
                    None,
                    cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
                    EventPayload::UserInputAdmitted {
                        content: format!("input {index}").into(),
                        client_input_id: None,
                    },
                )
                .expect("direct append");
        }
    });
    let store = Arc::clone(&fixture.engine.inner.store);
    let subscriber = tokio::task::spawn_blocking(move || {
        gate.wait();
        store
            .subscribe_events(session_id, Some(cursor), None, None, None)
            .expect("subscribe")
    });
    let (snapshot, live) = with_watchdog("subscription handoff", subscriber)
        .await
        .unwrap();
    let mut live = live.expect("an unlimited subscription is live");
    with_watchdog("direct writer", writer).await.unwrap();
    let mut events = snapshot.events;
    with_watchdog("direct append delivery", async {
        while events.len() < 32 {
            match live.recv().await.expect("live subscription") {
                EventSubscriptionMessage::Event { event } => events.push(event),
                EventSubscriptionMessage::Transient { .. } => {}
                EventSubscriptionMessage::Gap { .. } => panic!("unexpected gap"),
                EventSubscriptionMessage::Rewound { .. } => panic!("unexpected rewind"),
            }
        }
    })
    .await;
    for (index, event) in events.iter().enumerate() {
        assert_eq!(event.seq, cursor + index as u64 + 1);
        assert!(
            matches!(&event.payload, EventPayload::UserInputAdmitted { content: input, .. }
            if input == &format!("input {index}"))
        );
    }
    // Actor appends use the same publication path and must arrive exactly once.
    fixture
        .engine
        .append(
            session_id,
            None,
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::UserInputAdmitted {
                content: "actor append".into(),
                client_input_id: None,
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(with_watchdog("actor append delivery", live.recv()).await,
        Some(EventSubscriptionMessage::Event { event }) if event.seq == cursor + 33)
    );
    assert!(matches!(
        live.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn shutdown_is_idempotent_and_blocks_ownership_reacquisition() {
    let (fixture, selection) = custom_fixture();
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("session");
    fixture
        .engine
        .inner
        .store
        .persist_buffered_session(session.session_id)
        .expect("persist session");
    let retained = fixture.engine.clone();

    fixture.engine.shutdown().await;
    retained.shutdown().await;

    assert!(matches!(
        retained.ensure_session_owned(session.session_id),
        Err(EngineError::ActorStopped)
    ));
    assert!(matches!(
        retained.spawn_actor(session.session_id),
        Err(EngineError::ActorStopped)
    ));
    assert!(matches!(
        retained.create_session(selection),
        Err(EngineError::Session(
            crate::session::SessionError::StoreClosed
        ))
    ));
    assert!(!retained.inner.store.is_owned(session.session_id));
    assert!(!retained.actor_resident_for_test(session.session_id));

    let reopened = reopen_engine(&fixture);
    reopened
        .ensure_session_owned(session.session_id)
        .expect("new engine adopts released session");
    reopened.shutdown().await;
}

/// Ownership is the tree's, not the session's: while one engine holds a tree,
/// a second engine may write nothing in it — root or delegated child. Once the
/// holder is gone, adopting the child takes the tree, and the root then becomes
/// writable through its own adoption, without a second lock.
#[tokio::test]
async fn a_second_engine_writes_no_session_of_a_held_tree() {
    let (fixture, selection) = custom_fixture();
    let root = fixture
        .engine
        .create_session(selection)
        .expect("root session");
    let root_id = root.session_id;
    fixture
        .engine
        .inner
        .store
        .persist_buffered_session(root_id)
        .expect("persist root");
    let child = create_buffered_delegated_child(&fixture.engine, root_id);
    fixture
        .engine
        .inner
        .store
        .persist_buffered_session(child)
        .expect("persist child");

    let engine_b = reopen_engine(&fixture);
    for id in [child, root_id] {
        assert!(matches!(
            engine_b.ensure_session_owned(id),
            Err(EngineError::SessionOwnedByAnotherProcess(locked)) if locked == id
        ));
    }

    fixture.engine.shutdown().await;

    engine_b
        .ensure_session_owned(child)
        .expect("adopt the child of a released tree");
    assert!(engine_b.inner.store.is_owned(child));
    assert!(
        !engine_b.inner.store.is_owned(root_id),
        "taking the tree through a child does not adopt the root"
    );
    engine_b
        .ensure_session_owned(root_id)
        .expect("adopt the root of a tree this engine already holds");
    assert!(engine_b.inner.store.is_owned(root_id));
    engine_b.shutdown().await;
}

#[tokio::test]
async fn two_engines_share_a_data_dir_without_sharing_session_writers() {
    let (fixture, selection) = custom_fixture();
    let session_a = fixture
        .engine
        .create_session(selection.clone())
        .expect("engine A session");
    fixture
        .engine
        .inner
        .store
        .persist_buffered_session(session_a.session_id)
        .expect("persist engine A session");

    let engine_b = reopen_engine(&fixture);
    assert_eq!(
        engine_b
            .get_session(session_a.session_id)
            .expect("foreign snapshot")
            .session_id,
        session_a.session_id
    );
    assert!(matches!(
        engine_b.subscribe(session_a.session_id, None).await,
        Err(EngineError::SessionOwnedByAnotherProcess(id)) if id == session_a.session_id
    ));
    assert!(matches!(
        engine_b.resume(session_a.session_id).await,
        Err(EngineError::SessionOwnedByAnotherProcess(id)) if id == session_a.session_id
    ));

    let session_b = engine_b
        .create_session(selection)
        .expect("engine B session");
    engine_b
        .inner
        .store
        .persist_buffered_session(session_b.session_id)
        .expect("persist engine B session");
    assert!(matches!(
        fixture.engine.resume(session_b.session_id).await,
        Err(EngineError::SessionOwnedByAnotherProcess(id)) if id == session_b.session_id
    ));

    let barrier = Arc::new(std::sync::Barrier::new(3));
    let writers = [
        (fixture.engine.clone(), session_a.session_id, "engine-a"),
        (engine_b.clone(), session_b.session_id, "engine-b"),
    ]
    .map(|(engine, session_id, message)| {
        let barrier = Arc::clone(&barrier);
        std::thread::spawn(move || {
            barrier.wait();
            engine.inner.store.append(
                session_id,
                None,
                cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
                EventPayload::Diagnostic {
                    source: cookie_agent_protocol::DiagnosticSource::plugin("ownership-test")
                        .unwrap(),
                    kind: cookie_agent_protocol::PluginDiagnosticKind::HookBlocked.label(),
                    message: message.into(),
                    count: None,
                    detail: None,
                },
            )
        })
    });
    barrier.wait();
    for writer in writers {
        writer
            .join()
            .expect("ownership writer thread")
            .expect("owned append");
    }
    for (engine, session_id) in [
        (&fixture.engine, session_a.session_id),
        (&engine_b, session_b.session_id),
    ] {
        let events = engine
            .inner
            .store
            .get(session_id)
            .expect("owned projection")
            .log
            .event_snapshot();
        assert!(events.iter().all(|event| event.session_id == session_id));
        assert!(
            events
                .windows(2)
                .all(|events| events[1].seq == events[0].seq + 1)
        );
    }

    engine_b.shutdown().await;
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn session_metadata_tracks_log_tail_for_create_get_list_tree_and_append() {
    let (fixture, selection) = custom_fixture();
    let created = fixture
        .engine
        .create_session(selection.clone())
        .expect("create session");
    let creation_event = fixture
        .engine
        .inner
        .store
        .get(created.session_id)
        .expect("created projection")
        .log
        .last_event()
        .expect("creation event");
    assert_eq!(created.last_activity, creation_event.timestamp);
    assert_eq!(
        fixture
            .engine
            .get_session(created.session_id)
            .expect("get session")
            .last_activity,
        creation_event.timestamp
    );
    assert_eq!(
        fixture
            .engine
            .list_sessions()
            .into_iter()
            .find(|session| session.session_id == created.session_id)
            .expect("listed session")
            .last_activity,
        creation_event.timestamp
    );
    assert_eq!(
        fixture
            .engine
            .tree(created.session_id)
            .expect("session tree")
            .session
            .last_activity,
        creation_event.timestamp
    );

    fixture
        .engine
        .append_direct(
            created.session_id,
            None,
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::SessionTitleCommitted {
                input_through_seq: creation_event.seq,
                change: SessionTitleChange::UserSet {
                    title: SessionTitle::new("Latest activity").expect("title"),
                    client_rename_id: ClientRenameId::new("latest-activity").expect("rename ID"),
                },
            },
        )
        .expect("append event");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: created.session_id,
                client_run_id: ClientRunId::new("metadata-persist").expect("client run ID"),
                selection,
                content: "persist session".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("persist session");
    wait_for_session_not_running(&fixture.engine, created.session_id).await;
    let latest_event = fixture
        .engine
        .inner
        .store
        .get(created.session_id)
        .expect("updated projection")
        .log
        .last_event()
        .expect("latest event");
    assert_eq!(
        fixture
            .engine
            .get_session(created.session_id)
            .expect("updated session")
            .last_activity,
        latest_event.timestamp
    );
    assert_eq!(
        fixture
            .engine
            .list_sessions()
            .into_iter()
            .find(|session| session.session_id == created.session_id)
            .expect("updated listed session")
            .last_activity,
        latest_event.timestamp
    );
    assert_eq!(
        fixture
            .engine
            .tree(created.session_id)
            .expect("updated tree")
            .session
            .last_activity,
        latest_event.timestamp
    );

    let reopened = reopen_engine(&fixture);
    assert_eq!(
        reopened
            .get_session(created.session_id)
            .expect("replayed session")
            .last_activity,
        latest_event.timestamp
    );
}

#[tokio::test]
async fn unreadable_session_metadata_cache_is_rebuilt_from_events() {
    let (fixture, selection) = custom_fixture();
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("create session");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("metadata-cache-persist").expect("client run ID"),
                selection,
                content: "persist session".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("persist session");
    wait_for_session_not_running(&fixture.engine, session.session_id).await;
    let path = fixture.engine.inner.store.session_dir(session.session_id);
    let path = crate::session::meta_path(&path);
    let expected = fixture
        .engine
        .get_session(session.session_id)
        .expect("projected metadata");
    fs::write(&path, b"not a metadata cache").expect("write unreadable metadata cache");

    let reopened = crate::session::SessionStore::open(
        &fixture._directory.path().join("data"),
        fixture._directory.path(),
    )
    .expect("unreadable cache is rebuildable");
    let rebuilt = reopened
        .get(session.session_id)
        .expect("rebuilt session metadata")
        .metadata();
    assert_eq!(rebuilt.session_id, expected.session_id);
    assert_eq!(rebuilt.last_event_seq, expected.last_event_seq);
    assert_eq!(rebuilt.status, expected.status);
}

#[tokio::test]
async fn empty_session_is_live_only_and_disappears_on_restart_without_artifacts() {
    let (fixture, selection) = custom_fixture();
    let session = fixture
        .engine
        .create_session(selection)
        .expect("create session");
    let session_dir = fixture.engine.inner.store.session_dir(session.session_id);

    assert!(!session_dir.exists());
    assert!(
        fixture
            .engine
            .list_sessions()
            .iter()
            .any(|listed| listed.session_id == session.session_id)
    );
    fixture
        .engine
        .set_permission_mode(
            session.session_id,
            PermissionMode::Ask,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("set memory-only permission mode");
    fixture
        .engine
        .append_direct(
            session.session_id,
            None,
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::SessionTitleCommitted {
                input_through_seq: 1,
                change: SessionTitleChange::UserSet {
                    title: SessionTitle::new("Memory-only title").expect("title"),
                    client_rename_id: ClientRenameId::new("memory-only-title").expect("rename ID"),
                },
            },
        )
        .expect("append memory-only title");
    assert!(!session_dir.exists());

    let reopened = reopen_engine(&fixture);
    assert!(
        !reopened
            .list_sessions()
            .iter()
            .any(|listed| listed.session_id == session.session_id)
    );
    assert!(reopened.get_session(session.session_id).is_err());
    assert!(!session_dir.exists());
}

#[tokio::test]
async fn list_sessions_returns_only_root_sessions() {
    let (fixture, selection) = custom_fixture();
    let parent = fixture
        .engine
        .create_session(selection.clone())
        .expect("root session");
    let sibling = fixture
        .engine
        .create_session(selection)
        .expect("second root session");
    let child = create_buffered_delegated_child(&fixture.engine, parent.session_id);

    assert_eq!(
        fixture
            .engine
            .list_sessions()
            .into_iter()
            .map(|session| session.session_id)
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([parent.session_id, sibling.session_id])
    );
    assert!(
        fixture
            .engine
            .inner
            .store
            .tree_summaries(parent.session_id)
            .expect("parent tree")
            .iter()
            .any(|summary| summary.meta.session_id == child)
    );

    // Filtering happens at the listing boundary only: the delegated child
    // stays resident and addressable through the per-session APIs.
    assert!(fixture.engine.inner.store.is_resident(child));
    let fetched = fixture
        .engine
        .get_session(child)
        .expect("delegated child stays addressable");
    assert_eq!(fetched.session_id, child);
    assert!(matches!(
        fetched.origin,
        cookie_agent_protocol::SessionOrigin::Delegated { .. }
    ));
    assert!(fixture.engine.tree(parent.session_id).is_ok());
}

#[tokio::test]
async fn first_user_message_flushes_complete_ordered_buffer_and_replays_exactly() {
    let (fixture, selection) = custom_fixture();
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("create session");
    let session_dir = fixture.engine.inner.store.session_dir(session.session_id);
    assert!(!session_dir.exists());

    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("first-persist").expect("client run ID"),
                selection,
                content: "first user message".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("start run");

    assert!(crate::session::meta_path(&session_dir).is_file());
    assert!(session_dir.join("events.jsonl").is_file());
    wait_for_session_not_running(&fixture.engine, session.session_id).await;

    let memory_events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("live session")
        .log
        .events();
    let disk_events =
        crate::events::load_whole_records(&session_dir.join("events.jsonl")).expect("disk events");
    assert_eq!(disk_events, memory_events);
    assert!(matches!(
        disk_events[0].payload,
        EventPayload::SessionCreated { .. }
    ));
    for attachment in &disk_events[1..3] {
        assert!(matches!(
            attachment.payload,
            EventPayload::RuntimeAttached { .. }
        ));
    }
    assert!(matches!(
        disk_events[3].payload,
        EventPayload::RunStarted { .. }
    ));
    // The input is recorded right after the run starts; the agent names no
    // memory rule, so its root run takes the default and records a memory
    // snapshot after it, and then the prompt the session's first run
    // composed, before its first request.
    assert!(matches!(
        disk_events[4].payload,
        EventPayload::UserInputSubmitted { .. }
    ));
    assert!(matches!(
        disk_events[5].payload,
        EventPayload::MemoryLoaded { .. }
    ));
    assert!(matches!(
        disk_events[6].payload,
        EventPayload::SystemPromptComposed { .. }
    ));
    assert!(
        disk_events
            .iter()
            .enumerate()
            .all(|(index, event)| event.seq == index as u64 + 1)
    );

    let reopened = reopen_engine(&fixture);
    assert_eq!(
        reopened
            .inner
            .store
            .get(session.session_id)
            .expect("replayed session")
            .log
            .events(),
        memory_events
    );
}

#[test]
fn empty_startup_is_coherent_and_rejects_fabricated_sessions() {
    let fixture = fixture();
    let snapshot = fixture
        .engine
        .runtime_snapshot()
        .expect("runtime snapshot")
        .snapshot;
    assert!(snapshot.providers.is_empty());
    assert!(snapshot.models.is_empty());
    assert_eq!(
        snapshot
            .agents
            .iter()
            .filter(|agent| agent.mode == cookie_agent_protocol::AgentMode::Internal)
            .count(),
        3
    );
    assert!(!snapshot.agents.iter().any(|agent| agent.runnable_as_root));
    let selection = RunSelection {
        agent: AgentId::new("primary").expect("agent ID"),
        model: ModelSelection {
            model: "openai/model".parse().expect("model key"),
            variant: None,
        },
        preset: None,
        acp_runtime: None,
    };
    assert!(matches!(
        fixture.engine.create_session(selection),
        Err(EngineError::NoRunnableModel)
    ));
}

#[tokio::test]
async fn session_meta_tracks_user_initiated_activity_only() {
    let body = "data: {\"choices\":[{\"delta\":{\"content\":\"done\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
    let (endpoint, _captured, _reached, _release) =
        scripted_server_with_delayed_response(vec![body.to_owned()], usize::MAX).await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("session");
    assert_eq!(session.last_agent_activity, None);
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("activity-run").expect("client run ID"),
                selection,
                content: "do the thing".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("run");
    wait_for_session_not_running(&fixture.engine, session.session_id).await;
    let projection = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("projection");
    let submitted = projection
        .log
        .event_snapshot()
        .iter()
        .find(|event| matches!(event.payload, EventPayload::UserInputSubmitted { .. }))
        .map(|event| event.timestamp)
        .expect("submission");
    // The model's output and the run's completion come later but are not
    // user-initiated, so only the submission counts.
    assert_eq!(projection.meta.last_agent_activity, Some(submitted));
    assert!(projection.meta.last_activity > submitted);
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn revert_truncates_closes_cut_runs_and_rewinds_live_tails() {
    let response = |text: &str| {
        format!(
            "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{text}\"}},\"finish_reason\":null}}]}}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n"
        )
    };
    let (endpoint, _captured, _reached, _release) = scripted_server_with_delayed_response(
        vec![response("first"), response("second"), response("third")],
        usize::MAX,
    )
    .await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let session_id = fixture
        .engine
        .create_session(selection.clone())
        .expect("session")
        .session_id;
    let origin = || cookie_agent_protocol::EventOrigin::new("client:test").unwrap();
    for (run, input) in [
        ("revert-cut-first", "first input"),
        ("revert-cut-second", "second input"),
    ] {
        fixture
            .engine
            .start_run(
                RunStartParams {
                    reset_fallback: false,
                    session: session_id,
                    client_run_id: ClientRunId::new(run).expect("client run ID"),
                    selection: selection.clone(),
                    content: input.into(),
                },
                origin(),
            )
            .await
            .expect("run");
        wait_for_session_not_running(&fixture.engine, session_id).await;
    }
    let log = || {
        fixture
            .engine
            .inner
            .store
            .get(session_id)
            .expect("projection")
            .log
            .clone()
    };
    let message = log()
        .event_snapshot()
        .iter()
        .find(|event| {
            matches!(&event.payload, EventPayload::UserInputSubmitted { content: input, .. } if input == "second input")
        })
        .cloned()
        .expect("second message");
    let run_start = log()
        .event_snapshot()
        .iter()
        .find(|event| event.seq == message.seq - 1)
        .cloned()
        .expect("event before the message");
    assert!(matches!(run_start.payload, EventPayload::RunStarted { .. }));
    let (_, mut live) = fixture
        .engine
        .subscribe(session_id, None)
        .await
        .expect("live tail");

    // Cutting right after the message leaves its run open with content: the
    // revert closes it.
    fixture
        .engine
        .revert_session(session_id, message.seq, origin(), None)
        .await
        .expect("revert inside the run");
    let tail = log().event_snapshot().last().cloned().expect("tip");
    assert_eq!(tail.seq, message.seq + 1);
    assert_eq!(tail.run_id, message.run_id);
    assert!(matches!(
        &tail.payload,
        EventPayload::RunFinished { outcome: cookie_agent_protocol::Open::Known(cookie_agent_protocol::RunOutcome::Interrupted { reason: Some(reason) }) } if reason.as_str() == "session reverted"
    ));
    assert!(
        fixture.engine.inner.store.get(session_id).unwrap().status
            != cookie_agent_protocol::SessionStatus::Running
    );

    // Reverting to just before the message (the TUI's target) also drops the
    // run start the cut would leave empty.
    let reverted = fixture
        .engine
        .revert_session(session_id, message.seq - 1, origin(), None)
        .await
        .expect("revert before the message");
    let cut = run_start.seq - 1;
    assert_eq!(log().physical_tip_seq(), cut);
    assert_eq!(reverted.session.last_event_seq, cut);
    let on_disk = fs::read_to_string(log().path()).expect("log file");
    assert_eq!(on_disk.lines().count() as u64, cut);

    let mut rewinds = Vec::new();
    while let Ok(message) = live.try_recv() {
        if let EventSubscriptionMessage::Rewound { through_seq, .. } = message {
            rewinds.push(through_seq);
        }
    }
    assert_eq!(rewinds, vec![message.seq, cut]);

    // A reader whose cursor event was cut is told to start over; one whose
    // cursor survived is served normally.
    let (stale, stale_tail) = fixture
        .engine
        .inner
        .store
        .subscribe_events(
            session_id,
            Some(message.seq),
            Some(message.timestamp),
            None,
            None,
        )
        .expect("stale subscribe");
    assert!(stale.stale_cursor && stale.events.is_empty() && stale_tail.is_none());
    let kept = log().last_event().expect("kept tip");
    let (fresh, _) = fixture
        .engine
        .inner
        .store
        .subscribe_events(session_id, Some(kept.seq), Some(kept.timestamp), None, None)
        .expect("fresh subscribe");
    assert!(!fresh.stale_cursor);

    // The next run reuses the freed sequences.
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session_id,
                client_run_id: ClientRunId::new("revert-cut-third").expect("client run ID"),
                selection,
                content: "third input".into(),
            },
            origin(),
        )
        .await
        .expect("third run");
    wait_for_session_not_running(&fixture.engine, session_id).await;
    let reused = log()
        .event_snapshot()
        .iter()
        .find(|event| event.seq == run_start.seq)
        .cloned()
        .expect("reused sequence");
    assert!(matches!(reused.payload, EventPayload::RunStarted { .. }));
    assert_ne!(reused.timestamp, run_start.timestamp);
    let (stale, _) = fixture
        .engine
        .inner
        .store
        .subscribe_events(
            session_id,
            Some(run_start.seq),
            Some(run_start.timestamp),
            None,
            None,
        )
        .expect("reused cursor subscribe");
    assert!(
        stale.stale_cursor,
        "a reused sequence is still a stale cursor"
    );
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn revert_and_fork_preserve_prefix_context_replay_and_independence() {
    let response = |text: &str| {
        format!(
            "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{text}\"}},\"finish_reason\":null}}]}}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n"
        )
    };
    let (endpoint, captured, second_request_reached, release_second) =
        scripted_server_with_delayed_response(
            vec![
                response("first answer"),
                response("second answer"),
                response("branch answer"),
            ],
            1,
        )
        .await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("source session");

    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("revert-first").expect("client run ID"),
                selection: selection.clone(),
                content: "first input".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("first run");
    wait_for_session_not_running(&fixture.engine, session.session_id).await;
    let (artifact, digest) = fixture
        .engine
        .inner
        .artifacts
        .retain(session.session_id, b"fork-shared-artifact")
        .expect("retain shared artifact");
    assert_eq!(artifact.uri, format!("artifact://sha256/{digest}"));
    assert!(
        fixture
            .engine
            .inner
            .artifacts
            .open_existing(session.session_id, &digest)
            .expect("resolve shared artifact")
            .is_some()
    );
    // A record names it, so the source owns it and the fork, which keeps
    // that record, shares it. A diagnostic reaches no model request.
    fixture
        .engine
        .append(
            session.session_id,
            None,
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::Diagnostic {
                source: cookie_agent_protocol::DiagnosticSource::engine("test").expect("source"),
                kind: cookie_agent_protocol::DiagnosticKind::new("artifact").expect("kind"),
                message: format!("kept {}", artifact.uri),
                count: None,
                detail: None,
            },
        )
        .await
        .expect("a record naming the artifact");
    let through_seq = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("first projection")
        .log
        .event_snapshot()
        .last()
        .expect("first tip")
        .seq;

    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("revert-second").expect("client run ID"),
                selection: selection.clone(),
                content: "second input must disappear".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("second run");
    second_request_reached
        .await
        .expect("second request reached");
    assert!(matches!(
        fixture
            .engine
            .revert_session(session.session_id, through_seq, cookie_agent_protocol::EventOrigin::new("client:test").unwrap(), None)
            .await,
        Err(EngineError::SessionRunning(id)) if id == session.session_id
    ));
    let fork = fixture
        .engine
        .fork_session(
            session.session_id,
            through_seq,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
            None,
        )
        .await
        .expect("fork active source");
    let source_prefix = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("source prefix")
        .log
        .event_snapshot()
        .iter()
        .filter(|event| event.seq <= through_seq)
        .cloned()
        .collect::<Vec<_>>();
    let fork_physical = fixture
        .engine
        .inner
        .store
        .get(fork.session)
        .expect("fork projection")
        .log
        .event_snapshot();
    // The prefix ends between runs, so the fork closes nothing: it adds only
    // its title.
    assert_eq!(fork_physical.len(), source_prefix.len() + 1);
    for (source_event, fork_event) in source_prefix.iter().zip(fork_physical.iter()) {
        assert_eq!(fork_event.session_id, fork.session);
        assert_eq!(fork_event.engine_version, source_event.engine_version);
        assert_eq!(fork_event.run_id, source_event.run_id);
        assert_eq!(fork_event.seq, source_event.seq);
        assert_eq!(fork_event.timestamp, source_event.timestamp);
        assert_eq!(fork_event.payload, source_event.payload);
    }
    assert!(matches!(
        fork_physical[source_prefix.len()].payload,
        EventPayload::SessionTitleCommitted { .. }
    ));
    release_second.notify_one();
    wait_for_session_not_running(&fixture.engine, session.session_id).await;

    let reverted = fixture
        .engine
        .revert_session(
            session.session_id,
            through_seq,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
            None,
        )
        .await
        .expect("revert completed source");
    // A revert removes what follows its target and leaves no marker.
    let first_revert_event = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("reverted source")
        .log
        .event_snapshot()
        .last()
        .expect("revert tip")
        .clone();
    assert_eq!(first_revert_event.seq, through_seq);
    assert_eq!(reverted.session.last_event_seq, through_seq);
    assert_eq!(reverted.session.last_activity, first_revert_event.timestamp);
    let first_revert_tip = first_revert_event.seq;
    fixture
        .engine
        .rename_session(
            cookie_agent_protocol::SessionRenameParams {
                session: session.session_id,
                client_rename_id: ClientRenameId::new("branch-title").expect("rename ID"),
                change: cookie_agent_protocol::SessionRenameChange::Set {
                    title: SessionTitle::new("temporary branch").expect("title"),
                },
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("branch title");
    fixture
        .engine
        .revert_session(
            session.session_id,
            first_revert_tip,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
            None,
        )
        .await
        .expect("stacked revert");
    let fork_after_revert = fixture
        .engine
        .fork_session(
            session.session_id,
            through_seq,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
            None,
        )
        .await
        .expect("fork reverted source at original boundary");
    let first_fork_prefix = fixture
        .engine
        .inner
        .store
        .get(fork.session)
        .expect("first fork")
        .log
        .event_snapshot()
        .iter()
        .filter(|event| event.seq <= through_seq)
        .cloned()
        .collect::<Vec<_>>();
    let reverted_fork_prefix = fixture
        .engine
        .inner
        .store
        .get(fork_after_revert.session)
        .expect("fork after revert")
        .log
        .event_snapshot()
        .iter()
        .filter(|event| event.seq <= through_seq)
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(first_fork_prefix.len(), reverted_fork_prefix.len());
    for (first, second) in first_fork_prefix.iter().zip(&reverted_fork_prefix) {
        assert_eq!(first.engine_version, second.engine_version);
        assert_eq!(first.run_id, second.run_id);
        assert_eq!(first.seq, second.seq);
        assert_eq!(first.timestamp, second.timestamp);
        assert_eq!(first.payload, second.payload);
    }
    let visible = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("stacked projection")
        .log
        .events();
    assert!(visible.iter().all(|event| !matches!(
        &event.payload,
        EventPayload::UserInputSubmitted { content: input, .. } if input == "second input must disappear"
    )));

    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("revert-branch").expect("client run ID"),
                selection,
                content: "branch input".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("branch run");
    wait_for_session_not_running(&fixture.engine, session.session_id).await;
    let requests = with_watchdog("captured fixture completion", captured)
        .await
        .expect("scripted requests");
    assert_eq!(requests.len(), 3);
    assert!(requests[2].contains("first input"));
    assert!(requests[2].contains("branch input"));
    assert!(!requests[2].contains("second input must disappear"));

    let source_tip_before_fork_rename = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("source")
        .log
        .event_snapshot()
        .len();
    let fork_meta = fixture.engine.get_session(fork.session).expect("fork meta");
    assert!(
        fork_meta
            .title
            .is_some_and(|title| title.as_str().ends_with(" (fork)"))
    );
    fixture
        .engine
        .rename_session(
            cookie_agent_protocol::SessionRenameParams {
                session: fork.session,
                client_rename_id: ClientRenameId::new("fork-independent").expect("rename ID"),
                change: cookie_agent_protocol::SessionRenameChange::Set {
                    title: SessionTitle::new("independent fork").expect("title"),
                },
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("rename fork");
    assert_eq!(
        fixture
            .engine
            .inner
            .store
            .get(session.session_id)
            .expect("unchanged source")
            .log
            .event_snapshot()
            .len(),
        source_tip_before_fork_rename
    );

    fixture.engine.shutdown().await;
    let reopened = reopen_engine(&fixture);
    assert!(
        reopened
            .inner
            .artifacts
            .open_existing(session.session_id, &digest)
            .expect("resolve shared artifact after restart")
            .is_some()
    );
    let reopened_visible = reopened
        .inner
        .store
        .get(session.session_id)
        .expect("reopened source")
        .log
        .events();
    let reopened_physical_tip = reopened
        .inner
        .store
        .get(session.session_id)
        .expect("reopened physical source")
        .log
        .event_snapshot()
        .last()
        .expect("reopened physical tip")
        .clone();
    let reopened_meta = reopened
        .get_session(session.session_id)
        .expect("reopened source metadata");
    assert_eq!(reopened_meta.last_event_seq, reopened_physical_tip.seq);
    assert_eq!(reopened_meta.last_activity, reopened_physical_tip.timestamp);
    assert!(reopened_visible.iter().any(|event| matches!(
        &event.payload,
        EventPayload::UserInputSubmitted { content: input, .. } if input == "branch input"
    )));
    assert!(reopened_visible.iter().all(|event| !matches!(
        &event.payload,
        EventPayload::UserInputSubmitted { content: input, .. } if input == "second input must disappear"
    )));
    assert_eq!(
        reopened
            .get_session(fork.session)
            .expect("reopened fork")
            .title
            .expect("fork title")
            .as_str(),
        "independent fork"
    );
    reopened.shutdown().await;
}

fn append_inputs(
    engine: &crate::Engine,
    session_id: cookie_agent_protocol::SessionId,
    count: usize,
) {
    for index in 0..count {
        engine
            .inner
            .store
            .append(
                session_id,
                None,
                cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
                EventPayload::UserInputAdmitted {
                    content: format!("input {index}").into(),
                    client_input_id: None,
                },
            )
            .expect("direct append");
    }
}

fn seqs(events: &[Arc<cookie_agent_protocol::StoredEvent>]) -> Vec<u64> {
    events.iter().map(|event| event.seq).collect()
}

#[tokio::test]
async fn a_paged_subscription_goes_live_only_on_its_final_page() {
    let (fixture, selection) = custom_fixture();
    let session = fixture.engine.create_session(selection).expect("session");
    let session_id = session.session_id;
    append_inputs(&fixture.engine, session_id, 10);
    let (full, _) = fixture
        .engine
        .subscribe(session_id, None)
        .await
        .expect("full replay");

    let limit = std::num::NonZeroU32::new(4).unwrap();
    let mut cursor = None;
    let mut paged = Vec::new();
    let mut live = loop {
        let (page, receiver) = fixture
            .engine
            .subscribe_page(session_id, cursor, None, Some(limit), None)
            .await
            .expect("page");
        assert!(page.events.len() <= 4);
        cursor = page.events.last().map(|event| event.seq).or(cursor);
        paged.extend(page.events);
        if !page.has_more {
            break receiver.expect("the final page is live");
        }
        assert!(receiver.is_none(), "a non-final page registers no tail");
    };
    assert_eq!(seqs(&paged), seqs(&full.events));

    append_inputs(&fixture.engine, session_id, 1);
    assert!(matches!(
        with_watchdog("live after final page", live.recv()).await,
        Some(EventSubscriptionMessage::Event { event })
            if Some(event.seq) == cursor.map(|cursor| cursor + 1)
    ));
}

#[tokio::test]
async fn replay_pages_stop_at_their_byte_budget_but_always_make_progress() {
    // Sizes in eighths of the page budget.
    let unit = crate::events::REPLAY_PAGE_MAX_BYTES / 8;
    let (fixture, selection) = custom_fixture();
    let session = fixture.engine.create_session(selection).expect("session");
    let session_id = session.session_id;
    for size in [3 * unit, 3 * unit, 3 * unit, 10 * unit, 2 * unit] {
        fixture
            .engine
            .inner
            .store
            .append(
                session_id,
                None,
                cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
                EventPayload::UserInputAdmitted {
                    content: "x".repeat(size).into(),
                    client_input_id: None,
                },
            )
            .expect("direct append");
    }
    let (full, _) = fixture
        .engine
        .subscribe(session_id, None)
        .await
        .expect("full replay");
    assert!(!full.has_more, "an unlimited replay is never cut by size");

    let limit = std::num::NonZeroU32::new(2_000).unwrap();
    let mut cursor = None;
    let mut pages = Vec::new();
    loop {
        let (page, _) = fixture
            .engine
            .subscribe_page(session_id, cursor, None, Some(limit), None)
            .await
            .expect("page");
        assert!(!page.events.is_empty(), "every page makes progress");
        cursor = page.events.last().map(|event| event.seq);
        let has_more = page.has_more;
        pages.push(page.events);
        if !has_more {
            break;
        }
    }
    let bytes = |events: &[Arc<cookie_agent_protocol::StoredEvent>]| {
        serde_json::to_vec(events).expect("page serializes").len()
    };
    for page in &pages {
        assert!(
            page.len() == 1 || bytes(page) <= crate::events::REPLAY_PAGE_MAX_BYTES,
            "a page of {} events holds {} bytes",
            page.len(),
            bytes(page)
        );
    }
    let sizes = pages
        .iter()
        .map(|page| {
            page.iter()
                .filter_map(|event| match &event.payload {
                    EventPayload::UserInputAdmitted { content: input, .. } => {
                        Some(input.as_plain_text().len() / unit)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    // Two inputs of three eighths fit a page, a third does not, and the one
    // over the budget travels alone.
    assert_eq!(sizes, [vec![3, 3], vec![3], vec![10], vec![2]]);
    assert_eq!(seqs(&pages.concat()), seqs(&full.events));
}

#[tokio::test]
async fn paging_a_foreign_log_parses_it_once_until_it_changes() {
    let (fixture, selection) = custom_fixture();
    let session = fixture.engine.create_session(selection).expect("session");
    let session_id = session.session_id;
    append_inputs(&fixture.engine, session_id, 10);
    fixture
        .engine
        .inner
        .store
        .persist_buffered_session(session_id)
        .expect("persist session");
    let (full, _) = fixture
        .engine
        .subscribe(session_id, None)
        .await
        .expect("full replay");

    let foreign = reopen_engine(&fixture);
    assert!(matches!(
        foreign.subscribe_page(session_id, None, None, None, None).await,
        Err(EngineError::SessionOwnedByAnotherProcess(id)) if id == session_id
    ));
    let limit = std::num::NonZeroU32::new(4).unwrap();
    let first = foreign
        .snapshot_events(session_id, None, None, Some(limit))
        .expect("first page");
    assert!(first.has_more);
    let opens = foreign.inner.store.log_open_count(session_id);
    let mut cursor = first.events.last().map(|event| event.seq);
    let mut paged = first.events;
    loop {
        let page = foreign
            .snapshot_events(session_id, cursor, None, Some(limit))
            .expect("page");
        cursor = page.events.last().map(|event| event.seq).or(cursor);
        paged.extend(page.events);
        if !page.has_more {
            break;
        }
    }
    assert_eq!(seqs(&paged), seqs(&full.events));
    assert_eq!(
        foreign.inner.store.log_open_count(session_id),
        opens,
        "later pages reuse the parsed log"
    );

    // An append by the owner changes the file, so the next page reads it again.
    append_inputs(&fixture.engine, session_id, 1);
    let tail = foreign
        .snapshot_events(session_id, cursor, None, Some(limit))
        .expect("tail page");
    assert_eq!(seqs(&tail.events), vec![cursor.unwrap() + 1]);
    assert_eq!(foreign.inner.store.log_open_count(session_id), opens + 1);
}

/// History paging and renames touch nothing producer reconciliation reads, so
/// the actor skips the pass (and its full-log goal fold) after them; any other
/// command still reconciles.
#[tokio::test]
async fn paging_and_renames_skip_producer_reconciliation() {
    let (fixture, selection) = custom_fixture();
    let session_id = fixture
        .engine
        .create_session(selection)
        .expect("session")
        .session_id;
    let reconciles = || {
        fixture
            .engine
            .inner
            .test_hooks
            .producer_reconciles
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    // An actor reconciles after it replies; a no-op behind that work is the
    // point where every earlier command's pass has been counted.
    let settled = || async {
        fixture
            .engine
            .on_actor_unreconciled(session_id, |_| Ok(()))
            .await
            .expect("actor barrier");
    };
    settled().await;
    let before = reconciles();

    fixture
        .engine
        .subscribe_page(session_id, None, None, std::num::NonZeroU32::new(1), None)
        .await
        .expect("history page");
    fixture
        .engine
        .rename_session(
            cookie_agent_protocol::SessionRenameParams {
                session: session_id,
                client_rename_id: ClientRenameId::new("no-reconcile").expect("rename ID"),
                change: cookie_agent_protocol::SessionRenameChange::Set {
                    title: SessionTitle::new("renamed").expect("title"),
                },
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("rename");
    settled().await;
    assert_eq!(reconciles(), before, "paging and renames do not reconcile");

    fixture.engine.resume(session_id).await.expect("resume");
    settled().await;
    assert_eq!(reconciles(), before + 1, "other commands still reconcile");
}

/// A reader re-subscribing a session it already follows (a reselected view,
/// a recovery replay) must not end up with two tails: live-only output has no
/// sequence to drop a copy by.
#[tokio::test]
async fn a_tail_owner_holds_one_live_tail_per_session() {
    let (fixture, selection) = custom_fixture();
    let session_id = fixture
        .engine
        .create_session(selection)
        .expect("session")
        .session_id;
    let store = Arc::clone(&fixture.engine.inner.store);
    let owner = crate::TailOwner(7);
    let tail = |owner| {
        let engine = fixture.engine.clone();
        async move {
            engine
                .subscribe_page(session_id, None, None, None, owner)
                .await
                .expect("subscribe")
                .1
                .expect("an unlimited subscription is live")
        }
    };
    let mut replaced = tail(Some(owner)).await;
    let mut other_owner = tail(Some(crate::TailOwner(8))).await;
    let mut unowned = tail(None).await;
    let append = |input: &str| {
        store
            .append(
                session_id,
                None,
                cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
                EventPayload::UserInputAdmitted {
                    content: input.into(),
                    client_input_id: None,
                },
            )
            .expect("append")
            .seq
    };
    let before = append("before");
    let mut replacement = tail(Some(owner)).await;
    store
        .publish_transient(
            session_id,
            Some(cookie_agent_protocol::RunId::new_v7()),
            EventPayload::TextDelta {
                attempt_id: cookie_agent_protocol::AttemptId::new_v7(),
                text: "live".into(),
            },
        )
        .expect("a durable event to follow");
    let after = append("after");

    let drain = |receiver: &mut tokio::sync::mpsc::Receiver<EventSubscriptionMessage>| {
        let mut seen = Vec::new();
        while let Ok(message) = receiver.try_recv() {
            seen.push(match message {
                EventSubscriptionMessage::Event { event } => format!("event {}", event.seq),
                EventSubscriptionMessage::Transient { event } => {
                    format!("transient after {}", event.after_seq)
                }
                EventSubscriptionMessage::Gap { .. } => "gap".into(),
                EventSubscriptionMessage::Rewound { .. } => "rewound".into(),
            });
        }
        seen
    };
    // The replaced tail keeps what it was sent before the replacement and
    // then ends; everything later reaches the owner exactly once.
    assert_eq!(drain(&mut replaced), [format!("event {before}")]);
    assert!(replaced.is_closed());
    assert_eq!(
        drain(&mut replacement),
        [
            format!("transient after {before}"),
            format!("event {after}")
        ]
    );
    let everything = [
        format!("event {before}"),
        format!("transient after {before}"),
        format!("event {after}"),
    ];
    assert_eq!(drain(&mut other_owner), everything);
    assert_eq!(drain(&mut unowned), everything);
}

/// A log holding a state event of a type this build does not know opens for
/// viewing, and every request that would append to it is refused before it
/// starts.
#[tokio::test]
async fn a_session_with_an_unknown_state_event_is_render_only() {
    let (fixture, selection) = custom_fixture();
    let session_id = fixture
        .engine
        .create_session(selection.clone())
        .expect("session")
        .session_id;
    fixture
        .engine
        .inner
        .store
        .persist_buffered_session(session_id)
        .expect("persist the session");
    let log = fixture.engine.inner.store.log(session_id).expect("log");
    let path = log.path().to_owned();
    let tip = log.event_snapshot().last().expect("tip").clone();
    drop(log);
    fixture.engine.shutdown().await;
    let mut future = serde_json::to_value(&*tip).expect("tip JSON");
    future["seq"] = serde_json::json!(tip.seq + 1);
    future["payload"] = serde_json::json!({"type": "future_state", "value": 1});
    let mut contents = fs::read_to_string(&path).expect("read log");
    contents.push_str(&serde_json::to_string(&future).expect("future line"));
    contents.push('\n');
    fs::write(&path, contents).expect("write log");

    let engine = reopen_engine_parts(&fixture._directory, &fixture.config, &fixture.manager);
    let render_only = |error: EngineError| {
        assert!(
            matches!(
                &error,
                EngineError::Event(crate::events::EventLogError::RequiresNewerEngine {
                    event: Some(event),
                    ..
                }) if event == "future_state"
            ),
            "{error:?}"
        );
    };
    // It is adopted without the repairs a restart would append.
    engine
        .ensure_session_owned(session_id)
        .expect("a render-only session can be owned");
    let (snapshot, _live) = engine
        .subscribe(session_id, None)
        .await
        .expect("a render-only session can be followed");
    assert_eq!(snapshot.events.len(), tip.seq as usize);
    render_only(
        engine
            .start_run(
                RunStartParams {
                    reset_fallback: false,
                    session: session_id,
                    client_run_id: ClientRunId::new("render-only").unwrap(),
                    selection,
                    content: "hello".into(),
                },
                cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
            )
            .await
            .expect_err("no run starts"),
    );
    render_only(
        engine
            .revert_session(
                session_id,
                1,
                cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
                None,
            )
            .await
            .expect_err("no revert"),
    );
    render_only(
        engine
            .fork_session(
                session_id,
                1,
                cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
                None,
            )
            .await
            .expect_err("no fork"),
    );
    render_only(
        engine
            .compact_session(
                session_id,
                None,
                cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
            )
            .await
            .expect_err("no compaction"),
    );
    engine.shutdown().await;
}

#[tokio::test]
async fn a_tail_subscription_answers_the_newest_events_and_goes_live() {
    let (fixture, selection) = custom_fixture();
    let session = fixture.engine.create_session(selection).expect("session");
    let session_id = session.session_id;
    for index in 0..8 {
        fixture
            .engine
            .inner
            .store
            .append(
                session_id,
                None,
                cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
                EventPayload::Diagnostic {
                    source: cookie_agent_protocol::DiagnosticSource::engine("test")
                        .expect("source"),
                    kind: cookie_agent_protocol::DiagnosticKind::new("filler").expect("kind"),
                    message: format!("{index} {}", "x".repeat(1_000)),
                    count: None,
                    detail: None,
                },
            )
            .expect("direct append");
    }
    let (full, _) = fixture
        .engine
        .subscribe(session_id, None)
        .await
        .expect("full replay");
    let tip = full.events.last().unwrap().seq;

    let (tail, receiver) = fixture
        .engine
        .subscribe_tail(
            session_id,
            cookie_agent_protocol::EventsView::Display,
            2_500,
            None,
        )
        .await
        .expect("tail");
    let mut live = receiver.expect("an owned session goes live");
    let window = tail.window.clone().expect("a tail answer has a window");
    // No run fits the budget: the log's start, a gap, and its newest
    // events.
    assert_eq!(window.older_cursor, None);
    let gap = window.gap.expect("the history does not fit");
    assert_eq!(tail.events.first().unwrap().seq, 1);
    assert_eq!(tail.events.last().unwrap().seq, tip);
    assert!(tail.events.len() < full.events.len());

    // Header modes must describe the same page; compare the routed result
    // against the original prefix reader in both views.
    let log = fixture.engine.inner.store.readable_log(session_id).unwrap();
    for view in [
        cookie_agent_protocol::EventsView::Display,
        cookie_agent_protocol::EventsView::Full,
    ] {
        let prefix = log
            .history_range(..gap.before_seq)
            .unwrap()
            .older_page(view, 2_500, true)
            .unwrap();
        use cookie_agent_protocol::PageHeader;
        for header in [PageHeader::Full, PageHeader::Delta, PageHeader::None] {
            let page = fixture
                .engine
                .events_page(cookie_agent_protocol::EventsPageParams {
                    session: session_id,
                    before: gap.before_seq,
                    view,
                    max_bytes: std::num::NonZeroU32::new(2_500),
                    header,
                })
                .expect("an older page");
            assert_eq!(page.events, prefix.window.events);
            assert_eq!(page.cut, prefix.window.cut);
            assert_eq!(page.older_cursor, prefix.window.older_cursor);
            assert_eq!(
                page.header,
                match header {
                    PageHeader::Full => prefix.window.header.clone(),
                    PageHeader::Delta => cookie_agent_protocol::display_view::header_delta(
                        prefix.header_at_end.as_deref().unwrap(),
                        prefix.window.header.clone()
                    ),
                    PageHeader::None => Vec::new(),
                }
            );
        }
    }

    // Pages read into the gap until it closes, without a tail.
    let mut before = gap.before_seq;
    let mut held = seqs(&tail.events);
    while before > gap.after_seq + 1 {
        let page = fixture
            .engine
            .events_page(cookie_agent_protocol::EventsPageParams {
                session: session_id,
                before,
                view: cookie_agent_protocol::EventsView::Display,
                max_bytes: std::num::NonZeroU32::new(2_500),
                header: cookie_agent_protocol::PageHeader::Full,
            })
            .expect("older page");
        assert!(page.events.last().unwrap().seq < before);
        held.extend(seqs(&page.events));
        before = page.events.first().unwrap().seq;
    }
    held.sort_unstable();
    held.dedup();
    assert_eq!(held, seqs(&full.events));

    let read = fixture
        .engine
        .read_event(session_id, gap.before_seq)
        .expect("read")
        .expect("the event is there");
    assert_eq!(read.seq, gap.before_seq);
    assert!(
        fixture
            .engine
            .read_event(session_id, tip + 1)
            .expect("read")
            .is_none()
    );

    append_inputs(&fixture.engine, session_id, 1);
    assert!(matches!(
        with_watchdog("live after the tail", live.recv()).await,
        Some(EventSubscriptionMessage::Event { event }) if event.seq == tip + 1
    ));
}

#[tokio::test]
async fn a_tail_subscription_does_not_load_the_tree() {
    let (fixture, selection) = custom_fixture();
    let session = fixture.engine.create_session(selection).expect("session");
    let session_id = session.session_id;
    let store = &fixture.engine.inner.store;
    for payload in [
        EventPayload::SessionPermissionOverlaySet {
            overlay: cookie_agent_protocol::SessionPermissionOverlay::default(),
        },
        EventPayload::UserInputQueueVoided {},
    ] {
        store
            .append(
                session_id,
                None,
                cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
                payload,
            )
            .expect("direct append");
    }
    let tip = store
        .get_resident(session_id)
        .expect("resident")
        .log
        .last_event()
        .expect("events")
        .seq;
    let evicted = fixture
        .engine
        .evict_idle_roots_with(std::time::Duration::ZERO)
        .await
        .expect("idle janitor pass");
    assert_eq!(evicted, vec![session_id]);

    let (reached, loading) = std::sync::mpsc::channel();
    store.install_tree_load_read_hook_for_test(move |_| {
        let _ = reached.send(());
    });
    let (tail, receiver) = with_watchdog(
        "a tail answer without the tree",
        fixture.engine.subscribe_tail(
            session_id,
            cookie_agent_protocol::EventsView::Display,
            64 * 1024,
            None,
        ),
    )
    .await
    .expect("tail");
    assert!(receiver.is_some(), "an owned session goes live");
    assert_eq!(tail.events.last().unwrap().seq, tip);
    assert!(!store.is_resident(session_id), "a view opens nothing");
    let snapshot = fixture
        .engine
        .snapshot_tail(
            session_id,
            cookie_agent_protocol::EventsView::Display,
            64 * 1024,
        )
        .expect("snapshot");
    assert_eq!(snapshot.events, tail.events);
    assert!(
        matches!(
            loading.recv_timeout(std::time::Duration::from_millis(100)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ),
        "neither kind of tail starts a tree load, even in the background"
    );
    assert!(!store.is_tree_loaded(session_id));

    fixture.engine.resume(session_id).await.expect("resume");
    loading.try_recv().expect("resume performed the load");
    assert!(store.is_tree_loaded(session_id));
}

use std::{
    fs,
    sync::{Arc, atomic::Ordering},
};

use cookie_agent_protocol::{
    ClientRunId, EventPayload, InvocationId, RunStartParams, SessionStatus, SessionTitle,
    ToolCallId,
};

use crate::{Engine, EngineError, EngineOptions};

use super::support::*;

#[test]
fn recovery_snapshot_preserves_published_artifacts_but_not_live_captures() {
    let source = private_tempdir();
    let target = private_tempdir();
    let snapshot = target.path().join("snapshot");
    let artifacts = source.path().join("artifacts");
    let store = crate::ArtifactStore::open(artifacts.clone()).unwrap();
    let (_, digest) = store.retain(b"published output").unwrap();
    let name = format!(".capture-{}-output0.tmp", uuid::Uuid::now_v7());
    let capture = store.create_capture_file(&name).unwrap();
    write_private_test_file(&source.path().join("events.jsonl"), b"durable events");

    copy_private_test_tree(source.path(), &snapshot);

    assert!(artifacts.join(&name).exists());
    assert!(!snapshot.join("artifacts").join(&name).exists());
    assert_eq!(
        fs::read(snapshot.join("artifacts").join(digest)).unwrap(),
        b"published output"
    );
    assert_eq!(
        fs::read(snapshot.join("events.jsonl")).unwrap(),
        b"durable events"
    );
    drop(capture);
}

#[tokio::test]
async fn adopting_a_session_reconciles_its_dead_run_before_resume() {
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
        .expect("created projection");
    let run_id = cookie_agent_protocol::RunId::new_v7();
    fixture
        .engine
        .inner
        .store
        .append(
            session.session_id,
            Some(run_id),
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::RunStarted {
                client_run_id: ClientRunId::new("dead-owner-run").expect("client run ID"),
                selection,
                agent: Some(Box::new(projection.creation_agent.as_ref().clone())),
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
            },
        )
        .expect("start abandoned run");
    fixture
        .engine
        .inner
        .store
        .append(
            session.session_id,
            Some(run_id),
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::UserInputSubmitted {
                content: "persist abandoned run".into(),
                client_input_id: None,
            },
        )
        .expect("persist abandoned run");

    fixture.engine.shutdown().await;
    drop(fixture.engine);
    let reopened = reopen_engine_parts(&fixture._directory, &fixture.config, &fixture.manager);
    reopened
        .inner
        .test_hooks
        .adoption_reconcile_failures
        .store(1, Ordering::Release);
    assert!(matches!(
        reopened.resume(session.session_id).await,
        Err(EngineError::ActorStopped)
    ));
    assert!(!reopened.inner.store.is_owned(session.session_id));
    assert!(!reopened.actor_resident_for_test(session.session_id));
    let partially_recovered = reopened
        .inner
        .store
        .get(session.session_id)
        .expect("partial recovery snapshot")
        .log
        .events();
    assert_eq!(
        partially_recovered
            .iter()
            .filter(|event| {
                event.run_id == Some(run_id)
                    && matches!(
                        event.payload,
                        EventPayload::RunFinished {
                            outcome: cookie_agent_protocol::Open::Known(
                                cookie_agent_protocol::RunOutcome::Interrupted { .. }
                            )
                        }
                    )
            })
            .count(),
        1
    );
    reopened
        .resume(session.session_id)
        .await
        .expect("adopt session");
    let adopted = reopened
        .inner
        .store
        .get(session.session_id)
        .expect("adopted projection");
    assert_eq!(adopted.runs[&run_id].status, SessionStatus::Interrupted);
    assert_eq!(
        adopted
            .log
            .events()
            .iter()
            .filter(|event| {
                event.run_id == Some(run_id)
                    && matches!(
                        event.payload,
                        EventPayload::RunFinished {
                            outcome: cookie_agent_protocol::Open::Known(
                                cookie_agent_protocol::RunOutcome::Interrupted { .. }
                            )
                        }
                    )
            })
            .count(),
        1
    );
    reopened.shutdown().await;
}

#[tokio::test]
async fn setup_append_terminal_failure_retains_active_tombstone_until_retry() {
    for inject_message in [false, true] {
        let (mut fixture, selection) = custom_fixture_with_endpoint("http://127.0.0.1:9/v1");
        if inject_message {
            let capabilities = r#"{"producer_messaging":false,"subscribe_events":[],"subscribe_bus":false,"publish_bus":false,"intercept":[{"hook":"agent_before_start"}]}"#;
            reopen_with_interception_plugins(
                &mut fixture,
                vec![(
                    "inject".into(),
                    interception_plugin(
                        "inject",
                        &[
                            ("FIXTURE_CAPABILITIES", capabilities.into()),
                            (
                                "FIXTURE_AGENT_BEFORE_RESULT",
                                r#"{"inject_message":{"role":"user","content":"injected"}}"#.into(),
                            ),
                        ],
                    ),
                )],
            )
            .await;
        }
        let session = fixture.engine.create_session(selection.clone()).unwrap();
        fixture
            .engine
            .inner
            .test_hooks
            .run_setup_append_failures
            .store(2, Ordering::Release);
        let error = fixture
            .engine
            .start_run(
                RunStartParams {
                    reset_fallback: false,
                    session: session.session_id,
                    client_run_id: ClientRunId::new(format!("setup-failure-{inject_message}"))
                        .unwrap(),
                    selection,
                    content: "setup input".into(),
                },
                cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
            )
            .await
            .expect_err("terminal append failure is propagated");
        assert!(
            error
                .to_string()
                .contains("injected run failed append failure")
        );
        let projection = fixture.engine.inner.store.get(session.session_id).unwrap();
        assert_eq!(projection.status, SessionStatus::Running);
        let run_id = *projection.runs.keys().next().expect("durable started run");
        assert!(fixture.engine.has_active_run_for_test(run_id));

        fixture
            .engine
            .retry_run_setup_terminalization_for_test(run_id)
            .await
            .expect("terminal append retry");
        assert!(!fixture.engine.has_active_run_for_test(run_id));
        assert_eq!(
            fixture
                .engine
                .get_session(session.session_id)
                .unwrap()
                .status,
            SessionStatus::Failed
        );
        fixture.engine.shutdown().await;
    }
}

#[tokio::test]
async fn delegation_reservation_reopens_from_parent_events_and_trusts_its_fingerprint() {
    let primary = "---\ndescription: Reservation owner\nmode: primary\nenabled: true\nmodels: [{ model: \"custom.test/group/model\", variant: base }]\npermissions: {}\n---\nReservation owner prompt.\n";
    let (fixture, selection) =
        custom_fixture_with_endpoint_primary_internal_concurrency_context_and_adaptor(
            "http://127.0.0.1:9/v1",
            primary,
            None,
            None,
            false,
            None,
            None,
            4_096,
            None,
            "openai-chat",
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
                client_run_id: ClientRunId::new("event-reservation-reopen").expect("run ID"),
                selection,
                content: "scripted root input".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("root run");
    let parent = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("parent projection");
    let agent = parent.creation_agent.as_ref().clone();
    let runtime = fixture.engine.current_runtime();
    let revisions = cookie_agent_protocol::RuntimeRevisions {
        runtime_revision: runtime.revisions.runtime_revision.clone(),
        catalog_revision: runtime.revisions.catalog_revision.clone(),
        provider_state_revision: runtime.revisions.provider_state_revision.clone(),
        model_revision: runtime.revisions.model_revision.clone(),
        agent_revision: runtime.revisions.agent_revision.clone(),
        recipe_registry_revision: runtime.revisions.recipe_registry_revision.clone(),
        manifest_revision: crate::test_support::manifest_of(&agent.fallback_chain[0]),
    };
    let request = cookie_agent_protocol::DelegateRequestPayload {
        description: "Scripted delegation".into(),
        prompt: "scripted delegated task".into(),
        title: SessionTitle::new("Scripted delegation").expect("title"),
        resume_session_id: None,
        inherit_context: false,
        seeded_context: Vec::new(),
        background: false,
        staged_skill: None,
        model: None,
        effort: None,
    };
    let cache_strategies = vec![
        Some(cookie_agent_protocol::FrozenCacheStrategy::OpenAi {
            prompt_cache_key: Some("persisted-${session_id}".into()),
            prompt_cache_retention: None,
            mode: None,
            ttl: None,
            system: None,
            rolling: None,
        });
        agent.fallback_chain.len()
    ];
    let fingerprint = crate::delegation_events::delegation_request_fingerprint(
        &agent,
        &cache_strategies,
        &request,
    )
    .expect("request fingerprint");
    let invocation_id = InvocationId::new_v7();
    fixture
        .engine
        .inner
        .delegation_events
        .reserve(
            invocation_id,
            session.session_id,
            run.run_id,
            ToolCallId::new_v7(),
            agent.clone(),
            revisions.clone(),
            crate::policy::decode_bindings(&agent.fallback_chain).expect("bindings"),
            cache_strategies.clone(),
            fingerprint.clone(),
            request,
        )
        .expect("reservation event");
    let event_path = parent.log.path().to_owned();
    assert!(
        fixture
            .engine
            .inner
            .store
            .get(session.session_id)
            .expect("updated parent")
            .log
            .events()
            .iter()
            .any(|event| matches!(event.payload, EventPayload::DelegationReserved { .. }))
    );
    fixture.engine.shutdown().await;

    let reopened = reopen_engine(&fixture);
    // Opening the engine and listing sessions read no session log, even with a
    // delegation record waiting in the root log (tree-local B1, B2).
    assert!(
        reopened
            .list_sessions()
            .iter()
            .any(|listed| listed.session_id == session.session_id)
    );
    assert_eq!(reopened.inner.store.log_open_count(session.session_id), 0);
    // Delegation records load with their tree, which reads the root log once.
    reopened
        .ensure_tree_loaded(session.session_id)
        .expect("load the reopened tree");
    assert_eq!(reopened.inner.store.log_open_count(session.session_id), 1);
    assert_eq!(
        reopened
            .inner
            .delegation_events
            .get(invocation_id)
            .expect("reopened reservation")
            .cache_strategies,
        cache_strategies
    );
    // The reservation was frozen against the session's own revisions, so it
    // recorded none and reads them from the log.
    assert!(
        fs::read_to_string(&event_path)
            .expect("parent events")
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("event JSON"))
            .any(|value| value["payload"]["type"] == "delegation_reserved"
                && value["payload"].get("revisions").is_none())
    );
    assert_eq!(
        reopened
            .inner
            .delegation_events
            .get(invocation_id)
            .expect("reopened reservation")
            .revisions,
        revisions
    );
    reopened.shutdown().await;

    // The stored request fingerprint is trusted, never computed again: a
    // request this build would serialize differently still loads.
    let source = fs::read_to_string(&event_path).expect("parent events");
    let rewritten = source
        .lines()
        .map(|line| {
            let mut value: serde_json::Value = serde_json::from_str(line).expect("event JSON");
            if value["payload"]["type"] == "delegation_reserved" {
                value["payload"]["request"]["description"] = serde_json::json!("rewritten");
            }
            serde_json::to_string(&value).expect("rewritten event")
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(event_path, rewritten).expect("rewrite parent event");
    let reloaded = Engine::open(EngineOptions {
        data_dir: fixture._directory.path().join("data"),
        cwd: fixture._directory.path().to_owned(),
        config: fixture.config,
        model_manager: Arc::clone(&fixture.manager),
        runtimes: cookie_agent_runtime_api::RuntimeOptions::new(fixture._directory.path()),
    })
    .expect("opening reads no session log");
    reloaded
        .ensure_tree_loaded(session.session_id)
        .expect("the tree loads");
    let entry = reloaded
        .inner
        .delegation_events
        .get(invocation_id)
        .expect("reloaded reservation");
    assert_eq!(entry.request.description, "rewritten");
    assert_eq!(entry.request_fingerprint, fingerprint);
    reloaded.shutdown().await;
}

#[tokio::test]
async fn corrupt_delegation_event_is_skipped_without_blocking_other_recovery() {
    let (fixture, selection) = custom_fixture();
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
                client_run_id: ClientRunId::new("best-effort-delegations").expect("run ID"),
                selection,
                content: "scripted root input".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("root run");
    let parent = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("parent projection");
    let agent = parent.creation_agent.as_ref().clone();
    let runtime = fixture.engine.current_runtime();
    let revisions = cookie_agent_protocol::RuntimeRevisions {
        runtime_revision: runtime.revisions.runtime_revision.clone(),
        catalog_revision: runtime.revisions.catalog_revision.clone(),
        provider_state_revision: runtime.revisions.provider_state_revision.clone(),
        model_revision: runtime.revisions.model_revision.clone(),
        agent_revision: runtime.revisions.agent_revision.clone(),
        recipe_registry_revision: runtime.revisions.recipe_registry_revision.clone(),
        manifest_revision: crate::test_support::manifest_of(&agent.fallback_chain[0]),
    };
    let first_id = InvocationId::new_v7();
    let second_id = InvocationId::new_v7();
    let intact_id = InvocationId::new_v7();
    for (invocation_id, description) in [
        (first_id, "skipped run start"),
        (second_id, "skipped finish"),
        (intact_id, "intact reservation"),
    ] {
        let request = cookie_agent_protocol::DelegateRequestPayload {
            description: description.into(),
            prompt: format!("{description} delegated task"),
            title: SessionTitle::new(description).expect("title"),
            resume_session_id: None,
            inherit_context: false,
            seeded_context: Vec::new(),
            background: false,
            staged_skill: None,
            model: None,
            effort: None,
        };
        let cache_strategies = vec![None; agent.fallback_chain.len()];
        let fingerprint = crate::delegation_events::delegation_request_fingerprint(
            &agent,
            &cache_strategies,
            &request,
        )
        .expect("fingerprint");
        fixture
            .engine
            .inner
            .delegation_events
            .reserve(
                invocation_id,
                session.session_id,
                run.run_id,
                ToolCallId::new_v7(),
                agent.clone(),
                revisions.clone(),
                crate::policy::decode_bindings(&agent.fallback_chain).expect("bindings"),
                cache_strategies,
                fingerprint,
                request,
            )
            .expect("reservation event");
    }
    let first_child = fixture
        .engine
        .inner
        .delegation_events
        .get(first_id)
        .expect("first reservation")
        .reservation
        .child_session_id;
    let second_child = fixture
        .engine
        .inner
        .delegation_events
        .get(second_id)
        .expect("second reservation")
        .reservation
        .child_session_id;
    let first_run = cookie_agent_protocol::RunId::new_v7();
    fixture
        .engine
        .inner
        .delegation_events
        .mark_started(first_id)
        .expect("first start");
    fixture
        .engine
        .inner
        .delegation_events
        .mark_run_started(first_id, first_run)
        .expect("first run start");
    fixture
        .engine
        .inner
        .delegation_events
        .mark_finished(first_id, SessionStatus::Completed, Default::default())
        .expect("first finish");
    fixture
        .engine
        .inner
        .delegation_events
        .mark_started(second_id)
        .expect("second start");
    fixture
        .engine
        .inner
        .delegation_events
        .mark_finished(second_id, SessionStatus::Failed, Default::default())
        .expect("second finish");
    let event_path = parent.log.path().to_owned();
    fixture.engine.shutdown().await;
    drop(fixture.engine);

    let source = fs::read_to_string(&event_path).expect("parent events");
    let source = source
        .lines()
        .map(|line| {
            let mut value: serde_json::Value = serde_json::from_str(line).expect("event JSON");
            if value["payload"]["type"] == "delegation_progressed"
                && value["payload"]["stage"]["type"] == "run_started"
                && value["payload"]["invocation_id"] == serde_json::json!(first_id)
            {
                value["payload"]["stage"]["child_run_id"] = serde_json::json!(42);
            }
            if value["payload"]["type"] == "delegation_finished"
                && value["payload"]["invocation_id"] == serde_json::json!(second_id)
            {
                value["payload"]["status"] = serde_json::json!(42);
            }
            serde_json::to_string(&value).expect("corrupt event")
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(event_path, source).expect("write corrupt event");

    let reopened = reopen_engine_parts(&fixture._directory, &fixture.config, &fixture.manager);
    reopened
        .resume(session.session_id)
        .await
        .expect("adopt parent for recovery");
    let parent = reopened
        .inner
        .store
        .get(session.session_id)
        .expect("best-effort parent");
    assert_eq!(parent.meta.skipped_events.len(), 2);
    for (invocation_id, child_session_id) in [
        (first_id, first_child),
        (second_id, second_child),
        (
            intact_id,
            reopened
                .inner
                .delegation_events
                .get(intact_id)
                .expect("intact recovered reservation")
                .reservation
                .child_session_id,
        ),
    ] {
        let recovered = reopened
            .inner
            .delegation_events
            .get(invocation_id)
            .expect("recovered delegation");
        assert_eq!(recovered.reservation.child_session_id, child_session_id);
        assert_eq!(recovered.terminal_status, Some(SessionStatus::Failed));
        assert!(
            recovered
                .terminal_reason
                .as_ref()
                .is_some_and(|reason| reason.as_str().contains("child_missing"))
        );
    }
    reopened.shutdown().await;
    drop(reopened);

    let reopened_again =
        reopen_engine_parts(&fixture._directory, &fixture.config, &fixture.manager);
    reopened_again
        .ensure_tree_loaded(session.session_id)
        .expect("load the parent's tree");
    for invocation_id in [first_id, second_id, intact_id] {
        assert_eq!(
            reopened_again
                .inner
                .delegation_events
                .get(invocation_id)
                .expect("terminal repair survives another reopen")
                .terminal_status,
            Some(SessionStatus::Failed)
        );
    }
    reopened_again.shutdown().await;
}

#[tokio::test]
async fn a_delegation_whose_records_do_not_verify_is_unrecoverable_alone() {
    let (fixture, selection) = custom_fixture();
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
                client_run_id: ClientRunId::new("unrecoverable-delegation").expect("run ID"),
                selection,
                content: "scripted root input".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("root run");
    let parent = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("parent projection");
    let agent = parent.creation_agent.as_ref().clone();
    let runtime = fixture.engine.current_runtime();
    let revisions = cookie_agent_protocol::RuntimeRevisions {
        runtime_revision: runtime.revisions.runtime_revision.clone(),
        catalog_revision: runtime.revisions.catalog_revision.clone(),
        provider_state_revision: runtime.revisions.provider_state_revision.clone(),
        model_revision: runtime.revisions.model_revision.clone(),
        agent_revision: runtime.revisions.agent_revision.clone(),
        recipe_registry_revision: runtime.revisions.recipe_registry_revision.clone(),
        manifest_revision: crate::test_support::manifest_of(&agent.fallback_chain[0]),
    };
    let broken_id = InvocationId::new_v7();
    let intact_id = InvocationId::new_v7();
    for (invocation_id, description) in [(broken_id, "broken"), (intact_id, "intact")] {
        let request = cookie_agent_protocol::DelegateRequestPayload {
            description: description.into(),
            prompt: format!("{description} delegated task"),
            title: SessionTitle::new(description).expect("title"),
            resume_session_id: None,
            inherit_context: false,
            seeded_context: Vec::new(),
            background: false,
            staged_skill: None,
            model: None,
            effort: None,
        };
        let cache_strategies = vec![None; agent.fallback_chain.len()];
        let fingerprint = crate::delegation_events::delegation_request_fingerprint(
            &agent,
            &cache_strategies,
            &request,
        )
        .expect("fingerprint");
        fixture
            .engine
            .inner
            .delegation_events
            .reserve(
                invocation_id,
                session.session_id,
                run.run_id,
                ToolCallId::new_v7(),
                agent.clone(),
                revisions.clone(),
                crate::policy::decode_bindings(&agent.fallback_chain).expect("bindings"),
                cache_strategies,
                fingerprint,
                request,
            )
            .expect("reservation event");
    }
    for invocation_id in [broken_id, intact_id] {
        fixture
            .engine
            .inner
            .delegation_events
            .mark_started(invocation_id)
            .expect("start");
        fixture
            .engine
            .inner
            .delegation_events
            .mark_finished(invocation_id, SessionStatus::Failed, Default::default())
            .expect("finish");
    }
    let event_path = parent.log.path().to_owned();
    fixture.engine.shutdown().await;
    drop(fixture.engine);

    // The broken reservation reads, and its ownership checks out, but it
    // resumes a session other than its child: it does not verify.
    let source = fs::read_to_string(&event_path)
        .expect("parent events")
        .lines()
        .map(|line| {
            let mut value: serde_json::Value = serde_json::from_str(line).expect("event JSON");
            if value["payload"]["type"] == "delegation_reserved"
                && value["payload"]["reservation"]["invocation_id"] == serde_json::json!(broken_id)
            {
                value["payload"]["request"]["resume_session_id"] =
                    serde_json::json!(cookie_agent_protocol::SessionId::new_v7());
            }
            serde_json::to_string(&value).expect("event")
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(event_path, source).expect("write broken reservation");

    let reopened = reopen_engine_parts(&fixture._directory, &fixture.config, &fixture.manager);
    reopened
        .ensure_tree_loaded(session.session_id)
        .expect("the tree loads without the broken delegation");
    assert!(reopened.inner.delegation_events.get(broken_id).is_none());
    assert_eq!(
        reopened
            .inner
            .delegation_events
            .get(intact_id)
            .expect("the intact delegation loads")
            .terminal_status,
        Some(SessionStatus::Failed)
    );
    reopened.shutdown().await;
}

#[tokio::test]
async fn a_runtime_revision_index_from_an_older_protocol_still_opens() {
    let fixture = fixture();
    let index = fixture
        .engine
        .inner
        .store
        .sessions_dir_path()
        .join(crate::session::RUNTIME_REVISIONS_FILE);
    fixture.engine.shutdown().await;
    let older = fs::read_to_string(&index)
        .expect("runtime revision index")
        .lines()
        .map(|line| {
            let mut record: serde_json::Value = serde_json::from_str(line).expect("record");
            // Builds before semver versions wrote the exact protocol number.
            record["protocol_version"] = serde_json::json!(50);
            serde_json::to_string(&record).expect("record JSON") + "\n"
        })
        .collect::<String>();
    fs::write(&index, older).expect("rewrite index as an older protocol wrote it");
    let reopened = reopen_engine(&fixture);
    reopened.shutdown().await;
}

/// A daemon that dies mid-stream leaves only durable records behind: the
/// attempt's start and the mark where its output began, never the streamed
/// text. Adoption interrupts the run, and the history stays consistent.
#[tokio::test]
async fn a_crash_mid_stream_recovers_without_the_live_only_partial_output() {
    let (endpoint, server) = scripted_stalled_stream_server("partial answer").await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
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
                client_run_id: ClientRunId::new("crash-mid-stream").expect("client run ID"),
                selection,
                content: "start a long answer".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("start run");
    let started = await_event(
        &fixture.engine,
        session.session_id,
        "streamed text started",
        |event| matches!(event.payload, EventPayload::ModelOutputStarted { .. }),
    )
    .await;
    let EventPayload::ModelOutputStarted { attempt_id, .. } = started.payload else {
        unreachable!()
    };

    // The crash: whatever reached disk by now is all that survives.
    let snapshot = private_tempdir();
    copy_test_tree(
        &fixture._directory.path().join("data"),
        &snapshot.path().join("data"),
    );
    let cwd = fixture._directory.path().to_owned();
    let config = fixture.config.clone();
    let manager = Arc::clone(&fixture.manager);
    fixture.engine.shutdown().await;
    server.abort();
    drop(fixture.engine);
    let reopened = Engine::open(EngineOptions {
        data_dir: snapshot.path().join("data"),
        runtimes: cookie_agent_runtime_api::RuntimeOptions::new(&cwd),
        cwd,
        config,
        model_manager: manager,
    })
    .expect("reopen crashed snapshot");
    reopened
        .resume(session.session_id)
        .await
        .expect("adopt crashed session");
    let adopted = reopened
        .inner
        .store
        .get(session.session_id)
        .expect("adopted projection");
    assert_eq!(adopted.runs[&run.run_id].status, SessionStatus::Interrupted);
    let events = adopted.log.events();
    assert!(adopted.log.diagnostics().is_empty());
    assert!(
        events
            .iter()
            .enumerate()
            .all(|(index, event)| event.seq == index as u64 + 1),
        "durable sequences stay gap-free"
    );
    assert!(!events.iter().any(|event| event.payload.is_transient()));
    assert!(!events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::ModelTurnCommitted { attempt_id: committed, .. } if *committed == attempt_id
    )));
    let interrupted = events
        .iter()
        .position(|event| {
            matches!(
                event.payload,
                EventPayload::RunFinished {
                    outcome: cookie_agent_protocol::Open::Known(
                        cookie_agent_protocol::RunOutcome::Interrupted { .. }
                    )
                }
            )
        })
        .expect("run interrupted");
    let marked = events
        .iter()
        .position(|event| matches!(event.payload, EventPayload::ModelOutputStarted { .. }))
        .expect("output mark survives");
    assert!(marked < interrupted);
    let log = fs::read_to_string(adopted.log.path()).expect("read events.jsonl");
    assert!(!log.contains("partial answer"));
    // The interrupted attempt contributes nothing to the model's history.
    let history = reopened
        .get_history(session.session_id, crate::EngineHistoryView::Full)
        .await
        .expect("history");
    assert!(
        !serde_json::to_string(&history)
            .unwrap()
            .contains("partial answer")
    );
    reopened.shutdown().await;
}

#[tokio::test]
async fn an_unreadable_frozen_binding_fails_only_what_runs_it_again() {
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
        .expect("created projection");
    // A binding written by a build whose frozen shape this one cannot read.
    let mut agent = projection.creation_agent.as_ref().clone();
    agent.fallback_chain[0].frozen = serde_json::json!({"descriptor": "from a newer build"});
    let run_id = cookie_agent_protocol::RunId::new_v7();
    fixture
        .engine
        .inner
        .store
        .append(
            session.session_id,
            Some(run_id),
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::RunStarted {
                client_run_id: ClientRunId::new("unreadable-binding").expect("client run ID"),
                selection,
                agent: Some(Box::new(agent)),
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
            },
        )
        .expect("start run");
    fixture
        .engine
        .inner
        .store
        .append(
            session.session_id,
            Some(run_id),
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::UserInputSubmitted {
                content: "persist the run".into(),
                client_input_id: None,
            },
        )
        .expect("persist the run");
    fixture.engine.shutdown().await;
    drop(fixture.engine);

    let reopened = reopen_engine_parts(&fixture._directory, &fixture.config, &fixture.manager);
    reopened
        .resume(session.session_id)
        .await
        .expect("the session opens");
    assert!(matches!(
        reopened
            .get_history(session.session_id, crate::EngineHistoryView::Full)
            .await,
        Err(EngineError::UnreadableModelBinding(model)) if model == session.creation_selection.model.model
    ));
    reopened.shutdown().await;
}

/// A crash keeps a prefix of the log (store locks and durability, section
/// 3): cut anywhere after the last commit point before a tool started, a
/// session reopens with every record through that commit point, and
/// recovery ends the run as interrupted.
#[tokio::test(flavor = "multi_thread")]
async fn a_log_cut_after_a_commit_point_recovers_the_run_as_interrupted() {
    let (endpoint, responses, _captured) = scripted_channel_server(1).await;
    responses
        .send(MatchedScriptedResponse::last_message_role(
            "user",
            scripted_tool_batch_body(&[(
                "model-wait",
                "parallel_read",
                serde_json::json!({"name":"wait","wait_for_cancellation":true}),
            )]),
        ))
        .expect("tool response");
    let (fixture, selection) = custom_fixture_with_endpoint_and_primary_agent(
        &endpoint,
        "---\ndescription: Crash test\nmode: primary\nenabled: true\nmodels: [{ model: \"custom.test/group/model\", variant: base }]\npermissions:\n  read: allow\n---\nRun tools.\n",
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
        .expect("session");
    let run = fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("crash-cut").expect("client run ID"),
                selection,
                content: "start a tool".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("start run")
        .run_id;
    with_watchdog("the tool starts", async {
        while state.started.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await;
    let data = fixture._directory.path().join("data");
    let log_path = fixture
        .engine
        .inner
        .store
        .session_dir(session.session_id)
        .join(crate::session::EVENTS_FILE);
    let relative = log_path
        .strip_prefix(&data)
        .expect("log under data")
        .to_owned();
    let snapshot = private_tempdir();
    copy_test_tree(&data, &snapshot.path().join("data"));
    let records = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("projection")
        .log
        .events();
    let cwd = fixture._directory.path().to_owned();
    let config = fixture.config.clone();
    let manager = Arc::clone(&fixture.manager);
    fixture.engine.shutdown().await;
    drop(fixture.engine);

    let bytes = fs::read(snapshot.path().join("data").join(&relative)).expect("read log");
    let line_ends = bytes
        .iter()
        .enumerate()
        .filter(|(_, byte)| **byte == b'\n')
        .map(|(index, _)| index + 1)
        .collect::<Vec<_>>();
    assert_eq!(line_ends.len(), records.len());
    let turn = records
        .iter()
        .position(|event| matches!(event.payload, EventPayload::ModelTurnCommitted { .. }))
        .expect("the model turn");
    let commit = records[..turn]
        .iter()
        .rposition(|event| crate::events::syncs_on_append(&event.payload))
        .expect("a commit point before the turn");
    // Each line end after the commit point and the middle of each line.
    let mut cuts = vec![line_ends[commit]];
    for (start, end) in line_ends[commit..].iter().zip(&line_ends[commit + 1..]) {
        cuts.push((start + end) / 2);
        cuts.push(*end);
    }
    for length in cuts {
        let copy = private_tempdir();
        copy_test_tree(&snapshot.path().join("data"), &copy.path().join("data"));
        let cut = copy.path().join("data").join(&relative);
        fs::OpenOptions::new()
            .write(true)
            .open(&cut)
            .and_then(|file| file.set_len(length as u64))
            .expect("cut the log");
        let reopened = Engine::open(EngineOptions {
            data_dir: copy.path().join("data"),
            runtimes: cookie_agent_runtime_api::RuntimeOptions::new(&cwd),
            cwd: cwd.clone(),
            config: config.clone(),
            model_manager: Arc::clone(&manager),
        })
        .expect("reopen the cut log");
        reopened
            .resume(session.session_id)
            .await
            .expect("adopt the cut session");
        let adopted = reopened
            .inner
            .store
            .get(session.session_id)
            .expect("adopted projection");
        assert_eq!(
            adopted.runs[&run].status,
            SessionStatus::Interrupted,
            "cut at {length}"
        );
        let events = adopted.log.events();
        for (event, record) in events.iter().zip(&records[..=commit]) {
            assert_eq!(event.seq, record.seq, "cut at {length}");
            assert_eq!(event.payload, record.payload, "cut at {length}");
        }
        assert!(events.len() > commit + 1, "cut at {length}");
        assert!(
            adopted.runs[&run].pending_calls.is_empty(),
            "cut at {length}"
        );
        reopened.shutdown().await;
    }
}

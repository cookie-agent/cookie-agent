use cookie_agent_protocol::{
    ClientRunId, EventOrigin, EventPayload, RunSelection, RunStartParams, SessionId, SessionStatus,
    ToolTerminationOutcome,
};
use serde_json::json;

use super::support::{
    await_projection, create_private_test_dir, custom_fixture_with_endpoint_and_primary_agent,
    scripted_server_with_delayed_response, scripted_text_body, scripted_tool_batch_body,
    scripted_tool_body, with_watchdog, write_private_test_file,
};
use crate::Engine;

fn document(extra: &str) -> String {
    format!(
        "---\ndescription: Scoped instructions test\nmode: primary\nenabled: true\nmodels: [{{ model: \"custom.test/group/model\", variant: base }}]\npermissions:\n  write: allow\n{extra}---\nWork in the checkout.\n"
    )
}

async fn open_scoped_fixture(fixture: &mut super::support::Fixture, wire: bool) {
    fixture.engine.shutdown().await;
    let root = fixture._directory.path().to_owned();
    let mut runtimes = cookie_agent_runtime_api::RuntimeOptions::new(&root);
    if wire {
        runtimes.local = cookie_agent_runtime_api::LocalRuntime::Protocol(
            cookie_agent_coding_runtime::server::in_process_connector_with_options(
                Default::default(),
            ),
        );
    } else {
        runtimes.local =
            cookie_agent_runtime_api::LocalRuntime::InProcess(std::sync::Arc::new(|workspace| {
                vec![std::sync::Arc::new(
                    cookie_agent_coding_runtime::BuiltinTools::new(workspace),
                )]
            }));
    }
    fixture.engine = Engine::open_async(crate::EngineOptions {
        data_dir: root.join("data"),
        cwd: root,
        config: fixture.config.clone(),
        model_manager: fixture.manager.clone(),
        runtimes,
    })
    .await
    .unwrap();
}

fn origin() -> EventOrigin {
    EventOrigin::new("client:test").unwrap()
}

async fn start(engine: &Engine, selection: &RunSelection, session: SessionId, label: &str) {
    engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session,
                client_run_id: ClientRunId::new(label).unwrap(),
                selection: selection.clone(),
                content: label.into(),
            },
            origin(),
        )
        .await
        .unwrap();
}

async fn completed(engine: &Engine, session: SessionId) {
    await_projection(engine, session, "scoped test run completes", |p| {
        p.status == SessionStatus::Completed
    })
    .await;
}

#[tokio::test]
async fn scoped_agent_md_parallel_first_touch_holds_then_retry_writes() {
    let batch = scripted_tool_batch_body(&[
        ("read-first", "read", json!({"path": "src/original.txt"})),
        (
            "write-first",
            "write",
            json!({"path": "src/one.txt", "content": "first"}),
        ),
        (
            "write-second",
            "write",
            json!({"path": "src/two.txt", "content": "second"}),
        ),
        (
            "write-unrelated",
            "write",
            json!({"path": "other/out.txt", "content": "unrelated"}),
        ),
    ]);
    let retry = scripted_tool_batch_body(&[
        (
            "retry-first",
            "write",
            json!({"path": "src/one.txt", "content": "first"}),
        ),
        (
            "retry-second",
            "write",
            json!({"path": "src/two.txt", "content": "second"}),
        ),
    ]);
    let (endpoint, requests, reached, release) =
        scripted_server_with_delayed_response(vec![batch, retry, scripted_text_body("done")], 1)
            .await;
    let (mut fixture, selection) =
        custom_fixture_with_endpoint_and_primary_agent(&endpoint, &document("  read: allow\n"));
    open_scoped_fixture(&mut fixture, true).await;
    let root = fixture._directory.path();
    create_private_test_dir(&root.join("src"));
    create_private_test_dir(&root.join("other"));
    write_private_test_file(&root.join("src/AGENTS.md"), "unique nested instructions");
    write_private_test_file(&root.join("src/original.txt"), "original file text");
    let engine = &fixture.engine;
    let session = engine.create_session(selection.clone()).unwrap().session_id;
    start(engine, &selection, session, "parallel scope").await;
    with_watchdog("model reached pre-retry instructions", reached)
        .await
        .unwrap();
    assert!(!root.join("src/one.txt").exists());
    assert!(!root.join("src/two.txt").exists());
    assert_eq!(
        std::fs::read_to_string(root.join("other/out.txt")).unwrap(),
        "unrelated"
    );
    let events = engine.inner.store.log(session).unwrap().events();
    let delivery = events
        .iter()
        .find(|event| matches!(event.payload, EventPayload::ScopedAgentMdLoaded { .. }))
        .unwrap();
    let results_before = events
        .iter()
        .filter(|event| event.seq < delivery.seq)
        .filter_map(|event| match &event.payload {
            EventPayload::ToolCallTerminated { termination } => Some(termination.outcome),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(results_before.len(), 4);
    assert_eq!(
        results_before
            .iter()
            .filter(|&&outcome| outcome == ToolTerminationOutcome::Failed)
            .count(),
        2
    );
    release.notify_one();
    completed(engine, session).await;
    assert_eq!(
        std::fs::read_to_string(root.join("src/one.txt")).unwrap(),
        "first"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("src/two.txt")).unwrap(),
        "second"
    );
    let requests = with_watchdog("scoped requests", requests).await.unwrap();
    assert!(!requests[0].contains("unique nested instructions"));
    assert_eq!(requests[1].matches("unique nested instructions").count(), 1);
    assert_eq!(requests[1].matches("The path was not changed.").count(), 2);
    assert!(
        requests[1].find("original file text").unwrap()
            < requests[1].find("unique nested instructions").unwrap()
    );
    assert_eq!(requests[2].matches("unique nested instructions").count(), 1);
    engine.shutdown().await;
}

#[tokio::test]
async fn scoped_agent_md_filters_disallowed_files_and_unresolved_lookup_holds_mutations() {
    let batch = scripted_tool_batch_body(&[
        (
            "deny-body",
            "write",
            json!({"path": "denied/out.txt", "content": "ok"}),
        ),
        (
            "ask-body",
            "write",
            json!({"path": "ask/out.txt", "content": "ok"}),
        ),
        (
            "bad-body",
            "write",
            json!({"path": "broken/out.txt", "content": "not executed"}),
        ),
        ("dir", "read", json!({"path": "listing"})),
    ]);
    let (endpoint, requests, _, _) =
        scripted_server_with_delayed_response(vec![batch, scripted_text_body("done")], usize::MAX)
            .await;
    let (mut fixture, selection) = custom_fixture_with_endpoint_and_primary_agent(
        &endpoint,
        &document("  read: { \"*\": allow, \"denied/AGENTS.md\": deny, \"ask/AGENTS.md\": ask }\n"),
    );
    open_scoped_fixture(&mut fixture, false).await;
    let root = fixture._directory.path();
    for path in ["denied", "ask", "broken", "listing"] {
        create_private_test_dir(&root.join(path));
    }
    write_private_test_file(&root.join("denied/AGENTS.md"), "denied body never read");
    write_private_test_file(&root.join("ask/AGENTS.md"), "asked body never read");
    write_private_test_file(&root.join("broken/AGENTS.md"), [0xff]);
    write_private_test_file(&root.join("listing/AGENTS.md"), "listing body not read");
    let engine = &fixture.engine;
    let session = engine.create_session(selection.clone()).unwrap().session_id;
    start(engine, &selection, session, "check negative lookups").await;
    completed(engine, session).await;
    for path in ["denied", "ask"] {
        assert!(root.join(path).join("out.txt").exists(), "{path}");
    }
    assert!(!root.join("broken/out.txt").exists());
    assert!(
        engine
            .inner
            .store
            .log(session)
            .unwrap()
            .events()
            .iter()
            .all(|event| !matches!(
                event.payload,
                EventPayload::ScopedAgentMdLoaded { .. } | EventPayload::ApprovalRequested { .. }
            ))
    );
    let requests = with_watchdog("negative scoped requests", requests)
        .await
        .unwrap();
    assert!(requests[1].contains("applicable scoped AGENTS.md instructions could not be resolved"));
    for body in [
        "denied body never read",
        "asked body never read",
        "listing body not read",
    ] {
        assert!(!requests[1].contains(body));
    }
    engine.shutdown().await;
}

#[tokio::test]
async fn scoped_agent_md_reopen_replays_visible_scope_and_revert_requires_delivery_again() {
    let write = |id| {
        scripted_tool_body(
            id,
            "write",
            json!({"path": "src/output.txt", "content": id}),
        )
    };
    let (endpoint, requests, reached, release) = scripted_server_with_delayed_response(
        vec![
            scripted_text_body("baseline"),
            write("held"),
            scripted_text_body("instructions read"),
            write("after-reopen"),
            scripted_text_body("resumed"),
            write("held-again"),
            scripted_text_body("instructions again"),
        ],
        6,
    )
    .await;
    let (mut fixture, selection) =
        custom_fixture_with_endpoint_and_primary_agent(&endpoint, &document("  read: allow\n"));
    open_scoped_fixture(&mut fixture, true).await;
    let root = fixture._directory.path().to_owned();
    create_private_test_dir(&root.join("src"));
    write_private_test_file(
        &root.join("src/AGENTS.md"),
        "visible scope survived reopening",
    );
    let session = fixture
        .engine
        .create_session(selection.clone())
        .unwrap()
        .session_id;
    start(&fixture.engine, &selection, session, "baseline").await;
    completed(&fixture.engine, session).await;
    let cut = fixture
        .engine
        .inner
        .store
        .log(session)
        .unwrap()
        .events()
        .last()
        .unwrap()
        .seq;
    start(&fixture.engine, &selection, session, "first touch").await;
    completed(&fixture.engine, session).await;
    assert!(!root.join("src/output.txt").exists());
    open_scoped_fixture(&mut fixture, true).await;
    fixture.engine.resume(session).await.unwrap();
    start(&fixture.engine, &selection, session, "after reopening").await;
    completed(&fixture.engine, session).await;
    assert_eq!(
        std::fs::read_to_string(root.join("src/output.txt")).unwrap(),
        "after-reopen"
    );
    fixture
        .engine
        .revert_session(session, cut, origin(), None)
        .await
        .unwrap();
    start(&fixture.engine, &selection, session, "after reverting").await;
    with_watchdog(
        "reverted run is held before the next model decision",
        reached,
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("src/output.txt")).unwrap(),
        "after-reopen"
    );
    release.notify_one();
    completed(&fixture.engine, session).await;
    let requests = with_watchdog("persisted scoped requests", requests)
        .await
        .unwrap();
    assert!(requests[3].contains("visible scope survived reopening"));
    assert!(!requests[5].contains("visible scope survived reopening"));
    assert!(requests[6].contains("visible scope survived reopening"));
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn scoped_agent_md_cross_machine_equal_body_still_holds_new_scope() {
    let write = |id, machine: Option<&str>| {
        let mut arguments = json!({"path": "src/out.txt", "content": id});
        if let Some(machine) = machine {
            arguments["machine"] = json!(machine);
        }
        scripted_tool_body(id, "write", arguments)
    };
    let (endpoint, captured, reached, release) = scripted_server_with_delayed_response(
        vec![
            write("first", None),
            write("second", Some("labpc")),
            scripted_text_body("done"),
        ],
        2,
    )
    .await;
    let (mut fixture, selection) =
        custom_fixture_with_endpoint_and_primary_agent(&endpoint, &document("  read: allow\n"));
    open_scoped_fixture(&mut fixture, false).await;
    let root = fixture._directory.path();
    let lab = root.join("lab");
    create_private_test_dir(&lab);
    for workspace in [root, lab.as_path()] {
        create_private_test_dir(&workspace.join("src"));
        write_private_test_file(
            &workspace.join("src/AGENTS.md"),
            "exact same nested instructions\r\n",
        );
    }
    let engine = &fixture.engine;
    engine
        .register_runtime_template(super::support::FakeRuntimeTemplate::with_workspace(
            "labpc",
            std::sync::Arc::new(|workspace| {
                vec![std::sync::Arc::new(
                    cookie_agent_coding_runtime::BuiltinTools::new(workspace),
                )]
            }),
        ))
        .unwrap();
    let session = engine.create_session(selection.clone()).unwrap().session_id;
    engine
        .attach_runtime(session, "labpc", None, Some(lab.clone()), origin())
        .await
        .unwrap();
    start(engine, &selection, session, "two machines").await;
    with_watchdog("second machine gets its own scoped reminder", reached)
        .await
        .unwrap();
    assert!(!root.join("src/out.txt").exists());
    assert!(!lab.join("src/out.txt").exists());
    let events = engine.inner.store.log(session).unwrap().events();
    let deliveries = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ScopedAgentMdLoaded { delivery, .. } => Some(delivery),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        deliveries.len(),
        2,
        "{:?}",
        events
            .iter()
            .filter_map(|event| {
                match &event.payload {
                    EventPayload::ToolCallTerminated { termination } => termination.error.as_ref(),
                    _ => None,
                }
            })
            .collect::<Vec<_>>()
    );
    assert_ne!(
        deliveries[0].source.workspace.machine,
        deliveries[1].source.workspace.machine
    );
    assert_eq!(deliveries[0].sha256, deliveries[1].sha256);
    assert!(deliveries[0].content.is_some() && deliveries[1].content.is_none());
    release.notify_one();
    completed(engine, session).await;
    let requests = with_watchdog("cross-machine model traffic", captured)
        .await
        .unwrap();
    assert_eq!(
        requests[2]
            .matches("exact same nested instructions")
            .count(),
        1
    );
    assert!(requests[2].contains("Use the identical body already shown"));
    engine.shutdown().await;
}

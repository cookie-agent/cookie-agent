//! The agent's own subagents: child sessions of its session, whose runs are
//! the subagent's own work.

use cookie_agent_protocol::{
    AcpSessionStart, EventPayload, ProducerOwner, RunOutcome, SessionId, SessionOrigin,
};

use super::*;

/// The session of `parent`'s first ACP subagent, once the engine made it.
async fn subagent_of(engine: &Engine, parent: SessionId) -> SessionId {
    with_watchdog("the subagent's session", async {
        loop {
            if let Ok(children) = engine.children(parent)
                && let Some(child) = children.first()
            {
                return child.session_id;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
}

/// How the first run of `session` ended.
async fn first_run(engine: &Engine, session: SessionId) -> RunOutcome {
    let event = await_event(engine, session, "the subagent's run", |event| {
        matches!(&event.payload, EventPayload::RunFinished { .. })
    })
    .await;
    match event.payload {
        EventPayload::RunFinished {
            outcome: Open::Known(outcome),
        } => outcome,
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_agents_subagent_is_a_child_session_with_its_own_work() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let outcome = turn(
        engine,
        session,
        "first",
        "subagent reviewer check the tests",
    )
    .await;
    assert_eq!(final_text(&outcome), "subagent done");
    let child = subagent_of(engine, session).await;
    let outcome = first_run(engine, child).await;
    assert_eq!(final_text(&outcome), "subagent says: check the tests");
    let logged = events(engine, child);
    // A child of the session, recorded as the agent's own subagent.
    assert!(logged.iter().any(|event| matches!(
        &event.payload,
        EventPayload::SessionCreated {
            origin: SessionOrigin::Delegated { parent_session_id, depth: 1, .. },
            ..
        } if *parent_session_id == session
    )));
    assert!(logged.iter().any(|event| matches!(
        &event.payload,
        EventPayload::AcpSessionStarted { record } if record.how == AcpSessionStart::Subagent
    )));
    // Its run started with its task, which never went to the agent.
    assert!(logged.iter().any(|event| matches!(
        &event.payload,
        EventPayload::ProducerMessageAccepted {
            producer_owner: ProducerOwner::AcpAgent { sender: None, .. },
            description,
            body,
            ..
        } if description
            .as_str()
            .starts_with("Message from parent agent ")
            && body.as_plain_text() == "check the tests"
    )));
    assert!(logged.iter().any(|event| matches!(
        &event.payload,
        EventPayload::ToolCallStarted { start } if start.presentation.title.as_str() == "Read notes.txt"
    )));
    let children = engine.children(session).unwrap();
    assert_eq!(
        children[0].title.as_ref().map(|title| title.as_str()),
        Some("reviewer")
    );
    assert_eq!(prompts(&acp).len(), 1, "the subagent got no prompt");
    // The parent shows the task it gave, naming the subagent; the subagent
    // shows it once, as what its run started with.
    let messages = |session| {
        events(engine, session)
            .into_iter()
            .filter_map(|event| match event.payload {
                EventPayload::AcpSessionUpdated { update } => update.session_message,
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        messages(session),
        [cookie_agent_protocol::AcpSessionMessage {
            direction: cookie_agent_protocol::AcpMessageDirection::Sent,
            peer: Some("reviewer".into()),
            peer_session: Some(child),
            text: "check the tests".into(),
        }]
    );
    assert_eq!(messages(child), []);
    // Its parent got no report of it: the parent agent has its result.
    assert!(!events(engine, session).iter().any(|event| matches!(
        &event.payload,
        EventPayload::ProducerMessageAccepted {
            producer_owner: ProducerOwner::Subagent { .. },
            ..
        }
    )));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subagents_report_to_an_idle_session_is_labelled_a_subagent_message_and_names_it() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    turn(
        engine,
        session,
        "first",
        "subagent-report reviewer 0.3 all tests pass",
    )
    .await;
    let child = subagent_of(engine, session).await;
    // The report starts a wake of the idle session.
    let accepted = await_event(engine, session, "the report's wake", |event| {
        matches!(
            &event.payload,
            EventPayload::ProducerMessageAccepted {
                producer_owner: ProducerOwner::AcpAgent {
                    sender: Some(_),
                    ..
                },
                ..
            }
        )
    })
    .await;
    let EventPayload::ProducerMessageAccepted {
        producer_owner: ProducerOwner::AcpAgent { sender, .. },
        description,
        body,
        ..
    } = accepted.payload
    else {
        unreachable!()
    };
    // It names the subagent, not the session's parent (it has none).
    assert_eq!(sender, Some(child));
    assert_eq!(body.as_plain_text(), "all tests pass");
    let source = description
        .as_str()
        .strip_prefix(cookie_agent_protocol::AGENT_MESSAGE_DESCRIPTION_PREFIX)
        .expect("a message from another agent");
    assert_eq!(
        source,
        cookie_agent_protocol::message_source(
            cookie_agent_protocol::MessageSource::Child,
            Some("reviewer"),
            child,
        )
    );
    assert!(!source.contains(&session.to_string()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subagents_report_during_a_turn_records_the_subagents_session() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    turn(
        engine,
        session,
        "first",
        "subagent-report-now reviewer all tests pass",
    )
    .await;
    let child = subagent_of(engine, session).await;
    let received = events(engine, session)
        .into_iter()
        .filter_map(|event| match event.payload {
            EventPayload::AcpSessionUpdated { update } => update.session_message,
            _ => None,
        })
        .find(|message| message.direction == cookie_agent_protocol::AcpMessageDirection::Received)
        .expect("the report, recorded in the turn");
    assert_eq!(received.peer_session, Some(child));
    assert_eq!(received.text, "all tests pass");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_to_an_idle_root_session_from_a_session_it_cannot_name_names_no_parent() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    turn(
        engine,
        session,
        "first",
        "stranger-report 0.3 done elsewhere",
    )
    .await;
    let accepted = await_event(engine, session, "the message's wake", |event| {
        matches!(
            &event.payload,
            EventPayload::ProducerMessageAccepted {
                producer_owner: ProducerOwner::AcpAgent { .. },
                ..
            }
        )
    })
    .await;
    let EventPayload::ProducerMessageAccepted {
        producer_owner: ProducerOwner::AcpAgent { sender, .. },
        description,
        body,
        ..
    } = accepted.payload
    else {
        unreachable!()
    };
    assert_eq!(sender, None);
    assert_eq!(body.as_plain_text(), "done elsewhere");
    // A root session has no parent to name, least of all itself.
    let parent = cookie_agent_protocol::message_source(
        cookie_agent_protocol::MessageSource::Parent,
        None,
        session,
    );
    assert!(
        !description.as_str().contains(&parent),
        "{}",
        description.as_str()
    );
    assert!(!description.as_str().contains(&session.to_string()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subagents_permission_request_is_decided_in_its_session() {
    let document = "---\ndescription: Fixture with rules\nmode: all\nacp: {}\npermissions:\n  bash: { \"git *\": allow, \"*\": deny }\n---\n";
    let acp = acp_fixture(&[], &[("fixture.md", document)]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    turn(engine, session, "first", "subagent-ask execute git log").await;
    let child = subagent_of(engine, session).await;
    let outcome = first_run(engine, child).await;
    assert_eq!(final_text(&outcome), "subagent asked: yes");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subagent_takes_no_messages() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    turn(engine, session, "first", "subagent reviewer look").await;
    let child = subagent_of(engine, session).await;
    first_run(engine, child).await;
    wait_for_session_not_running(engine, child).await;
    let outcome = turn(engine, child, "message", "say hello").await;
    assert!(
        matches!(&outcome, RunOutcome::Failed { error, .. }
            if error.as_str().contains("takes no messages")),
        "{outcome:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn cookies_and_the_agents_own_subagents_show_and_stop_side_by_side() {
    let document = "---\ndescription: Fixture that delegates\nmode: all\nacp: {}\npermissions:\n  subagent: { fixture: allow }\n---\n";
    let acp = acp_fixture(&[], &[("fixture.md", document)]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    // One of cookie's subagents, through the bridge, then one of the
    // agent's own, still working.
    let call = format!(
        "mcp call delegate_subagent {}",
        serde_json::json!({
            "description": "Child turn",
            "prompt": "say from the child",
            "agent": "fixture",
        })
    );
    let outcome = turn(engine, session, "delegate", &call).await;
    assert!(final_text(&outcome).contains("from the child"));
    turn(engine, session, "native", "subagent-wait waiter").await;
    let native = with_watchdog("the agent's subagent working", async {
        loop {
            // Its run lists as background work once it has started, a
            // moment after its status says so.
            if let Some(child) = engine.children(session).unwrap().into_iter().find(|child| {
                child.title.as_ref().map(|title| title.as_str()) == Some("waiter")
                    && child.status == cookie_agent_protocol::SessionStatus::Running
            }) && !engine.background_calls(session).is_empty()
            {
                return child.session_id;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    // Both show under the session.
    let mut titles = engine
        .children(session)
        .unwrap()
        .into_iter()
        .filter_map(|child| child.title.map(|title| title.as_str().to_owned()))
        .collect::<Vec<_>>();
    titles.sort();
    assert_eq!(titles, ["Child turn", "waiter"]);
    assert_eq!(engine.tree(session).unwrap().children.len(), 2);
    // The working one is background work of the session, as a subagent of
    // the agent's own, and Stop stops its turn.
    let calls = engine.background_calls(session);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].tool, "subagent");
    assert_eq!(calls[0].display.as_deref(), Some("waiter"));
    engine
        .stop_background_as_user(session, &calls[0].job)
        .await
        .expect("the subagent's turn stops");
    let outcome = first_run(engine, native).await;
    assert!(
        matches!(outcome, RunOutcome::Cancelled { .. }),
        "{outcome:?}"
    );
    // The agent logs what it reads on its own time.
    with_watchdog("the agent told to cancel its subagent", async {
        while !acp.received().iter().any(|message| {
            message["method"] == "session/cancel"
                && message["params"]["sessionId"]
                    .as_str()
                    .is_some_and(|id| id.ends_with("-sub"))
        }) {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(engine.background_calls(session).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn clean_shutdown_interrupts_a_nested_acp_run() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let root = engine.create_session(selection()).unwrap().session_id;
    turn(engine, root, "publish", "say ready").await;
    let child = super::super::messaging::tree_session(engine, root, root, 1);
    let workspace = private_tempdir();
    engine
        .attach_runtime(
            child,
            "local",
            None,
            Some(workspace.path().to_owned()),
            origin(),
        )
        .await
        .expect("the nested agent's host attaches");
    turn(engine, child, "nested", "subagent-wait waiter").await;
    let grandchild = subagent_of(engine, child).await;
    await_projection(
        engine,
        grandchild,
        "nested ACP subagent working",
        |projection| projection.status == cookie_agent_protocol::SessionStatus::Running,
    )
    .await;

    engine.shutdown().await;
    let logged = events(engine, grandchild);
    let finishes = logged
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::RunFinished { outcome } => Some((event.origin.as_ref(), outcome)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(
        matches!(
            finishes.as_slice(),
            [(_, Open::Known(RunOutcome::Interrupted { .. }))]
        ),
        "{finishes:?}"
    );
    let (origin, outcome) = finishes[0];
    assert_eq!(
        cookie_agent_protocol::restart_end(origin, outcome),
        Some(cookie_agent_protocol::RestartHow::Shutdown),
    );
    assert!(!logged.iter().any(|event| matches!(
        event.payload,
        EventPayload::AutomaticRunsHeld { .. }
            | EventPayload::ProducerMessageAccepted {
                producer_owner: ProducerOwner::Restart {},
                ..
            }
    )));
}

/// The cookie tool calls `session` recorded, by the tool's name.
fn cookie_calls(engine: &Engine, session: SessionId) -> Vec<String> {
    events(engine, session)
        .into_iter()
        .filter_map(|event| match event.payload {
            EventPayload::ToolCallStarted { start } => Some(start.presentation.tool.name.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subagent_shows_only_what_its_agent_gives_it() {
    let document =
        "---\ndescription: Fixture with a body\nmode: all\nacp: {}\n---\nYou review changes.\n";
    let acp = acp_fixture(&[], &[("fixture.md", document)]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    turn(engine, session, "first", "subagent reviewer look").await;
    let child = subagent_of(engine, session).await;
    first_run(engine, child).await;
    let logged = events(engine, child);
    // No memory snapshot: the agent gives its subagent none of cookie's.
    assert!(
        !logged
            .iter()
            .any(|event| matches!(event.payload, EventPayload::MemoryLoaded { .. }))
    );
    // The context went ahead of the parent's first message, which the
    // subagent does not get.
    assert!(!logged.iter().any(|event| matches!(
        &event.payload,
        EventPayload::AcpSessionUpdated { update } if update.prompt_context.is_some()
    )));
    // Its tools are its parent's bridge's.
    let published = |session| {
        events(engine, session)
            .into_iter()
            .rev()
            .find_map(|event| match event.payload {
                EventPayload::ModelToolsPublished { tool_names, .. } => Some(tool_names),
                _ => None,
            })
    };
    assert!(published(session).is_some());
    assert_eq!(published(child), published(session));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subagent_of_an_agent_that_takes_a_system_prompt_inherits_it() {
    let document =
        "---\ndescription: Fixture with a body\nmode: all\nacp: {}\n---\nYou review changes.\n";
    let acp = acp_fixture(
        &[("ACP_FIXTURE_SYSTEM_PROMPT", "1")],
        &[("fixture.md", document)],
    )
    .await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    turn(engine, session, "first", "subagent reviewer look").await;
    let child = subagent_of(engine, session).await;
    first_run(engine, child).await;
    let context = |session| {
        events(engine, session)
            .into_iter()
            .find_map(|event| match event.payload {
                EventPayload::AcpSessionUpdated { update } => update.prompt_context,
                _ => None,
            })
    };
    let parent = context(session).expect("the parent's system prompt");
    assert_eq!(
        parent.first().map(String::as_str),
        Some("You review changes.\n")
    );
    assert_eq!(
        context(child),
        Some(parent),
        "the parent's, as the agent hands it on"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subagents_call_of_cookies_tools_shows_once_in_its_own_session() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    turn(
        engine,
        session,
        "first",
        r#"subagent-mcp memory_search {"query": "notes"}"#,
    )
    .await;
    let child = subagent_of(engine, session).await;
    let outcome = first_run(engine, child).await;
    assert!(
        final_text(&outcome).starts_with("subagent result: "),
        "{outcome:?}"
    );
    assert!(
        final_text(&outcome).ends_with("error: False"),
        "{outcome:?}"
    );
    // Cookie's call, in the subagent's session, and not the agent's report
    // of it there or a call in the parent's.
    assert_eq!(cookie_calls(engine, child), ["memory_search"]);
    assert!(
        !cookie_calls(engine, session).contains(&"memory_search".to_owned()),
        "{:?}",
        cookie_calls(engine, session)
    );
}

/// A subagent's call of cookie's tools, made with `word` (the fixture's
/// `subagent-mcp` names the call it reported, `subagent-mcp-unnamed` does
/// not), while the subagent's runner is held as it reaches the agent's
/// report of the call, as a slow write before it would hold it: the bridge
/// call still goes to the subagent's session, not to the parent's after a
/// wait, and runs there under its rules once the runner goes on.
async fn a_held_subagents_call_runs_in_its_own_session(word: &str) {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let (reached, release) = engine.inner.test_hooks.hold_acp_subagent_tool_call();
    let session = engine.create_session(selection()).unwrap().session_id;
    let run = start(
        engine,
        session,
        "first",
        &format!(r#"{word} memory_search {{"query": "notes"}}"#),
    )
    .await;
    let child = subagent_of(engine, session).await;
    with_watchdog("the subagent's runner held at the call", reached)
        .await
        .expect("the hold is reached");
    // Given its session while the runner that would have reported it is
    // still held.
    let attributed = crate::eventually::eventually_some(
        std::time::Duration::from_secs(30),
        "the bridge call given a session",
        || {
            let attributed = engine.inner.test_hooks.bridge_attributions();
            (!attributed.is_empty()).then_some(attributed)
        },
    )
    .await;
    assert_eq!(attributed, [child]);
    release.notify_one();
    let outcome = first_run(engine, child).await;
    assert!(
        final_text(&outcome).ends_with("error: False"),
        "{outcome:?}"
    );
    assert_eq!(
        final_text(&finished(engine, session, run).await),
        "subagent done"
    );
    assert_eq!(cookie_calls(engine, child), ["memory_search"]);
    assert!(
        !cookie_calls(engine, session).contains(&"memory_search".to_owned()),
        "{:?}",
        cookie_calls(engine, session)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subagents_named_call_waits_for_its_report_not_its_runner() {
    a_held_subagents_call_runs_in_its_own_session("subagent-mcp").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subagents_unnamed_call_goes_by_its_report_not_its_runner() {
    a_held_subagents_call_runs_in_its_own_session("subagent-mcp-unnamed").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_codex_names_waits_for_its_own_report_beside_another_open_one() {
    // The parent has an open report of the same tool, and the subagent's
    // report trails its call: by the tool alone the call would take the
    // parent's report. Codex's `_meta` `callId` names the subagent's.
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let run = start(
        engine,
        session,
        "first",
        r#"subagent-mcp-codex memory_search {"query": "notes"}"#,
    )
    .await;
    let child = subagent_of(engine, session).await;
    let outcome = first_run(engine, child).await;
    assert!(
        final_text(&outcome).ends_with("error: False"),
        "{outcome:?}"
    );
    assert_eq!(engine.inner.test_hooks.bridge_attributions(), [child]);
    assert_eq!(
        final_text(&finished(engine, session, run).await),
        "subagent done"
    );
    assert_eq!(cookie_calls(engine, child), ["memory_search"]);
    assert!(
        !cookie_calls(engine, session).contains(&"memory_search".to_owned()),
        "{:?}",
        cookie_calls(engine, session)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subagents_call_its_rules_do_not_offer_runs_in_the_parent_and_shows_there_only() {
    // The document denies cron; the parent's session allows it, the
    // subagent's does not.
    let document = "---\ndescription: Fixture without cron\nmode: all\nacp: {}\npermissions:\n  cron: deny\n---\nFixture.\n";
    let acp = acp_fixture(&[], &[("fixture.md", document)]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    engine
        .append(
            session,
            None,
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::SessionPermissionOverlaySet {
                overlay: cookie_agent_protocol::SessionPermissionOverlay {
                    reviewer_rules: Vec::new(),
                    suggestions: Vec::new(),
                    rules: vec![cookie_agent_protocol::PermissionRule::new(
                        cookie_agent_protocol::PermissionAction::CRON,
                        cookie_agent_protocol::WildcardPattern::new("*").unwrap(),
                        cookie_agent_protocol::PermissionEffect::Allow,
                    )],
                },
            },
        )
        .await
        .unwrap();
    turn(engine, session, "first", "subagent-mcp cron_list {}").await;
    let child = subagent_of(engine, session).await;
    let outcome = first_run(engine, child).await;
    assert!(
        final_text(&outcome).ends_with("error: False"),
        "{outcome:?}"
    );
    assert_eq!(cookie_calls(engine, child), Vec::<String>::new());
    assert!(cookie_calls(engine, session).contains(&"cron_list".to_owned()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_turn_that_left_a_subagent_working_is_not_pushed_when_it_ends() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let mut signals = engine.subscribe_push_signals();
    let session = engine.create_session(selection()).unwrap().session_id;
    // The agent's turn ends at once, its own subagent still working.
    turn(engine, session, "native", "subagent-wait waiter").await;
    let job = with_watchdog("the agent's subagent working", async {
        loop {
            if let Some(call) = engine.background_calls(session).into_iter().next() {
                return call.job;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    engine
        .stop_background_as_user(session, &job)
        .await
        .expect("the subagent's turn stops");
    let native = subagent_of(engine, session).await;
    first_run(engine, native).await;
    // The subagent is done, and the turn that left it working is still not
    // pushed.
    let late = tokio::time::timeout(std::time::Duration::from_millis(500), signals.recv()).await;
    assert!(
        !matches!(late, Ok(Ok(crate::PushSignal::Settled(_)))),
        "a settle for the turn: {late:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn cold_tree_browsing_keeps_reserved_and_acp_children_without_recovery() {
    let document = "---\ndescription: Fixture that delegates\nmode: all\nacp: {}\npermissions:\n  subagent: { fixture: allow }\n---\n";
    let acp = acp_fixture(&[], &[("fixture.md", document)]).await;
    let engine = acp.engine();
    let root = engine.create_session(selection()).unwrap().session_id;
    turn(engine, root, "publish", "say ready").await;
    let metadata = |session| {
        engine
            .inner
            .store
            .resolve_dir(session)
            .unwrap()
            .join(crate::session::SESSION_META_FILE)
    };
    let before_delegation = std::fs::read(metadata(root)).unwrap();
    let call = format!(
        "mcp call delegate_subagent {}",
        serde_json::json!({
            "description": "Cookie's child",
            "prompt": "say from the child",
            "agent": "fixture",
        })
    );
    turn(engine, root, "delegate", &call).await;
    let reserved = subagent_of(engine, root).await;
    turn(engine, root, "native", "subagent reviewer check the tests").await;
    let reviewer = engine
        .children(root)
        .unwrap()
        .into_iter()
        .find(|child| child.session_id != reserved)
        .unwrap()
        .session_id;
    first_run(engine, reviewer).await;
    let orphan = super::super::messaging::tree_session(engine, root, root, 1);
    engine
        .inner
        .store
        .append(
            orphan,
            None,
            origin(),
            EventPayload::SessionPermissionOverlaySet {
                overlay: cookie_agent_protocol::SessionPermissionOverlay::default(),
            },
        )
        .expect("publish a filed child without a reservation");
    engine.shutdown().await;

    let workspace = acp.fixture._directory.path();
    let open = || crate::session::SessionStore::open(&workspace.join("data"), workspace).unwrap();
    let assert_children = |store: &crate::session::SessionStore| {
        let tree = store.browse_tree(root).expect("display tree");
        assert_eq!(tree.children.len(), 2);
        assert!(
            tree.children
                .iter()
                .any(|node| node.session.session_id == reserved)
        );
        let reviewer = tree
            .children
            .iter()
            .find(|node| node.session.session_id == reviewer)
            .expect("the ACP reviewer is visible");
        assert_eq!(
            reviewer.session.status,
            cookie_agent_protocol::SessionStatus::Completed
        );
        assert!(!store.is_tree_loaded(root));
        assert!(!store.is_owned(root));
        assert_eq!(
            store.log_open_count(reserved),
            0,
            "settled child is metadata-only"
        );
        assert_eq!(
            store.log_open_count(orphan),
            0,
            "orphan with modern metadata needs no log"
        );
    };
    let cold = open();
    assert_children(&cold);
    assert_eq!(cold.log_open_count(root), 0);
    assert_eq!(cold.log_open_count(reviewer), 0);

    // A physically replaced but stale cache can look newer than the events
    // file. Its old fingerprint must not hide the later reservation.
    std::fs::write(metadata(root), before_delegation).unwrap();
    let stale = open();
    assert_children(&stale);
    assert_eq!(stale.log_open_count(root), 1);
    assert_eq!(stale.log_open_count(reviewer), 0);

    // Older metadata has no display facts. Fold the parent and any
    // unconfirmed ACP leaf, not all of its settled native children.
    for session in [root, reviewer, reserved] {
        let path = metadata(session);
        let mut meta: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        meta.as_object_mut().unwrap().remove("browse");
        std::fs::write(path, serde_json::to_vec(&meta).unwrap()).unwrap();
    }
    let legacy = open();
    assert_children(&legacy);
    assert_eq!(legacy.log_open_count(root), 1);
    assert_eq!(legacy.log_open_count(reviewer), 1);
}

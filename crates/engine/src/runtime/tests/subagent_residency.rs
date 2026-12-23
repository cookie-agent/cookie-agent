use std::sync::Arc;

use cookie_agent_protocol::{
    ApprovalId, ClientRenameId, ClientRunId, EventPayload, RunStartParams, SessionStatus,
    SessionTitle, SessionTitleChange,
};

use super::support::*;

#[tokio::test]
async fn foreground_delegate_and_its_fork_page_after_delayed_compaction_releases() {
    let (endpoint, responses, captured) = scripted_channel_server(4).await;
    for response in [
        MatchedScriptedResponse::last_message_contains(
            "delegate this task",
            scripted_tool_body(
                "delegate-call",
                "delegate_subagent",
                serde_json::json!({
                    "agent": "worker", "description": "Write report", "prompt": "write report"
                }),
            ),
        ),
        MatchedScriptedResponse::last_message_contains(
            "write report",
            scripted_text_body("delegated child report"),
        ),
        MatchedScriptedResponse::last_message_role(
            "tool",
            scripted_text_body("parent accepted child report"),
        ),
        MatchedScriptedResponse::last_message_contains(
            crate::runtime::compaction::COMPACTION_PROMPT_INTRO,
            scripted_text_body("Compacted child report"),
        ),
    ] {
        responses.send(response).expect("scripted response");
    }
    // Room for the child's tool definitions beside its summary, so the
    // compaction commits whatever their descriptions weigh.
    let (fixture, selection) =
        custom_fixture_with_endpoint_primary_internal_concurrency_and_context(
            &endpoint,
            "---\ndescription: Primary test agent\nmode: primary\nenabled: true\nmodels: [{ model: \"custom.test/group/model\", variant: base }]\npermissions:\n  subagent:\n    worker: allow\n---\nTest prompt.\n",
            None,
            None,
            false,
            None,
            None,
            32_768,
            None,
        );
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Base,
        Arc::new(TestDelegateProvider {
            engine: fixture.engine.clone(),
        }),
    );
    let parent = fixture
        .engine
        .create_session(selection.clone())
        .expect("parent session");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: parent.session_id,
                client_run_id: cookie_agent_protocol::ClientRunId::new("scripted-delegation")
                    .expect("run ID"),
                selection,
                content: "delegate this task".to_owned().into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("accepted parent run");
    await_projection(
        &fixture.engine,
        parent.session_id,
        "delegation completion",
        |projection| projection.status == SessionStatus::Completed,
    )
    .await;
    let children = fixture
        .engine
        .children(parent.session_id)
        .expect("children");
    assert_eq!(children.len(), 1);
    let child = fixture
        .engine
        .get_session(children[0].session_id)
        .expect("child session");
    assert_eq!(
        child.status,
        cookie_agent_protocol::SessionStatus::Completed
    );
    assert!(
        fixture
            .engine
            .delegation_finished_for_test(child.session_id),
        "foreground state: {}",
        fixture.engine.delegation_state_for_test(child.session_id)
    );
    assert!(
        fixture
            .engine
            .subagent_eviction_eligible_for_test(child.session_id, std::time::Duration::ZERO)
    );
    let (janitor_reached, janitor_release) = fixture
        .engine
        .install_janitor_before_barrier_hook_for_test();
    let janitor_engine = fixture.engine.clone();
    let janitor = tokio::spawn(async move {
        janitor_engine
            .evict_idle_subagents_for_test(0, std::time::Duration::ZERO)
            .await
    });
    tokio::time::timeout(test_timeout(EVENT_WATCHDOG_SECONDS), janitor_reached)
        .await
        .expect("janitor pre-barrier hook timeout")
        .expect("janitor reached pre-barrier hook");
    let (compaction_reached, compaction_release) =
        fixture.engine.install_compaction_execution_hook_for_test();
    let compaction = fixture
        .engine
        .enqueue_compact_without_residency_for_test(child.session_id)
        .await
        .expect("queue compaction ahead of eviction barrier");
    tokio::time::timeout(test_timeout(EVENT_WATCHDOG_SECONDS), compaction_reached)
        .await
        .expect("compaction execution hook timeout")
        .expect("detached compaction reached delay hook");
    janitor_release.notify_waiters();
    assert!(
        janitor
            .await
            .expect("janitor task")
            .expect("janitor result")
            .is_empty()
    );
    assert!(fixture.engine.inner.store.is_resident(child.session_id));
    assert!(
        fixture
            .engine
            .compaction_reserved_for_test(child.session_id)
    );
    compaction_release.notify_waiters();
    let compacted = with_watchdog("compaction reply", compaction)
        .await
        .expect("compaction task")
        .expect("compaction succeeds");
    assert!(compacted.compacted);
    let requests = with_watchdog("delegation and compaction server", captured)
        .await
        .expect("scripted server");
    assert_eq!(requests.len(), 4);
    assert!(
        !fixture
            .engine
            .compaction_reserved_for_test(child.session_id)
    );
    let child_tip = fixture
        .engine
        .inner
        .store
        .get(child.session_id)
        .expect("child before fork")
        .meta
        .last_event_seq;
    let fork = fixture
        .engine
        .fork_session(
            child.session_id,
            child_tip,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
            None,
        )
        .await
        .expect("fork terminal delegated child");
    assert!(fixture.engine.inner.store.is_resident(fork.session));
    assert!(!fixture.engine.actor_resident_for_test(fork.session));
    assert!(matches!(
        fixture
            .engine
            .inner
            .store
            .get(fork.session)
            .expect("delegated fork projection")
            .meta
            .origin,
        cookie_agent_protocol::SessionOrigin::Delegated { .. }
    ));
    let evicted = fixture
        .engine
        .evict_idle_subagents_for_test(0, std::time::Duration::ZERO)
        .await
        .expect("foreground child and delegated fork paging");
    assert_eq!(evicted.len(), 2);
    assert!(evicted.contains(&child.session_id));
    assert!(evicted.contains(&fork.session));
    assert!(!fixture.engine.inner.store.is_resident(child.session_id));
    assert!(!fixture.engine.inner.store.is_resident(fork.session));
    assert!(!fixture.engine.actor_resident_for_test(fork.session));
    assert!(fixture.engine.inner.store.is_resident(parent.session_id));
    let entries = fixture.engine.inner.delegation_events.entries();
    assert_eq!(entries.len(), 1);
    assert!(entries[0].started);
    assert!(entries[0].child_run_id.is_some());
    fixture.engine.shutdown().await;

    let reopened = reopen_engine(&fixture);
    assert_eq!(
        reopened
            .get_session(parent.session_id)
            .expect("reopened parent")
            .status,
        cookie_agent_protocol::SessionStatus::Completed
    );
    assert_eq!(
        reopened
            .get_session(child.session_id)
            .expect("reopened child")
            .status,
        cookie_agent_protocol::SessionStatus::Completed
    );
    assert_eq!(reopened.inner.delegation_events.entries().len(), 1);
    reopened.shutdown().await;
}

#[tokio::test]
async fn subagent_residency_pages_oldest_idle_and_reopens_transparently() {
    let (endpoint, responses, server) = scripted_channel_server(12).await;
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
        .expect("paging parent");
    let mut children = Vec::new();

    for index in 0..3 {
        let parent_input = format!("create paging child {index}");
        let child_prompt = format!("paging child task {index}");
        await_projection(
            &fixture.engine,
            parent.session_id,
            "parent producer deliveries settled before next paging run",
            |parent| {
                parent.status != SessionStatus::Running
                    && crate::goal_projection::GoalProducerProjection::from_events(
                        &parent.log.event_snapshot(),
                    )
                    .messages
                    .iter()
                    .all(|message| message.consumed || message.discarded)
            },
        )
        .await;
        responses
            .send(MatchedScriptedResponse::last_message_contains(
                &parent_input,
                scripted_tool_body(
                    &format!("paging-delegate-{index}"),
                    "delegate_subagent",
                    serde_json::json!({
                        "agent":"worker",
                        "description":format!("Paging child {index}"),
                        "prompt":child_prompt,
                        "background":true
                    }),
                ),
            ))
            .expect("paging tool response");
        responses
            .send(MatchedScriptedResponse::last_message_contains(
                &child_prompt,
                scripted_text_body(&format!("paging child result {index}")),
            ))
            .expect("paging child response");
        responses
            .send(MatchedScriptedResponse::last_message_role(
                "tool",
                scripted_text_body(&format!("parent after paging child {index}")),
            ))
            .expect("paging parent response");
        fixture
            .engine
            .start_run(
                RunStartParams {
                    reset_fallback: false,
                    session: parent.session_id,
                    client_run_id: ClientRunId::new(format!("paging-parent-{index}"))
                        .expect("run ID"),
                    selection: selection.clone(),
                    content: parent_input.into(),
                },
                cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
            )
            .await
            .expect("paging parent run");
        let child_id = await_session_change(
            &fixture.engine,
            parent.session_id,
            "paging child completion and teaser",
            || {
                let known = fixture
                    .engine
                    .children(parent.session_id)
                    .expect("children");
                if let Some(child) = known.iter().find(|child| {
                    child.status == SessionStatus::Completed
                        && !children.contains(&child.session_id)
                }) && fixture
                    .engine
                    .get_session(parent.session_id)
                    .is_ok_and(|parent| parent.status == SessionStatus::Completed)
                {
                    let notified = delegation_notified(
                        &fixture
                            .engine
                            .inner
                            .store
                            .get(parent.session_id)
                            .expect("paging parent projection")
                            .log
                            .events(),
                        child.session_id,
                    );
                    if notified {
                        return Some(child.session_id);
                    }
                }
                None
            },
        )
        .await;
        children.push(child_id);
    }
    // The last child's report wakes the parent, as each one before did.
    // That run must be over before the eviction hook below blocks the
    // store's synchronous readers, or it blocks the test's only worker.
    await_projection(
        &fixture.engine,
        parent.session_id,
        "parent producer deliveries settled before paging",
        |parent| {
            parent.status != SessionStatus::Running
                && crate::goal_projection::GoalProducerProjection::from_events(
                    &parent.log.event_snapshot(),
                )
                .messages
                .iter()
                .all(|message| message.consumed || message.discarded)
        },
    )
    .await;

    assert_eq!(
        fixture.engine.inner.store.resident_subagent_counts()[&parent.session_id],
        3
    );
    assert!(
        fixture
            .engine
            .evict_idle_subagents_for_test(0, std::time::Duration::from_secs(60 * 60))
            .await
            .expect("recent soft-cap pass")
            .is_empty()
    );
    assert!(
        fixture
            .engine
            .evict_idle_subagents_for_test(3, std::time::Duration::ZERO)
            .await
            .expect("under-cap pass")
            .is_empty()
    );
    let (transition_reached, release_transition) = fixture
        .engine
        .inner
        .store
        .install_eviction_transition_hook_for_test();
    let janitor_engine = fixture.engine.clone();
    let runtime = tokio::runtime::Handle::current();
    let janitor = tokio::task::spawn_blocking(move || {
        runtime.block_on(janitor_engine.evict_idle_subagents_for_test(1, std::time::Duration::ZERO))
    });
    let transitioning = tokio::time::timeout(std::time::Duration::from_secs(1), transition_reached)
        .await
        .expect("eviction transition hook timeout")
        .expect("eviction transition reached hook");

    let parent_session_id = parent.session_id;
    let (list_ready, list_started) = tokio::sync::oneshot::channel();
    let list_engine = fixture.engine.clone();
    let list_task = tokio::task::spawn_blocking(move || {
        let _ = list_ready.send(());
        list_engine.list_sessions()
    });
    let (children_ready, children_started) = tokio::sync::oneshot::channel();
    let children_engine = fixture.engine.clone();
    let children_task = tokio::task::spawn_blocking(move || {
        let _ = children_ready.send(());
        children_engine
            .children(parent_session_id)
            .expect("children")
    });
    let (tree_ready, tree_started) = tokio::sync::oneshot::channel();
    let tree_engine = fixture.engine.clone();
    let tree_task = tokio::task::spawn_blocking(move || {
        let _ = tree_ready.send(());
        tree_engine.tree(parent_session_id)
    });
    let (list_started, children_started, tree_started) =
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            tokio::join!(list_started, children_started, tree_started)
        })
        .await
        .expect("listing calls did not start");
    list_started.expect("list call started");
    children_started.expect("children call started");
    tree_started.expect("tree call started");
    // A short real-time window is intentional: these are negative assertions
    // that the synchronous readers remain blocked by the transition lock.
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    assert!(!list_task.is_finished());
    assert!(!children_task.is_finished());
    assert!(!tree_task.is_finished());
    release_transition
        .send(())
        .expect("release eviction transition");

    let evicted = tokio::time::timeout(std::time::Duration::from_secs(2), janitor)
        .await
        .expect("transition janitor timeout")
        .expect("transition janitor task")
        .expect("oldest-idle paging");
    let listed = tokio::time::timeout(std::time::Duration::from_secs(2), list_task)
        .await
        .expect("list task timeout")
        .expect("list task");
    let listed_children = tokio::time::timeout(std::time::Duration::from_secs(2), children_task)
        .await
        .expect("children task timeout")
        .expect("children task");
    let listed_tree = tokio::time::timeout(std::time::Duration::from_secs(2), tree_task)
        .await
        .expect("tree task timeout")
        .expect("tree task")
        .expect("session tree");
    assert!(
        listed
            .iter()
            .any(|session| session.session_id == parent_session_id)
    );
    assert!(
        listed
            .iter()
            .all(|session| session.session_id != transitioning)
    );
    assert!(
        listed_children
            .iter()
            .any(|child| child.session_id == transitioning)
    );
    assert!(
        listed_tree
            .children
            .iter()
            .any(|child| child.session.session_id == transitioning)
    );
    assert_eq!(evicted, children[..2]);
    assert!(!fixture.engine.inner.store.is_resident(children[0]));
    assert!(!fixture.engine.inner.store.is_resident(children[1]));
    assert!(fixture.engine.inner.store.is_resident(children[2]));
    assert!(!fixture.engine.actor_resident_for_test(children[0]));
    assert!(fixture.engine.inner.store.is_resident(parent.session_id));
    assert_eq!(fixture.engine.list_sessions().len(), 1);
    assert_eq!(
        fixture
            .engine
            .children(parent.session_id)
            .expect("children")
            .len(),
        3
    );

    let result = fixture
        .engine
        .get_subagent_result(
            parent.session_id,
            children[0],
            false,
            page_window(1, 20),
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .expect("get reopens evicted child");
    assert!(result.output.contains("paging child result 0"));
    assert!(fixture.engine.inner.store.is_resident(children[0]));
    assert!(!fixture.engine.actor_resident_for_test(children[0]));

    assert_eq!(
        fixture
            .engine
            .evict_idle_subagents_for_test(1, std::time::Duration::ZERO)
            .await
            .expect("evict before synchronized read-only reopen"),
        [children[0]]
    );
    let (read_reopened, release_read) = fixture.engine.install_read_only_reopen_hook_for_test();
    let read_engine = fixture.engine.clone();
    let read_child = children[0];
    let read = tokio::task::spawn_blocking(move || read_engine.get_session(read_child));
    tokio::time::timeout(std::time::Duration::from_secs(1), read_reopened)
        .await
        .expect("read-only reopen hook timeout")
        .expect("read-only reopen reached hook");
    assert!(fixture.engine.inner.store.is_resident(children[0]));
    assert_eq!(
        fixture
            .engine
            .evict_idle_subagents_for_test(1, std::time::Duration::ZERO)
            .await
            .expect("evict during synchronized read-only reopen"),
        [children[0]]
    );
    assert!(!fixture.engine.inner.store.is_resident(children[0]));
    release_read.send(()).expect("release read-only reopen");
    read.await
        .expect("concurrent read task")
        .expect("concurrent read-only reopen");
    assert!(!fixture.engine.actor_resident_for_test(children[0]));
    assert!(!fixture.engine.inner.store.is_resident(children[0]));
    fixture
        .engine
        .get_subagent_result(
            parent.session_id,
            children[0],
            false,
            page_window(1, 20),
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .expect("restore child after concurrent read and janitor");
    assert!(fixture.engine.inner.store.is_resident(children[0]));
    assert!(!fixture.engine.actor_resident_for_test(children[0]));

    let subscription_cursor = fixture
        .engine
        .inner
        .store
        .get(children[0])
        .expect("subscribed child projection")
        .meta
        .last_event_seq;
    let (initial, mut eviction_events) = fixture
        .engine
        .subscribe(children[0], Some(subscription_cursor))
        .await
        .expect("subscribe before paging");
    assert!(initial.events.is_empty());
    fixture
        .engine
        .append(
            children[0],
            None,
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::SessionTitleCommitted {
                input_through_seq: subscription_cursor,
                change: SessionTitleChange::UserSet {
                    title: SessionTitle::new("Buffered before paging").expect("buffered title"),
                    client_rename_id: ClientRenameId::new("buffered-before-paging")
                        .expect("buffered rename ID"),
                },
            },
        )
        .await
        .expect("queue unread event before paging");
    let buffered_seq = fixture
        .engine
        .inner
        .store
        .get(children[0])
        .expect("buffered child projection")
        .meta
        .last_event_seq;
    assert_eq!(
        fixture
            .engine
            .evict_idle_subagents_for_test(1, std::time::Duration::ZERO)
            .await
            .expect("subscribed child paging"),
        [children[0]]
    );
    assert!(matches!(
        tokio::time::timeout(std::time::Duration::from_secs(1), eviction_events.recv())
            .await
            .expect("buffered event timeout")
            .expect("buffered event"),
        cookie_agent_protocol::EventSubscriptionMessage::Event { event }
            if event.seq == buffered_seq
                && matches!(
                    &event.payload,
                    EventPayload::SessionTitleCommitted {
                        change: SessionTitleChange::UserSet { title, .. },
                        ..
                    } if title.as_str() == "Buffered before paging"
                )
    ));
    let gap_cursor =
        match tokio::time::timeout(std::time::Duration::from_secs(1), eviction_events.recv())
            .await
            .expect("eviction gap timeout")
            .expect("eviction gap")
        {
            cookie_agent_protocol::EventSubscriptionMessage::Gap {
                session_id,
                last_delivered_seq,
            } => {
                assert_eq!(session_id, children[0]);
                assert_eq!(last_delivered_seq, buffered_seq);
                last_delivered_seq
            }
            message => panic!("expected eviction gap, got {message:?}"),
        };
    assert!(!fixture.engine.actor_resident_for_test(children[0]));
    fixture
        .engine
        .append(
            children[0],
            None,
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::SessionTitleCommitted {
                input_through_seq: gap_cursor,
                change: SessionTitleChange::UserSet {
                    title: SessionTitle::new("Replay after paging").expect("replay title"),
                    client_rename_id: ClientRenameId::new("replay-after-paging")
                        .expect("replay rename ID"),
                },
            },
        )
        .await
        .expect("append after paging");
    let (replay, mut reopened_events) = fixture
        .engine
        .subscribe(children[0], Some(gap_cursor))
        .await
        .expect("resubscribe after paging");
    let replay_sequences = replay
        .events
        .iter()
        .map(|event| event.seq)
        .collect::<Vec<_>>();
    assert_eq!(replay_sequences, [gap_cursor + 1]);
    assert!(matches!(
        &replay.events[0].payload,
        EventPayload::SessionTitleCommitted {
            change: SessionTitleChange::UserSet { title, .. },
            ..
        } if title.as_str() == "Replay after paging"
    ));
    let replay_seq = replay.events[0].seq;
    fixture
        .engine
        .append(
            children[0],
            None,
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::SessionTitleCommitted {
                input_through_seq: replay_seq,
                change: SessionTitleChange::UserSet {
                    title: SessionTitle::new("Live after paging").expect("live title"),
                    client_rename_id: ClientRenameId::new("live-after-paging")
                        .expect("live rename ID"),
                },
            },
        )
        .await
        .expect("live append after paging");
    assert!(matches!(
        tokio::time::timeout(std::time::Duration::from_secs(1), reopened_events.recv())
            .await
            .expect("live event timeout")
            .expect("live event"),
        cookie_agent_protocol::EventSubscriptionMessage::Event { event }
            if event.seq == replay_seq + 1
                && matches!(
                    &event.payload,
                    EventPayload::SessionTitleCommitted {
                        change: SessionTitleChange::UserSet { title, .. },
                        ..
                    } if title.as_str() == "Live after paging"
                )
    ));
    assert!(matches!(
        reopened_events.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));

    fixture
        .engine
        .append(
            children[0],
            None,
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::UserInputAdmitted {
                content: "queued steer must stay resident".into(),
                client_input_id: None,
            },
        )
        .await
        .expect("pending steer marker");
    let steer_seq = fixture
        .engine
        .inner
        .store
        .log(children[0])
        .expect("child log")
        .event_snapshot()
        .last()
        .expect("steer admission")
        .seq;
    let pending_evictions = fixture
        .engine
        .evict_idle_subagents_for_test(0, std::time::Duration::ZERO)
        .await
        .expect("pending-input exclusion");
    assert!(!pending_evictions.contains(&children[0]));
    assert!(fixture.engine.inner.store.is_resident(children[0]));
    fixture
        .engine
        .append(
            children[0],
            None,
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::UserInputRecalled {
                user_input_seq: steer_seq,
                content: "queued steer must stay resident".into(),
            },
        )
        .await
        .expect("clear pending steer marker");

    fixture
        .engine
        .set_delegation_queued_for_test(children[0], true);
    assert!(
        fixture
            .engine
            .evict_idle_subagents_for_test(0, std::time::Duration::ZERO)
            .await
            .expect("queued exclusion")
            .is_empty()
    );
    fixture
        .engine
        .set_delegation_queued_for_test(children[0], false);
    fixture
        .engine
        .set_notification_sent_for_test(children[0], false);
    assert!(
        fixture
            .engine
            .evict_idle_subagents_for_test(0, std::time::Duration::ZERO)
            .await
            .expect("teaser exclusion")
            .is_empty()
    );
    fixture
        .engine
        .set_notification_sent_for_test(children[0], true);

    let (approval_sender, _approval_receiver) = tokio::sync::oneshot::channel();
    let pending_approval_id = ApprovalId::new_v7();
    fixture
        .engine
        .inner
        .approvals
        .pending
        .lock()
        .expect("pending approval lock")
        .insert(
            (children[0], pending_approval_id),
            crate::runtime::PendingApproval {
                sender: approval_sender,
                executor: Arc::new(tokio::sync::Mutex::new(None)),
                permission_overlay_epoch: 0,
                review: crate::runtime::approval::flow::PendingReview::Unreviewed,
            },
        );
    assert!(
        fixture
            .engine
            .evict_idle_subagents_for_test(0, std::time::Duration::ZERO)
            .await
            .expect("approval exclusion")
            .is_empty()
    );
    fixture
        .engine
        .inner
        .approvals
        .pending
        .lock()
        .expect("pending approval lock")
        .remove(&(children[0], pending_approval_id));

    assert_eq!(
        fixture
            .engine
            .evict_idle_subagents_for_test(0, std::time::Duration::ZERO)
            .await
            .expect("evict before result read"),
        [children[0]]
    );
    fixture
        .engine
        .get_subagent_result(
            parent.session_id,
            children[0],
            false,
            page_window(1, 20),
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .expect("terminal result read reopens the child transparently");
    assert!(fixture.engine.inner.store.is_resident(children[0]));
    fixture
        .engine
        .evict_idle_subagents_for_test(0, std::time::Duration::ZERO)
        .await
        .expect("evict before resume");

    await_projection(
        &fixture.engine,
        parent.session_id,
        "parent producer deliveries settled before explicit resume",
        |parent| {
            parent.status != SessionStatus::Running
                && crate::goal_projection::GoalProducerProjection::from_events(
                    &parent.log.event_snapshot(),
                )
                .messages
                .iter()
                .all(|message| message.consumed || message.discarded)
        },
    )
    .await;

    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "resume the evicted paging child",
            scripted_tool_body(
                "paging-resume",
                "delegate_subagent",
                serde_json::json!({
                    "agent":"worker",
                    "description":"Resume paged child",
                    "prompt":"resumed paging task",
                    "background":true,
                    "resume_session_id":children[0]
                }),
            ),
        ))
        .expect("paging resume response");
    responses
        .send(MatchedScriptedResponse::last_message_role(
            "tool",
            scripted_text_body("parent after paging resume"),
        ))
        .expect("paging resume parent response");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: parent.session_id,
                client_run_id: ClientRunId::new("paging-resume-parent").expect("run ID"),
                selection,
                content: "resume the evicted paging child".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("paging resume parent run");
    await_projection(
        &fixture.engine,
        children[0],
        "resumed child running",
        |child| {
            child.runs.len() == 2
                && child
                    .runs
                    .values()
                    .any(|run| run.status == SessionStatus::Running)
        },
    )
    .await;
    assert!(
        fixture
            .engine
            .evict_idle_subagents_for_test(0, std::time::Duration::ZERO)
            .await
            .expect("running exclusion")
            .is_empty()
    );
    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "resumed paging task",
            scripted_text_body("resumed paging result"),
        ))
        .expect("release resumed child");
    await_projection(
        &fixture.engine,
        children[0],
        "resumed paging child completion",
        |child| child.runs.len() == 2 && child.status == SessionStatus::Completed,
    )
    .await;
    assert_eq!(
        with_watchdog("server fixture completion", server)
            .await
            .expect("paging server")
            .len(),
        12
    );
    fixture.engine.shutdown().await;
}

/// Delegates one background child from `parent`, lets it and the parent run
/// to completion, and returns the child once its finish notice is recorded.
async fn delegate_idle_child(
    fixture: &Fixture,
    selection: &cookie_agent_protocol::RunSelection,
    responses: &tokio::sync::mpsc::UnboundedSender<MatchedScriptedResponse>,
    parent: cookie_agent_protocol::SessionId,
    label: &str,
    known: &[cookie_agent_protocol::SessionId],
) -> cookie_agent_protocol::SessionId {
    let parent_input = format!("create child {label}");
    let child_prompt = format!("child task {label}");
    // A finished child's notice runs the parent once more; wait for that
    // delivery to settle so the next run is not refused as already running.
    await_projection(
        &fixture.engine,
        parent,
        "parent producer deliveries settled before the next run",
        |parent| {
            parent.status != SessionStatus::Running
                && crate::goal_projection::GoalProducerProjection::from_events(
                    &parent.log.event_snapshot(),
                )
                .messages
                .iter()
                .all(|message| message.consumed || message.discarded)
        },
    )
    .await;
    for response in [
        MatchedScriptedResponse::last_message_contains(
            &parent_input,
            scripted_tool_body(
                &format!("delegate-{label}"),
                "delegate_subagent",
                serde_json::json!({
                    "agent":"worker",
                    "description":format!("Child {label}"),
                    "prompt":child_prompt,
                    "background":true
                }),
            ),
        ),
        MatchedScriptedResponse::last_message_contains(
            &child_prompt,
            scripted_text_body(&format!("child result {label}")),
        ),
        MatchedScriptedResponse::last_message_role(
            "tool",
            scripted_text_body(&format!("parent after child {label}")),
        ),
    ] {
        responses.send(response).expect("scripted response");
    }
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: parent,
                client_run_id: ClientRunId::new(format!("parent-{label}")).expect("run ID"),
                selection: selection.clone(),
                content: parent_input.into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("parent run");
    await_session_change(
        &fixture.engine,
        parent,
        "child completion and notice",
        || {
            let child = fixture
                .engine
                .children(parent)
                .expect("children")
                .into_iter()
                .find(|child| {
                    child.status == SessionStatus::Completed && !known.contains(&child.session_id)
                })?;
            let parent_done = fixture
                .engine
                .get_session(parent)
                .is_ok_and(|parent| parent.status == SessionStatus::Completed);
            let notified = delegation_notified(
                &fixture
                    .engine
                    .inner
                    .store
                    .get(parent)
                    .expect("parent projection")
                    .log
                    .events(),
                child.session_id,
            );
            (parent_done && notified).then_some(child.session_id)
        },
    )
    .await
}

/// The delegation recovery each adoption in a tree runs leaves a finished
/// background child whose report the parent took where it lies: there is
/// nothing left to deliver, and reading it would parse its whole log.
#[tokio::test]
async fn recovery_leaves_a_reported_background_child_out_of_memory() {
    let (endpoint, responses, _server) = scripted_channel_server(3).await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Base,
        Arc::new(TestDelegateProvider {
            engine: fixture.engine.clone(),
        }),
    );
    let parent = fixture.engine.create_session(selection.clone()).unwrap();
    let child = delegate_idle_child(
        &fixture,
        &selection,
        &responses,
        parent.session_id,
        "reported",
        &[],
    )
    .await;
    let evicted = fixture
        .engine
        .evict_idle_subagents_for_test(0, std::time::Duration::ZERO)
        .await
        .expect("page out");
    assert_eq!(evicted, [child]);
    fixture
        .engine
        .rebuild_delegation_registry_for_test(parent.session_id)
        .expect("registry rebuild");
    tokio::time::timeout(
        test_timeout(10),
        fixture.engine.wait_for_delegation_reconciliation_for_test(),
    )
    .await
    .expect("delegation reconciliation finished");
    assert!(!fixture.engine.inner.store.is_resident(child));
}

/// Whether the registry says `child`'s report has reached its parent, or
/// was owed none.
fn notification_sent(engine: &crate::Engine, child: cookie_agent_protocol::SessionId) -> bool {
    engine
        .inner
        .delegation
        .by_session
        .lock()
        .expect("delegation registry")
        .get(&child)
        .is_some_and(|record| record.notification_sent)
}

/// A background child that ends silently owes its parent no report, so the
/// parent's log never records one accepted. The registry rebuild every
/// adoption in the tree runs keeps it settled, rather than finishing it
/// again, which reads its whole log.
#[tokio::test]
async fn a_silent_background_completion_stays_settled_across_registry_rebuilds() {
    let (endpoint, responses, _server) = scripted_channel_server(3).await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Base,
        Arc::new(TestDelegateProvider {
            engine: fixture.engine.clone(),
        }),
    );
    let parent = fixture.engine.create_session(selection.clone()).unwrap();
    for response in [
        MatchedScriptedResponse::last_message_contains(
            "create a silent child",
            scripted_tool_body(
                "delegate-silent",
                "delegate_subagent",
                serde_json::json!({
                    "agent":"worker",
                    "description":"Silent child",
                    "prompt":"silent child task",
                    "background":true
                }),
            ),
        ),
        MatchedScriptedResponse::last_message_contains(
            "silent child task",
            scripted_text_body("<no_reply/>"),
        ),
        MatchedScriptedResponse::last_message_role("tool", scripted_text_body("parent goes on")),
    ] {
        responses.send(response).expect("scripted response");
    }
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: parent.session_id,
                client_run_id: ClientRunId::new("parent-silent").expect("run ID"),
                selection: selection.clone(),
                content: "create a silent child".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("parent run");
    let child = tokio::time::timeout(test_timeout(30), async {
        loop {
            let settled = fixture
                .engine
                .children(parent.session_id)
                .expect("children")
                .into_iter()
                .find(|child| {
                    child.status == SessionStatus::Completed
                        && notification_sent(&fixture.engine, child.session_id)
                });
            if let Some(child) = settled {
                return child.session_id;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the silent child settles");
    fixture
        .engine
        .rebuild_delegation_registry_for_test(parent.session_id)
        .expect("registry rebuild");
    assert!(notification_sent(&fixture.engine, child));
}

/// A revert of the parent that cuts the acceptance of a child's report
/// leaves the report owed again.
#[tokio::test]
async fn a_revert_that_cuts_a_reports_acceptance_owes_the_report_again() {
    let (endpoint, responses, _server) = scripted_channel_server(3).await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Base,
        Arc::new(TestDelegateProvider {
            engine: fixture.engine.clone(),
        }),
    );
    let parent = fixture.engine.create_session(selection.clone()).unwrap();
    let child = delegate_idle_child(
        &fixture,
        &selection,
        &responses,
        parent.session_id,
        "reverted",
        &[],
    )
    .await;
    assert!(notification_sent(&fixture.engine, child));
    let accepted = fixture
        .engine
        .inner
        .store
        .get(parent.session_id)
        .expect("parent projection")
        .log
        .event_snapshot()
        .iter()
        .find(|event| matches!(event.payload, EventPayload::ProducerMessageAccepted { .. }))
        .expect("the report was accepted")
        .seq;
    // A revert is refused while the parent is still busy after its run.
    tokio::time::timeout(test_timeout(10), async {
        loop {
            match fixture
                .engine
                .revert_session(
                    parent.session_id,
                    accepted - 1,
                    cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
                    None,
                )
                .await
            {
                Err(crate::EngineError::SessionRunning(_)) => {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                result => break result,
            }
        }
    })
    .await
    .expect("the parent settles")
    .expect("revert before the acceptance");
    assert!(
        fixture
            .engine
            .children(parent.session_id)
            .expect("children")
            .iter()
            .any(|kept| kept.session_id == child),
        "the reservation survives the cut"
    );
    assert!(!notification_sent(&fixture.engine, child));
}

/// Tree-local sessions C10: the resident-subagent cap applies to each tree on
/// its own. Tree A over the cap pages out its own oldest idle child; tree B,
/// at the cap, keeps its child resident even though the process holds more
/// resident children than the cap in total.
#[tokio::test]
async fn the_residency_cap_is_enforced_per_tree() {
    let (endpoint, responses, _server) = scripted_channel_server(9).await;
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Base,
        Arc::new(TestDelegateProvider {
            engine: fixture.engine.clone(),
        }),
    );
    let tree_a = fixture.engine.create_session(selection.clone()).unwrap();
    let tree_b = fixture.engine.create_session(selection.clone()).unwrap();
    let first = delegate_idle_child(
        &fixture,
        &selection,
        &responses,
        tree_a.session_id,
        "a-0",
        &[],
    )
    .await;
    let second = delegate_idle_child(
        &fixture,
        &selection,
        &responses,
        tree_a.session_id,
        "a-1",
        &[first],
    )
    .await;
    let other = delegate_idle_child(
        &fixture,
        &selection,
        &responses,
        tree_b.session_id,
        "b-0",
        &[],
    )
    .await;
    let counts = fixture.engine.inner.store.resident_subagent_counts();
    assert_eq!(counts[&tree_a.session_id], 2);
    assert_eq!(counts[&tree_b.session_id], 1);

    let evicted = fixture
        .engine
        .evict_idle_subagents_for_test(1, std::time::Duration::ZERO)
        .await
        .expect("janitor pass");
    assert_eq!(
        evicted,
        [first],
        "only tree A's oldest idle child pages out"
    );
    assert!(fixture.engine.inner.store.is_resident(second));
    assert!(
        fixture.engine.inner.store.is_resident(other),
        "a tree at the cap keeps its children"
    );
}

/// An idle root tree pages out whole once nobody watches it, and a later
/// view reloads it unchanged. A live tail or pending work keeps it resident.
#[tokio::test]
async fn idle_root_trees_page_out_when_unwatched_and_reload_on_view() {
    let (endpoint, responses, captured) = scripted_channel_server(3).await;
    for response in [
        MatchedScriptedResponse::last_message_contains(
            "delegate before idling",
            scripted_tool_body(
                "idle-root-delegate",
                "delegate_subagent",
                serde_json::json!({
                    "agent": "worker", "description": "Idle child", "prompt": "idle child work"
                }),
            ),
        ),
        MatchedScriptedResponse::last_message_contains(
            "idle child work",
            scripted_text_body("idle child report"),
        ),
        MatchedScriptedResponse::last_message_role("tool", scripted_text_body("root done")),
    ] {
        responses.send(response).expect("scripted response");
    }
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Base,
        Arc::new(TestDelegateProvider {
            engine: fixture.engine.clone(),
        }),
    );
    let root = fixture
        .engine
        .create_session(selection.clone())
        .expect("root session")
        .session_id;
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: root,
                client_run_id: ClientRunId::new("idle-root").expect("run ID"),
                selection,
                content: "delegate before idling".to_owned().into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("root run");
    await_projection(&fixture.engine, root, "root run completion", |projection| {
        projection.status == SessionStatus::Completed
    })
    .await;
    with_watchdog("idle root server", captured)
        .await
        .expect("scripted server");
    let child = fixture.engine.children(root).expect("children")[0].session_id;
    let root_tip = fixture
        .engine
        .inner
        .store
        .get(root)
        .expect("root")
        .meta
        .last_event_seq;

    // A watched tree stays resident however long it idles.
    let (_, tail) = fixture.engine.subscribe(root, None).await.expect("tail");
    let evicted = fixture
        .engine
        .evict_idle_roots_with(std::time::Duration::ZERO)
        .await
        .expect("watched janitor pass");
    assert!(evicted.is_empty(), "a live tail pins the tree: {evicted:?}");
    assert!(fixture.engine.inner.store.is_resident(root));

    // A tree nobody has touched for the idle period is still resident.
    drop(tail);
    let evicted = fixture
        .engine
        .evict_idle_roots_with(std::time::Duration::from_secs(60 * 60))
        .await
        .expect("recent janitor pass");
    assert!(evicted.is_empty(), "recent activity pins the tree");

    let evicted = fixture
        .engine
        .evict_idle_roots_with(std::time::Duration::ZERO)
        .await
        .expect("idle janitor pass");
    assert_eq!(
        evicted,
        vec![child, root],
        "children page out before the root"
    );
    assert!(!fixture.engine.inner.store.is_resident(root));
    assert!(!fixture.engine.inner.store.is_resident(child));
    assert!(!fixture.engine.actor_resident_for_test(root));

    let (page, _tail) = fixture
        .engine
        .subscribe(root, None)
        .await
        .expect("reload on view");
    assert_eq!(page.events.last().map(|event| event.seq), Some(root_tip));
    assert_eq!(
        fixture
            .engine
            .get_session(child)
            .expect("child reloads")
            .status,
        SessionStatus::Completed
    );
    fixture.engine.shutdown().await;
}

/// A tree paged out whole leaves nothing of its sessions behind: its
/// delegation records and registry, what its sessions saw of memory, its
/// loader tools' deferral views, and its fork and steer bookkeeping. Using the tree again loads it again, which
/// brings back its delegation records and registry.
#[tokio::test]
async fn an_evicted_tree_leaves_no_session_state_and_reloads_its_delegations() {
    let (endpoint, responses, captured) = scripted_channel_server(3).await;
    for response in [
        MatchedScriptedResponse::last_message_contains(
            "delegate before paging out",
            scripted_tool_body(
                "evicted-tree-delegate",
                "delegate_subagent",
                serde_json::json!({
                    "agent": "worker", "description": "Paged child", "prompt": "paged child work"
                }),
            ),
        ),
        MatchedScriptedResponse::last_message_contains(
            "paged child work",
            scripted_text_body("paged child report"),
        ),
        MatchedScriptedResponse::last_message_role("tool", scripted_text_body("root done")),
    ] {
        responses.send(response).expect("scripted response");
    }
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Base,
        Arc::new(TestDelegateProvider {
            engine: fixture.engine.clone(),
        }),
    );
    let engine = &fixture.engine;
    let root = engine
        .create_session(selection.clone())
        .expect("root session")
        .session_id;
    engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: root,
                client_run_id: ClientRunId::new("evicted-tree").expect("run ID"),
                selection,
                content: "delegate before paging out".to_owned().into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("root run");
    await_projection(engine, root, "root run completion", |projection| {
        projection.status == SessionStatus::Completed
    })
    .await;
    with_watchdog("evicted tree server", captured)
        .await
        .expect("scripted server");
    let child = engine.children(root).expect("children")[0].session_id;
    let tree = [root, child];

    let in_tree = |engine: &crate::Engine| {
        let delegations = engine
            .inner
            .delegation_events
            .entries()
            .into_iter()
            .filter(|entry| {
                tree.contains(&entry.reservation.parent_session_id)
                    || tree.contains(&entry.reservation.child_session_id)
            })
            .count();
        let registry = engine
            .inner
            .delegation
            .by_session
            .lock()
            .unwrap()
            .keys()
            .filter(|session| tree.contains(session))
            .count();
        (delegations, registry)
    };
    assert_eq!(in_tree(engine), (1, 1));
    let url = crate::memory::url::MemoryUrl::parse("user://profile").unwrap();
    for session in tree {
        engine.inner.memory_seen.saw(
            session,
            url.clone(),
            crate::memory::file::MemoryRevision::of(b"profile"),
        );
        engine
            .inner
            .sessions
            .steer_order
            .lock()
            .unwrap()
            .entry(session)
            .or_default();
        engine
            .inner
            .deferral_views
            .lock()
            .unwrap()
            .insert(session, Arc::default());
    }
    engine.inner.sessions.forks.lock().unwrap().insert(
        (
            root,
            cookie_agent_protocol::ClientForkId::new("paged-fork").unwrap(),
        ),
        (1, cookie_agent_protocol::SessionId::new_v7()),
    );

    let evicted = engine
        .evict_idle_roots_with(std::time::Duration::ZERO)
        .await
        .expect("idle janitor pass");
    assert_eq!(evicted, vec![child, root]);
    assert_eq!(in_tree(engine), (0, 0));
    for session in tree {
        assert_eq!(engine.inner.memory_seen.seen(session, &url), None);
        assert!(
            !engine
                .inner
                .sessions
                .steer_order
                .lock()
                .unwrap()
                .contains_key(&session)
        );
        assert!(
            !engine
                .inner
                .deferral_views
                .lock()
                .unwrap()
                .contains_key(&session)
        );
    }
    assert!(engine.inner.sessions.forks.lock().unwrap().is_empty());

    // Viewing the tree loads it again, delegation records and all.
    let (_page, _tail) = engine.subscribe(root, None).await.expect("reload on view");
    assert_eq!(
        engine.get_session(child).expect("child reloads").status,
        SessionStatus::Completed
    );
    assert_eq!(in_tree(engine), (1, 1));
    fixture.engine.shutdown().await;
}

/// Whether the parent's model was told that `child` finished: its
/// delegation finished and the completion's producer message was accepted.
fn delegation_notified(
    events: &[cookie_agent_protocol::StoredEvent],
    child: cookie_agent_protocol::SessionId,
) -> bool {
    events.iter().any(|finished| match &finished.payload {
        EventPayload::DelegationFinished {
            invocation_id,
            child_session_id,
            ..
        } if *child_session_id == child => events.iter().any(|accepted| {
            matches!(
                &accepted.payload,
                EventPayload::ProducerMessageAccepted {
                    producer_owner: cookie_agent_protocol::ProducerOwner::Delegation {
                        invocation_id: accepted_invocation,
                    },
                    ..
                } if accepted_invocation == invocation_id
            )
        }),
        _ => false,
    })
}

/// A command to a session the janitor paged out reopens it, parsing and
/// folding its log, before the command takes the residency lock or the
/// store's mutation lock (store locks and durability, section 4.4).
#[tokio::test(flavor = "multi_thread")]
async fn a_command_to_a_cold_session_parses_it_before_taking_any_lock() {
    let (endpoint, responses, captured) = scripted_channel_server(1).await;
    responses
        .send(MatchedScriptedResponse::last_message_role(
            "user",
            scripted_text_body("hello"),
        ))
        .expect("text response");
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("session")
        .session_id;
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session,
                client_run_id: ClientRunId::new("cold-reopen").expect("run ID"),
                selection,
                content: "say hello".to_owned().into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("run");
    await_projection(&fixture.engine, session, "run completion", |projection| {
        projection.status == SessionStatus::Completed
    })
    .await;
    with_watchdog("scripted server", captured)
        .await
        .expect("scripted server");
    // The run's own follow-ups (its push settle check, producer
    // reconciliation) touch the session as it ends; let them finish first,
    // so the command below is the only one to reopen it.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let evicted = fixture
        .engine
        .evict_idle_roots_with(std::time::Duration::ZERO)
        .await
        .expect("janitor pass");
    assert_eq!(evicted, vec![session]);
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(!fixture.engine.inner.store.is_resident(session));

    let (parsed, parsed_receiver) = std::sync::mpsc::channel();
    let (release, release_receiver) = std::sync::mpsc::channel::<()>();
    let release_receiver = std::sync::Mutex::new(release_receiver);
    fixture
        .engine
        .inner
        .store
        .install_reopen_parsed_hook_for_test(move |id| {
            parsed.send(id).expect("report the parse");
            release_receiver
                .lock()
                .expect("release lock")
                .recv()
                .expect("released");
        });
    let engine = fixture.engine.clone();
    let resuming = tokio::spawn(async move { engine.resume(session).await });
    let parsed = tokio::task::spawn_blocking(move || {
        parsed_receiver.recv_timeout(std::time::Duration::from_secs(10))
    })
    .await
    .expect("wait for the parse")
    .expect("the cold session was parsed");
    assert_eq!(parsed, session);
    assert!(
        fixture
            .engine
            .inner
            .sessions
            .residency
            .is_free_for_test(session),
        "the residency lock is free while the log is parsed"
    );
    assert!(fixture.engine.inner.store.mutation_lock_is_free_for_test());
    release.send(()).expect("release the reopen");
    resuming
        .await
        .expect("resume task")
        .expect("resume the session");
    assert!(fixture.engine.inner.store.is_resident(session));
    fixture.engine.shutdown().await;
}

/// Commands serialize with what opens or evicts sessions per tree, not
/// daemon-wide (store locks and durability, section 4.4): a tree whose
/// residency lock is held, as by a slow open or an eviction draining a busy
/// actor, never holds back a command to another tree, and a command to a
/// session already in memory does not wait for the store's exclusive lock.
#[tokio::test]
async fn one_held_tree_never_holds_back_another_trees_commands() {
    let (fixture, selection) = custom_fixture_with_endpoint("http://127.0.0.1:9/v1");
    let held_tree = fixture
        .engine
        .create_session(selection.clone())
        .expect("held tree")
        .session_id;
    let free_tree = fixture
        .engine
        .create_session(selection)
        .expect("free tree")
        .session_id;
    for session in [held_tree, free_tree] {
        fixture
            .engine
            .on_actor_unreconciled(session, |_| Ok(()))
            .await
            .expect("open the session");
    }
    let quick = std::time::Duration::from_secs(5);

    let held = fixture
        .engine
        .inner
        .sessions
        .residency
        .hold_for_test(held_tree)
        .await;
    tokio::time::timeout(
        quick,
        fixture.engine.on_actor_unreconciled(free_tree, |_| Ok(())),
    )
    .await
    .expect("a command to another tree does not wait")
    .expect("the command ran");
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(200),
            fixture.engine.on_actor_unreconciled(held_tree, |_| Ok(()))
        )
        .await
        .is_err(),
        "a command to the held tree waits for its lock"
    );
    drop(held);

    let (held, held_receiver) = std::sync::mpsc::channel();
    let (release, release_receiver) = std::sync::mpsc::channel::<()>();
    let store = Arc::clone(&fixture.engine.inner.store);
    let holding = std::thread::spawn(move || {
        store.with_mutation_held_for_test(|| {
            held.send(()).expect("report the hold");
            release_receiver.recv().expect("released");
        });
    });
    held_receiver.recv().expect("the store lock is held");
    let command = tokio::time::timeout(
        quick,
        fixture.engine.on_actor_unreconciled(free_tree, |_| Ok(())),
    )
    .await;
    release.send(()).expect("release the store lock");
    holding.join().expect("holder thread");
    command
        .expect("a command to a resident session does not wait for the exclusive lock")
        .expect("the command ran");
    fixture.engine.shutdown().await;
}

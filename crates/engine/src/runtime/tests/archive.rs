//! Archiving sessions and subagents (`docs/site/specs/large-sessions.md`
//! section 3): the Archive action, automatic archiving, unarchiving.

use std::sync::Arc;
use std::time::Duration;

use cookie_agent_protocol::{ClientRunId, EventPayload, RunStartParams, SessionId};

use crate::runtime::EngineError;
use crate::runtime::sessions::archive::UnarchivedBy;
use crate::{Engine, EngineOptions};

use super::support::*;

const PRIMARY: &str = "---\ndescription: Archive root\nmode: primary\nenabled: true\nmodels: [{ model: \"custom.test/group/model\", variant: base }]\npermissions:\n  subagent:\n    worker: allow\n---\nDelegate.\n";
const WORKER: &str = "---\ndescription: Archive worker\nmode: subagent\nenabled: true\nmodels: [{ model: \"custom.test/group/model\", variant: base }]\n---\nWork.\n";

fn delegate_body(id: &str) -> String {
    scripted_tool_usage_body(
        id,
        serde_json::json!({
            "agent": "worker",
            "description": "Archive child",
            "prompt": "do the work"
        }),
        10,
        1,
        1,
    )
}

/// A root that delegated `children` workers, one after another, each
/// answering `child N done`; the engine's archiving settings come from
/// `configure`. The scripted server holds back response `delayed`.
async fn delegated_tree(
    children: usize,
    delayed: usize,
    configure: impl FnOnce(&mut cookie_agent_config::SessionArchiveConfig),
) -> (
    Fixture,
    SessionId,
    tokio::sync::oneshot::Receiver<()>,
    Arc<tokio::sync::Notify>,
) {
    let mut bodies = Vec::new();
    for child in 0..children {
        bodies.push(delegate_body(&format!("archive-delegate-{child}")));
        bodies.push(scripted_text_usage_body(
            &format!("child {child} done"),
            10,
            None,
            0,
        ));
    }
    bodies.push(scripted_text_usage_body("root done", 10, None, 0));
    let (endpoint, _captured, reached, release) =
        scripted_server_with_delayed_response(bodies, delayed).await;
    let (mut fixture, selection) =
        custom_fixture_with_endpoint_primary_internal_concurrency_and_context(
            &endpoint,
            PRIMARY,
            None,
            None,
            false,
            None,
            None,
            4_096,
            Some(WORKER),
        );
    fixture.engine.shutdown().await;
    configure(&mut fixture.config.runtime.sessions.archive);
    fixture.engine = Engine::open(EngineOptions {
        data_dir: fixture._directory.path().join("data"),
        cwd: fixture._directory.path().to_owned(),
        config: fixture.config.clone(),
        model_manager: Arc::clone(&fixture.manager),
        runtimes: cookie_agent_runtime_api::RuntimeOptions::new(fixture._directory.path()),
    })
    .expect("archive engine");
    // The real subagent tools, `list_subagents` among them.
    fixture.engine.register_base_layer().expect("base layer");
    let root = fixture
        .engine
        .create_session(selection.clone())
        .expect("root")
        .session_id;
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: root,
                client_run_id: ClientRunId::new("archive-root").unwrap(),
                selection,
                content: "delegate".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("root run");
    (fixture, root, reached, release)
}

fn history(
    engine: &Engine,
    session: SessionId,
) -> Result<Vec<cookie_agent_protocol::StoredEvent>, crate::session::SessionError> {
    Ok(engine.inner.store.get(session)?.log.events().to_vec())
}

fn listed(engine: &Engine, archived: bool) -> Vec<SessionId> {
    engine
        .list_sessions_in(crate::session::ListWindow {
            active_since: None,
            before: None,
            archived,
        })
        .0
        .iter()
        .map(|meta| meta.session_id)
        .collect()
}

#[tokio::test]
async fn archive_and_unarchive_a_root_with_its_tree() {
    let (fixture, root, _reached, _release) = delegated_tree(1, usize::MAX, |_| {}).await;
    wait_for_session_not_running(&fixture.engine, root).await;
    let child = fixture.engine.children(root).expect("children")[0].session_id;

    // A subagent is archived with its root, never alone by the action.
    assert!(matches!(
        fixture.engine.archive_session(child).await,
        Err(EngineError::NotARootSession { .. })
    ));
    let archived = fixture.engine.archive_session(root).await.expect("archive");
    assert_eq!(archived, vec![root, child]);
    assert!(!listed(&fixture.engine, false).contains(&root));
    assert_eq!(listed(&fixture.engine, true), vec![root]);

    // The Archived page shows the final result without unpacking.
    let (meta, page) = fixture
        .engine
        .archived_session(child)
        .expect("archived child");
    assert!(meta.archived_at.is_some());
    assert_eq!(page.archived_with, root);
    assert_eq!(page.result.as_deref(), Some("child 0 done"));
    let (_, root_page) = fixture
        .engine
        .archived_session(root)
        .expect("archived root");
    assert_eq!(root_page.result.as_deref(), Some("root done"));
    // Archiving again does nothing; history changes are refused.
    assert!(
        fixture
            .engine
            .archive_session(root)
            .await
            .expect("again")
            .is_empty()
    );
    assert!(history(&fixture.engine, root).is_err());

    // Unarchiving a member brings back the whole archive, and the head's
    // log records who did it.
    let restored = fixture
        .engine
        .unarchive_session(child, UnarchivedBy::User)
        .await
        .expect("unarchive");
    assert_eq!(restored, vec![root, child]);
    assert!(fixture.engine.archived_session(root).is_none());
    assert!(listed(&fixture.engine, false).contains(&root));
    assert!(listed(&fixture.engine, true).is_empty());
    assert_eq!(
        fixture.engine.children(root).expect("children")[0].session_id,
        child
    );
    let events = history(&fixture.engine, root).expect("root history");
    let unarchived = events
        .iter()
        .rev()
        .find_map(|event| match &event.payload {
            EventPayload::Diagnostic { kind, detail, .. }
                if kind.as_str() == "session_unarchived" =>
            {
                detail.clone()
            }
            _ => None,
        })
        .expect("unarchive diagnostic");
    assert_eq!(unarchived["unarchived_by"], "user");
    assert_eq!(
        unarchived["sessions"],
        serde_json::json!([root.to_string(), child.to_string()])
    );
    // The tree runs again: the child's log reads back whole.
    assert!(
        !history(&fixture.engine, child)
            .expect("child history")
            .is_empty()
    );
}

#[tokio::test]
async fn archive_is_refused_while_the_tree_is_active() {
    // The second response (the child's) is held back: the child runs.
    let (fixture, root, reached, release) = delegated_tree(1, 1, |_| {}).await;
    with_watchdog("child request", reached)
        .await
        .expect("child reached the model");
    let refused = fixture.engine.archive_session(root).await;
    let Err(EngineError::SessionTreeActive {
        session_id, state, ..
    }) = refused
    else {
        panic!("archiving a running tree must be refused: {refused:?}");
    };
    assert_eq!(session_id, root);
    assert_eq!(state, "running");
    release.notify_one();
    wait_for_session_not_running(&fixture.engine, root).await;
    assert!(fixture.engine.archived_session(root).is_none());
}

#[tokio::test]
async fn idle_superseded_subagents_are_archived_and_still_answer() {
    let (fixture, root, _reached, _release) = delegated_tree(2, usize::MAX, |archive| {
        archive.subagent_idle_hours = 0;
        archive.subagents_newer_sessions = 1;
    })
    .await;
    wait_for_session_not_running(&fixture.engine, root).await;
    let mut children = fixture
        .engine
        .children(root)
        .expect("children")
        .into_iter()
        .map(|meta| meta.session_id)
        .collect::<Vec<_>>();
    children.sort();
    let (older, newer) = (children[0], children[1]);

    // Only the subagent one newer sibling supersedes goes.
    let archived = fixture.engine.archive_idle_sessions(false).await;
    assert_eq!(archived, vec![older]);
    assert!(fixture.engine.archived_session(older).is_some());
    assert!(fixture.engine.archived_session(newer).is_none());
    assert!(fixture.engine.archived_session(root).is_none());
    // The tree still lists it, marked archived.
    let tree = fixture.engine.tree(root).expect("tree");
    assert!(
        tree.children
            .iter()
            .any(|child| child.session.session_id == older && child.session.archived_at.is_some())
    );

    // read_subagent_result answers from the index, leaving it archived.
    let page = fixture
        .engine
        .get_subagent_result(
            root,
            older,
            false,
            page_window(1, 2_000),
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .expect("archived result");
    assert!(
        page.output.contains("completed, archived"),
        "{}",
        page.output
    );
    assert!(page.output.contains("child 0 done"), "{}", page.output);
    assert!(fixture.engine.archived_session(older).is_some());

    // A second sweep has nothing left to take.
    assert!(fixture.engine.archive_idle_sessions(false).await.is_empty());

    // Unarchived, it is a child of its parent again and reads back whole.
    let restored = fixture
        .engine
        .unarchive_session(older, UnarchivedBy::User)
        .await
        .expect("unarchive");
    assert_eq!(restored, vec![older]);
    assert!(fixture.engine.archived_session(older).is_none());
    let children = fixture.engine.children(root).expect("children");
    assert!(children.iter().any(|child| child.session_id == older));
    assert!(
        fixture
            .engine
            .delegation_membership()
            .iter()
            .any(|(_, _, child)| *child == older)
    );
    assert!(!history(&fixture.engine, older).expect("history").is_empty());
}

/// Whether a paged-out subagent can be archived is read where it lies: the
/// sweep asks it of every idle subagent each pass. Archiving it takes its last
/// answer from its saved summary.
#[tokio::test]
async fn archiving_a_paged_out_subagent_does_not_load_its_log() {
    let (fixture, root, _reached, _release) = delegated_tree(1, usize::MAX, |_| {}).await;
    wait_for_session_not_running(&fixture.engine, root).await;
    let child = fixture.engine.children(root).expect("children")[0].session_id;
    let evicted = fixture
        .engine
        .evict_idle_subagents_with(0, Duration::ZERO)
        .await
        .expect("page out");
    assert_eq!(evicted, vec![child]);
    assert!(fixture.engine.archive_blocker(&[child]).is_none());
    assert!(!fixture.engine.inner.store.is_resident(child));
    let opens = fixture.engine.inner.store.log_open_count(child);
    fixture
        .engine
        .archive_subtree(child)
        .await
        .expect("archive");
    assert_eq!(fixture.engine.inner.store.log_open_count(child), opens);
    let (_, page) = fixture.engine.archived_session(child).expect("archived");
    assert_eq!(page.result.as_deref(), Some("child 0 done"));
}

#[tokio::test]
async fn idle_roots_are_archived_once_out_of_memory() {
    let (fixture, root, _reached, _release) = delegated_tree(1, usize::MAX, |archive| {
        archive.root_idle_hours = 0;
        // Keep the subagent: only the root's rule is under test.
        archive.subagent_idle_hours = 1_000;
    })
    .await;
    wait_for_session_not_running(&fixture.engine, root).await;
    let child = fixture.engine.children(root).expect("children")[0].session_id;

    // A tree in memory is left alone.
    assert!(fixture.engine.archive_idle_sessions(true).await.is_empty());
    fixture
        .engine
        .evict_idle_roots_with(Duration::ZERO)
        .await
        .expect("evict");
    // Nor is one with a result nobody has seen, until it is read.
    fixture.engine.mark_unread(root);
    assert!(fixture.engine.archive_idle_sessions(true).await.is_empty());
    fixture.engine.mark_tree_read(root);
    assert_eq!(fixture.engine.archive_idle_sessions(true).await, vec![root]);
    let (_, page) = fixture
        .engine
        .archived_session(child)
        .expect("archived child");
    assert_eq!(page.archived_with, root);
    assert!(listed(&fixture.engine, true).contains(&root));
}

#[tokio::test]
async fn automatic_archiving_can_be_turned_off() {
    let (fixture, root, _reached, _release) = delegated_tree(2, usize::MAX, |archive| {
        archive.auto = false;
        archive.root_idle_hours = 0;
        archive.subagent_idle_hours = 0;
        archive.subagents_newer_sessions = 0;
    })
    .await;
    wait_for_session_not_running(&fixture.engine, root).await;
    fixture
        .engine
        .evict_idle_roots_with(Duration::ZERO)
        .await
        .expect("evict");
    assert!(fixture.engine.archive_idle_sessions(true).await.is_empty());
    // The action still works.
    assert_eq!(
        fixture
            .engine
            .archive_session(root)
            .await
            .expect("archive")
            .len(),
        3
    );
}

#[tokio::test]
async fn an_archived_root_deletes_as_its_archive() {
    let (fixture, root, _reached, _release) = delegated_tree(1, usize::MAX, |_| {}).await;
    wait_for_session_not_running(&fixture.engine, root).await;
    let child = fixture.engine.children(root).expect("children")[0].session_id;
    fixture.engine.archive_session(root).await.expect("archive");
    let (meta, _) = fixture
        .engine
        .archived_session(root)
        .expect("archived root");
    let deleted = fixture
        .engine
        .delete_session(root, meta.last_event_seq)
        .await
        .expect("delete");
    assert_eq!(deleted, vec![root, child]);
    assert!(fixture.engine.archived_session(root).is_none());
    assert!(fixture.engine.archived_session(child).is_none());
    assert!(listed(&fixture.engine, true).is_empty());
    assert!(fixture.engine.get_session(root).is_err());
}

#[tokio::test]
async fn a_message_unarchives_a_nested_archive_through_its_parent() {
    let (fixture, root, _reached, _release) = delegated_tree(1, usize::MAX, |_| {}).await;
    wait_for_session_not_running(&fixture.engine, root).await;
    let child = fixture.engine.children(root).expect("children")[0].session_id;
    // The child alone, then the root with it: the child's archive nests
    // inside the root's.
    assert_eq!(
        fixture.engine.archive_subtree(child).await.expect("child"),
        vec![child]
    );
    assert_eq!(
        fixture.engine.archive_session(root).await.expect("root"),
        vec![root]
    );
    // Any session may send; it only names who unarchived.
    let sender = SessionId::new_v7();
    let restored = fixture
        .engine
        .unarchive_for_message(child, sender)
        .await
        .expect("unarchive for the message");
    assert_eq!(restored, vec![root, child]);
    assert!(fixture.engine.archived_session(child).is_none());
    // Each archive's head records who unarchived it.
    for head in [root, child] {
        let by = history(&fixture.engine, head)
            .expect("history")
            .iter()
            .rev()
            .find_map(|event| match &event.payload {
                EventPayload::Diagnostic { kind, detail, .. }
                    if kind.as_str() == "session_unarchived" =>
                {
                    detail
                        .as_ref()
                        .map(|detail| detail["unarchived_by"].clone())
                }
                _ => None,
            })
            .expect("unarchive diagnostic");
        assert_eq!(by, serde_json::json!(sender.to_string()));
    }
    // Not archived: nothing to do.
    assert!(
        fixture
            .engine
            .unarchive_for_message(child, sender)
            .await
            .expect("again")
            .is_empty()
    );
}

#[tokio::test]
async fn list_subagents_groups_children_and_pages_each_group() {
    use crate::runtime::delegation::listing::SubagentGroup;

    let (fixture, root, _reached, _release) = delegated_tree(3, usize::MAX, |_| {}).await;
    wait_for_session_not_running(&fixture.engine, root).await;
    let mut children = fixture
        .engine
        .children(root)
        .expect("children")
        .into_iter()
        .map(|meta| meta.session_id)
        .collect::<Vec<_>>();
    children.sort();
    let handles = children
        .iter()
        .map(|id| {
            (
                *id,
                fixture
                    .engine
                    .session_short_id(*id)
                    .unwrap_or_else(|| id.to_string()),
            )
        })
        .collect::<std::collections::HashMap<_, _>>();
    let handle = |id: SessionId| handles[&id].clone();
    fixture
        .engine
        .archive_subtree(children[0])
        .await
        .expect("archive");
    let list = |groups: &[SubagentGroup], offset: i64, limit: i64| {
        fixture
            .engine
            .list_subagents_text(
                root,
                groups,
                cookie_agent_runtime_api::text_tools::LineRequest::new(Some(offset), Some(limit))
                    .expect("request"),
            )
            .expect("listing")
    };

    // By default the archived one is counted, not listed.
    let default = list(&SubagentGroup::DEFAULT, 1, 2_000);
    assert!(default.contains(&handle(children[1])), "{default}");
    assert!(default.contains(&handle(children[2])), "{default}");
    assert!(!default.contains(&handle(children[0])), "{default}");
    assert!(
        default.contains("0 running, 2 idle, 1 archived"),
        "{default}"
    );
    // Newest first.
    let newer = default.find(&handle(children[2])).expect("newer row");
    let older = default.find(&handle(children[1])).expect("older row");
    assert!(newer < older, "{default}");

    let archived = list(&[SubagentGroup::Archived], 1, 2_000);
    assert!(
        archived.contains(&format!("1: {}", handle(children[0]))),
        "{archived}"
    );
    assert!(!archived.contains(&handle(children[1])), "{archived}");

    // Each group pages on its own.
    let first = list(&[SubagentGroup::Idle], 1, 1);
    assert!(
        first.contains(&format!("1: {}", handle(children[2]))),
        "{first}"
    );
    assert!(
        first.contains("[1 more row; continue with offset=2]"),
        "{first}"
    );
    let last = list(&[SubagentGroup::Idle], -1, 2_000);
    assert!(
        last.contains(&format!("2: {}", handle(children[1]))),
        "{last}"
    );
    assert!(!last.contains(&handle(children[2])), "{last}");
}

#[tokio::test]
async fn list_background_points_to_list_subagents_only_where_it_is_offered() {
    let (fixture, root, _reached, _release) = delegated_tree(1, usize::MAX, |_| {}).await;
    wait_for_session_not_running(&fixture.engine, root).await;
    let child = fixture.engine.children(root).expect("children")[0].session_id;
    let hint = "list_subagents lists them";
    // The root's model was offered the delegate tools, list_subagents too.
    assert!(fixture.engine.list_background_text(root).contains(hint));
    // The worker may delegate to nobody: no list_subagents.
    assert!(!fixture.engine.list_background_text(child).contains(hint));
}

//! The sidebar's chips line under a root with active subagents
//! (`✋ N waiting · ⠋ M running`): which roots read their tree, that a
//! chip click acts as the chevron (and with one waiting opens it), and the
//! counts following upserts.

use std::sync::{Arc, Mutex};

use cookie_agent_protocol::{
    NeedsYou, SessionId, SessionMeta, SessionStatus, SessionTree, SessionsChangedNotification,
    WaitingOn,
};
use serde_json::{Value, json};

use crate::ui::app::sidebar::{SIDEBAR_MIN_WIDTH, SidebarChip};
use crate::ui::app::*;

use super::support::*;

fn leaf(session: SessionMeta) -> SessionTree {
    SessionTree {
        session,
        children: Vec::new(),
    }
}

fn waiting(root: SessionId, agent: &str) -> SessionMeta {
    SessionMeta {
        needs_you: vec![NeedsYou::Approval],
        ..delegated_meta(SessionId::new_v7(), root, agent)
    }
}

fn running(root: SessionId, agent: &str) -> SessionMeta {
    SessionMeta {
        status: SessionStatus::Running,
        ..delegated_meta(SessionId::new_v7(), root, agent)
    }
}

/// A root whose metadata says subagents are active.
fn busy_root(title: &str) -> SessionMeta {
    SessionMeta {
        subagents: 3,
        running_subagents: 1,
        waiting_on: vec![WaitingOn::Subagent],
        ..titled_meta(SessionId::new_v7(), title, 1)
    }
}

/// An app whose daemon answers `session.tree` from `trees`.
async fn chips_app(trees: Vec<SessionTree>) -> (App, Arc<Mutex<Vec<Value>>>) {
    let mut app = test_app().await;
    let (client, recorded) = answering_client(move |method, params| match method {
        "handshake" => Ok(json!({
            "protocol_version": cookie_agent_protocol::CLIENT_PROTOCOL_VERSION,
            "engine_version": "0.3.0",
            "origin": "client:tui-0192f3a45b6c7d8e9f00112233445566",
            "features": []
        })),
        "session.tree" => trees
            .iter()
            .find(|tree| json!(tree.session.session_id) == params["session"])
            .map(|tree| json!({ "tree": tree }))
            .ok_or_else(|| json!({"code": -32601, "message": "no such tree"})),
        _ => Err(json!({"code": -32601, "message": "not scripted"})),
    });
    client.handshake().await.expect("handshake");
    app.client = client;
    (app, recorded)
}

fn tree_reads(recorded: &Arc<Mutex<Vec<Value>>>) -> Vec<Value> {
    recorded
        .lock()
        .expect("recorded")
        .iter()
        .filter(|value| value["method"] == "session.tree")
        .map(|value| value["params"]["session"].clone())
        .collect()
}

async fn next_update(app: &mut App) {
    let update = tokio::time::timeout(std::time::Duration::from_secs(5), app.rpc_updates_rx.recv())
        .await
        .expect("rpc update timeout")
        .expect("rpc update");
    app.handle_rpc_update(update);
}

fn draw(app: &mut App) {
    frame_rows(app, SIDEBAR_MIN_WIDTH, 40);
}

fn chip(app: &App, root: SessionId, kind: SidebarChip) -> Option<ratatui::layout::Rect> {
    app.hit_map
        .ux
        .sidebar_chips
        .iter()
        .find(|(_, id, candidate)| *id == root && *candidate == kind)
        .map(|(rect, ..)| *rect)
}

#[tokio::test]
async fn offscreen_roots_still_take_part_in_navigation_and_tree_reads() {
    let busy = busy_root("busy");
    let id = busy.session_id;
    let (mut app, recorded) = chips_app(vec![leaf(busy.clone())]).await;
    app.sessions.push(busy);
    app.sessions.extend((0..50).map(|_| SessionMeta {
        pinned: true,
        ..session_meta(SessionId::new_v7())
    }));

    draw(&mut app);
    assert_eq!(app.ux.sidebar_order.last(), Some(&id));
    assert!(
        !app.hit_map
            .ux
            .sidebar_rows
            .iter()
            .any(|(_, row)| *row == id)
    );
    next_update(&mut app).await;
    assert_eq!(tree_reads(&recorded), [json!(id)]);
}

#[tokio::test]
async fn only_roots_with_active_subagents_read_their_tree() {
    let busy = busy_root("busy");
    let asking = waiting(busy.session_id, "reviewer");
    let tree = SessionTree {
        session: busy.clone(),
        children: vec![
            leaf(asking.clone()),
            leaf(running(busy.session_id, "worker")),
            leaf(delegated_meta(SessionId::new_v7(), busy.session_id, "done")),
        ],
    };
    let (mut app, recorded) = chips_app(vec![tree]).await;
    // Subagents, none active: no read, no chips.
    let quiet = SessionMeta {
        subagents: 5,
        ..titled_meta(SessionId::new_v7(), "quiet", 1)
    };
    app.sessions = vec![busy.clone(), quiet.clone()];

    draw(&mut app);
    next_update(&mut app).await;
    assert_eq!(tree_reads(&recorded), [json!(busy.session_id)]);
    draw(&mut app);
    assert!(chip(&app, busy.session_id, SidebarChip::Waiting).is_some());
    assert!(chip(&app, busy.session_id, SidebarChip::Running).is_some());
    assert!(chip(&app, quiet.session_id, SidebarChip::Running).is_none());
    // Drawn again with the same metadata, it is not read again.
    draw(&mut app);
    assert_eq!(tree_reads(&recorded).len(), 1);

    // A subagent finishing upserts its metadata into the cached tree: the
    // waiting chip goes with it.
    app.apply_sessions_change(SessionsChangedNotification::Upserted {
        session: Box::new(SessionMeta {
            needs_you: Vec::new(),
            ..asking
        }),
    })
    .await;
    draw(&mut app);
    assert!(chip(&app, busy.session_id, SidebarChip::Waiting).is_none());
    assert!(chip(&app, busy.session_id, SidebarChip::Running).is_some());

    // The root's own counts changing reads the tree again.
    app.apply_sessions_change(SessionsChangedNotification::Upserted {
        session: Box::new(SessionMeta {
            running_subagents: 2,
            ..busy
        }),
    })
    .await;
    draw(&mut app);
    next_update(&mut app).await;
    assert_eq!(tree_reads(&recorded).len(), 2);
}

#[tokio::test]
async fn the_waiting_chip_expands_the_root_and_opens_the_one_waiting() {
    let busy = busy_root("busy");
    let asking = waiting(busy.session_id, "reviewer");
    let mut app = test_app().await;
    app.ux.sidebar_trees.install(
        &busy,
        SessionTree {
            session: busy.clone(),
            children: vec![
                leaf(asking.clone()),
                leaf(running(busy.session_id, "worker")),
            ],
        },
    );
    app.sessions = vec![busy.clone()];
    draw(&mut app);
    let at = chip(&app, busy.session_id, SidebarChip::Waiting).expect("the waiting chip");

    app.handle_click(at.x, at.y).await;
    assert_eq!(app.selected, Some(asking.session_id));
    assert_eq!(app.tree_root, Some(busy.session_id));
    assert!(app.ux.sidebar_trees.expanded.contains(&busy.session_id));
}

#[tokio::test]
async fn several_waiting_or_the_running_chip_toggle_the_root_as_the_chevron() {
    let busy = busy_root("busy");
    let first = waiting(busy.session_id, "reviewer");
    let second = waiting(busy.session_id, "auditor");
    let worker = running(busy.session_id, "worker");
    // A subagent of a subagent counts too.
    let nested = running(busy.session_id, "helper");
    let mut app = test_app().await;
    app.ux.sidebar_trees.install(
        &busy,
        SessionTree {
            session: busy.clone(),
            children: vec![
                SessionTree {
                    session: worker.clone(),
                    children: vec![leaf(nested.clone())],
                },
                leaf(first.clone()),
                leaf(second.clone()),
            ],
        },
    );
    app.sessions = vec![busy.clone()];
    let viewed = app.selected;
    draw(&mut app);
    let at = chip(&app, busy.session_id, SidebarChip::Waiting).expect("the waiting chip");

    app.handle_click(at.x, at.y).await;
    assert_eq!(app.selected, viewed, "nothing opens");
    assert!(app.ux.sidebar_trees.expanded.contains(&busy.session_id));
    draw(&mut app);
    // The chips stay; the rows list the waiting ones first.
    assert!(chip(&app, busy.session_id, SidebarChip::Running).is_some());
    let rows = app
        .hit_map
        .ux
        .sidebar_subagents
        .iter()
        .map(|(_, root, session)| {
            assert_eq!(*root, busy.session_id);
            *session
        })
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 4, "{rows:?}");
    let waiting_rows = [rows[0], rows[1]];
    assert!(waiting_rows.contains(&first.session_id) && waiting_rows.contains(&second.session_id));
    assert!(rows[2..].contains(&nested.session_id));

    // A row opens its subagent inside the root's tree.
    let (row, ..) = app.hit_map.ux.sidebar_subagents[3];
    let opened = app.hit_map.ux.sidebar_subagents[3].2;
    app.handle_click(row.x + 3, row.y).await;
    assert_eq!(app.selected, Some(opened));
    assert_eq!(app.tree_root, Some(busy.session_id));

    // The chevron folds it again; the running chip expands it, and folds
    // it again.
    draw(&mut app);
    let (chevron, _) = app.hit_map.ux.sidebar_chevrons[0];
    app.handle_click(chevron.x, chevron.y).await;
    assert!(!app.ux.sidebar_trees.expanded.contains(&busy.session_id));
    draw(&mut app);
    assert!(app.hit_map.ux.sidebar_subagents.is_empty());
    let at = chip(&app, busy.session_id, SidebarChip::Running).expect("the running chip");
    app.handle_click(at.x, at.y).await;
    assert!(app.ux.sidebar_trees.expanded.contains(&busy.session_id));
    draw(&mut app);
    let at = chip(&app, busy.session_id, SidebarChip::Running).expect("the running chip");
    app.handle_click(at.x, at.y).await;
    assert!(!app.ux.sidebar_trees.expanded.contains(&busy.session_id));
}

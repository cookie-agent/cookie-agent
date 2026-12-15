//! Archiving (`docs/site/specs/large-sessions.md` section 3): the
//! `/sessions` picker's Archived filter and Archive action, the Archived
//! page an archived session opens on (never subscribed or resumed), the
//! daemon's archive and unarchive upserts, and the Agents panel's Running,
//! Idle and Archived groups.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use cookie_agent_protocol::{
    SessionId, SessionMeta, SessionStatus, SessionTree, SessionsChangedNotification,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::{Value, json};

use crate::ui::app::*;

use super::support::*;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(character: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(character), KeyModifiers::CONTROL)
}

fn requests(recorded: &Arc<Mutex<Vec<Value>>>, method: &str) -> Vec<Value> {
    recorded
        .lock()
        .expect("recorded")
        .iter()
        .filter(|value| value["method"].as_str() == Some(method))
        .map(|value| value["params"].clone())
        .collect()
}

fn archived(mut session: SessionMeta) -> SessionMeta {
    session.archived_at = Some("2026-12-10T09:00:00Z".parse().expect("timestamp"));
    session
}

fn archived_error(session: &Value) -> Value {
    json!({
        "code": -32000,
        "message": "This session is archived.",
        "data": {"code": "session_archived", "session_id": session}
    })
}

/// The daemon of these tests: `archived` holds the sessions it has
/// archived, which it refuses to resume or subscribe; `session.list` with
/// `archived` lists `archived_root`.
struct Daemon {
    archived: Arc<Mutex<HashSet<SessionId>>>,
    recorded: Arc<Mutex<Vec<Value>>>,
}

async fn app_with_daemon(archived_root: SessionMeta) -> (App, Daemon) {
    let mut app = test_app().await;
    let archived_ids = Arc::new(Mutex::new(HashSet::from([archived_root.session_id])));
    let known = archived_ids.clone();
    let (client, recorded) = answering_client(move |method, params| {
        let session = params["session"].clone();
        let id = session.as_str().and_then(|id| id.parse::<SessionId>().ok());
        let is_archived = id.is_some_and(|id| known.lock().expect("archived").contains(&id));
        match method {
            "handshake" => Ok(json!({
                "protocol_version": cookie_agent_protocol::CLIENT_PROTOCOL_VERSION,
                "engine_version": "0.3.0",
                "origin": "client:tui-0192f3a45b6c7d8e9f00112233445566",
                "features": []
            })),
            "session.list" if params["archived"] == json!(true) => Ok(json!({
                "sessions": [serde_json::to_value(&archived_root).expect("meta")]
            })),
            "session.list" => Ok(json!({ "sessions": [] })),
            "session.get" => {
                let id = id.expect("session id");
                let mut meta = titled_meta(id, "archived work", 1);
                if is_archived {
                    meta = archived(meta);
                }
                Ok(json!({
                    "session": serde_json::to_value(meta).expect("meta"),
                    "runtimes": [],
                    "archived": is_archived.then(|| json!({
                        "archived_with": session,
                        "result": "**Shipped** the parser fix."
                    })),
                }))
            }
            "session.archive" => {
                if params["session"] == json!(REFUSED) {
                    return Err(json!({
                        "code": -32000,
                        "message": "A subagent of this session is still running.",
                        "data": {
                            "code": "session_tree_active",
                            "session_id": session,
                            "active_session_id": session,
                            "state": "running"
                        }
                    }));
                }
                known.lock().expect("archived").extend(id);
                Ok(json!({ "archived": [session] }))
            }
            "session.unarchive" => {
                if let Some(id) = id {
                    known.lock().expect("archived").remove(&id);
                }
                Ok(json!({ "unarchived": [session] }))
            }
            "session.resume" | "event.subscribe" if is_archived => Err(archived_error(&session)),
            _ => Err(json!({"code": -32601, "message": "not scripted"})),
        }
    });
    client.handshake().await.expect("handshake");
    app.client = client;
    (
        app,
        Daemon {
            archived: archived_ids,
            recorded,
        },
    )
}

/// A session id the scripted daemon refuses to archive.
const REFUSED: &str = "0192f3a4-5b6c-7d8e-9f00-112233445566";

async fn next_update(app: &mut App) {
    let update = tokio::time::timeout(std::time::Duration::from_secs(5), app.rpc_updates_rx.recv())
        .await
        .expect("rpc update timeout")
        .expect("rpc update");
    app.handle_rpc_update(update);
}

/// Handles updates until `done` holds.
async fn until(app: &mut App, done: impl Fn(&App) -> bool) {
    while !done(app) {
        next_update(app).await;
    }
}

/// Waits, as the spawned requests go out, until `done` holds.
async fn eventually(done: impl Fn() -> bool) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !done() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("in time");
}

fn opened(daemon: &Daemon, session: SessionId) -> usize {
    ["session.resume", "event.subscribe"]
        .into_iter()
        .flat_map(|method| requests(&daemon.recorded, method))
        .filter(|params| {
            params["session"] == json!(session) || params["session_id"] == json!(session)
        })
        .count()
}

#[tokio::test]
async fn the_archived_filter_lists_every_archived_root_and_back() {
    let archived_root = archived(titled_meta(SessionId::new_v7(), "old work", 1));
    let (mut app, daemon) = app_with_daemon(archived_root.clone()).await;
    let active = SessionId::new_v7();
    app.sessions = vec![titled_meta(active, "current work", 1)];
    app.modal = Modal::Sessions;
    assert_eq!(app.session_search_ids(), [active]);

    app.handle_key(ctrl('g')).await;
    until(&mut app, |app| app.sessions.len() == 2).await;
    let params = requests(&daemon.recorded, "session.list")
        .pop()
        .expect("a read of the archived roots");
    assert_eq!(params["archived"], json!(true));
    // Roots archive themselves after a week idle: the list is not windowed.
    assert!(params.get("active_since").is_none(), "{params}");
    assert_eq!(app.session_search_ids(), [archived_root.session_id]);

    // A read of the other roots keeps the archived ones listed.
    app.refresh_session_list().await;
    assert!(
        app.sessions
            .iter()
            .any(|session| session.session_id == archived_root.session_id)
    );

    app.handle_key(ctrl('g')).await;
    assert!(!app.archive.listing);
    let listed = app.session_search_ids().to_vec();
    assert!(!listed.contains(&archived_root.session_id), "{listed:?}");
    // The sidebar never lists an archived root.
    frame_rows(&mut app, crate::ui::app::sidebar::SIDEBAR_MIN_WIDTH, 30);
    assert!(
        app.hit_map
            .ux
            .sidebar_rows
            .iter()
            .all(|(_, id)| *id != archived_root.session_id)
    );
}

#[tokio::test]
async fn archive_in_the_picker_archives_the_root_or_shows_the_refusal() {
    let (mut app, daemon) =
        app_with_daemon(archived(titled_meta(SessionId::new_v7(), "old", 1))).await;
    let viewed = SessionId::new_v7();
    let other = SessionId::new_v7();
    let refused: SessionId = REFUSED.parse().expect("id");
    app.sessions = vec![
        titled_meta(viewed, "viewed", 1),
        titled_meta(other, "other", 1),
        titled_meta(refused, "busy", 1),
    ];
    app.selected = Some(viewed);
    app.tree_root = Some(viewed);
    app.modal = Modal::Sessions;
    app.session_search.focus_list();
    let highlight = |app: &mut App, session: SessionId| {
        let index = app
            .session_search_ids()
            .iter()
            .position(|id| *id == session)
            .expect("listed");
        app.picker_state.select(Some(index));
    };

    highlight(&mut app, other);
    app.handle_key(ctrl('x')).await;
    until(&mut app, |app| app.known_archived(other)).await;
    assert_eq!(
        requests(&daemon.recorded, "session.archive"),
        [json!({ "session": other })]
    );
    assert!(!app.session_search_ids().contains(&other));
    assert_eq!(app.selected, Some(viewed), "the view stays where it was");
    assert!(app.archived_page().is_none());

    // A tree still at work: the daemon's reason shows.
    highlight(&mut app, refused);
    app.handle_key(ctrl('x')).await;
    until(&mut app, |app| app.status_is_error()).await;
    assert!(app.status.contains("still running"), "{}", app.status);
    assert!(!app.known_archived(refused));

    // The button does what the key does.
    frame_rows(&mut app, 220, 30);
    let (button, _) = app
        .hit_map
        .session_picker_actions
        .iter()
        .copied()
        .find(|(_, action)| *action == SessionPickerAction::ToggleArchive)
        .expect("the archive button");
    highlight(&mut app, viewed);
    app.handle_click(button.x, button.y).await;
    until(&mut app, |app| app.known_archived(viewed)).await;
    // The viewed session was archived: its page takes the view.
    assert!(app.archived_page().is_some());
    assert!(daemon.archived.lock().expect("archived").contains(&viewed));
}

#[tokio::test]
async fn an_archived_session_opens_on_its_page_without_subscribing() {
    let root = archived(titled_meta(SessionId::new_v7(), "archived work", 1));
    let session = root.session_id;
    let (mut app, daemon) = app_with_daemon(root.clone()).await;
    app.sessions = vec![root];

    app.open_session(session);
    assert_eq!(app.selected, Some(session));
    assert!(app.archived_page().is_some());
    until(&mut app, |app| {
        app.archived_page().is_some_and(|page| page.read.is_some())
    })
    .await;
    assert_eq!(
        requests(&daemon.recorded, "session.get"),
        [json!({ "session": session })]
    );
    assert_eq!(opened(&daemon, session), 0, "never resumed or subscribed");

    let frame = frame_rows(&mut app, 100, 30).join("\n");
    // The final result, rendered as markdown (no `**` left).
    assert!(frame.contains("Shipped the parser fix."), "{frame}");
    // No composer: the page takes the keys, and none of them types.
    assert!(app.hit_map.input.is_none());
    app.handle_key(key(KeyCode::Char('x'))).await;
    assert!(app.input.as_str().is_empty());
    assert!(requests(&daemon.recorded, "session.unarchive").is_empty());
}

#[tokio::test]
async fn unarchive_on_the_page_opens_the_session() {
    let root = archived(titled_meta(SessionId::new_v7(), "archived work", 1));
    let session = root.session_id;
    let (mut app, daemon) = app_with_daemon(root.clone()).await;
    app.sessions = vec![root];
    app.open_session(session);
    frame_rows(&mut app, 100, 30);
    let button = app
        .hit_map
        .ux
        .archived_unarchive
        .expect("the unarchive button");

    app.handle_click(button.x, button.y).await;
    until(&mut app, |app| app.archive.page.is_none()).await;
    assert_eq!(
        requests(&daemon.recorded, "session.unarchive"),
        [json!({ "session": session })]
    );
    assert!(!app.known_archived(session));
    assert_eq!(app.selected, Some(session));
    // It opens as any other session: resumed and subscribed.
    eventually(|| opened(&daemon, session) >= 2).await;
}

#[tokio::test]
async fn a_session_the_daemon_refuses_as_archived_shows_its_page() {
    let unknown = SessionId::new_v7();
    let (mut app, _daemon) = app_with_daemon(archived(titled_meta(unknown, "old", 1))).await;
    // Opened from a link: this view has no metadata of it.
    app.open_session(unknown);
    assert!(app.archived_page().is_none());
    until(&mut app, |app| app.archived_page().is_some()).await;
    assert!(app.known_archived(unknown) || app.known_meta(unknown).is_none());
}

#[tokio::test]
async fn archive_and_unarchive_upserts_move_the_viewed_session() {
    let (mut app, daemon) =
        app_with_daemon(archived(titled_meta(SessionId::new_v7(), "old", 1))).await;
    let viewed = SessionId::new_v7();
    let other = SessionId::new_v7();
    app.sessions = vec![
        titled_meta(viewed, "viewed", 1),
        titled_meta(other, "other", 1),
    ];
    app.selected = Some(viewed);
    app.tree_root = Some(viewed);

    // Another session archived leaves the list, not the view.
    app.apply_sessions_change(SessionsChangedNotification::Upserted {
        session: Box::new(archived(titled_meta(other, "other", 1))),
    })
    .await;
    assert!(app.known_archived(other));
    assert!(app.archived_page().is_none());

    // The viewed one archived, by another client: its page takes over.
    app.apply_sessions_change(SessionsChangedNotification::Upserted {
        session: Box::new(archived(titled_meta(viewed, "viewed", 1))),
    })
    .await;
    assert!(app.archived_page().is_some());
    let before = opened(&daemon, viewed);

    // Unarchived elsewhere: it opens again.
    daemon.archived.lock().expect("archived").remove(&viewed);
    app.apply_sessions_change(SessionsChangedNotification::Upserted {
        session: Box::new(titled_meta(viewed, "viewed", 1)),
    })
    .await;
    assert!(app.archived_page().is_none());
    assert_eq!(app.selected, Some(viewed));
    eventually(|| opened(&daemon, viewed) > before).await;
}

fn node(session: SessionMeta, children: Vec<SessionTree>) -> SessionTree {
    SessionTree { session, children }
}

fn child(session_id: SessionId, title: &str, status: SessionStatus) -> SessionMeta {
    SessionMeta {
        title: titled_meta(session_id, title, 1).title,
        status,
        ..delegated_meta(session_id, SessionId::new_v7(), "worker")
    }
}

#[tokio::test]
async fn the_agents_panel_folds_idle_and_archived_subagents() {
    let root = SessionId::new_v7();
    let (running, idle, packed) = (
        SessionId::new_v7(),
        SessionId::new_v7(),
        SessionId::new_v7(),
    );
    let (mut app, daemon) =
        app_with_daemon(archived(child(packed, "packed", SessionStatus::Completed))).await;
    app.selected = Some(root);
    app.tree_root = Some(root);
    app.tree = Some(node(
        titled_meta(root, "root", 1),
        vec![
            node(child(idle, "idle", SessionStatus::Idle), Vec::new()),
            node(
                archived(child(packed, "packed", SessionStatus::Completed)),
                Vec::new(),
            ),
            node(
                child(running, "running", SessionStatus::Running),
                Vec::new(),
            ),
        ],
    ));
    let rows = |app: &App| {
        app.tree_entries()
            .iter()
            .map(|entry| (entry.session_id, entry.fold))
            .collect::<Vec<_>>()
    };
    // Running first; idle and archived folded behind a count.
    let folded = rows(&app);
    assert_eq!(folded.len(), 3, "{folded:?}");
    assert_eq!(folded[0], (root, None));
    assert_eq!(folded[1], (running, None));
    let fold = folded[2].1.expect("the fold line");
    assert_eq!((fold.idle, fold.archived, fold.open), (1, 1, false));

    // A click on the fold line shows them, idle before archived.
    frame_rows(&mut app, 100, 30);
    let hit = app
        .hit_map
        .tree_rows
        .iter()
        .find(|hit| hit.fold)
        .map(|hit| hit.rect)
        .expect("the fold line's row");
    app.handle_click(hit.x, hit.y).await;
    let open = rows(&app)
        .into_iter()
        .filter(|(_, fold)| fold.is_none())
        .map(|(id, _)| id)
        .collect::<Vec<_>>();
    assert_eq!(open, [root, running, idle, packed]);

    // The archived subagent opens on its page, inside the same tree. The
    // panel shows four rows: the cursor scrolls its row into view.
    app.tree_cursor = Some(packed);
    frame_rows(&mut app, 100, 30);
    let row = app
        .hit_map
        .tree_rows
        .iter()
        .find(|hit| hit.session_id == packed && !hit.fold)
        .map(|hit| hit.rect)
        .expect("the archived row");
    app.handle_click(row.x + row.width - 1, row.y).await;
    assert_eq!(app.selected, Some(packed));
    assert_eq!(app.tree_root, Some(root));
    assert!(app.archived_page().is_some());
    assert_eq!(opened(&daemon, packed), 0);

    // Folded again, the watched archived subagent still shows.
    app.toggle_tree_groups(root);
    let shown = rows(&app);
    assert!(
        shown
            .iter()
            .any(|(id, fold)| *id == packed && fold.is_none())
    );
    let fold = shown
        .iter()
        .find_map(|(_, fold)| *fold)
        .expect("the fold line");
    assert_eq!((fold.idle, fold.archived), (1, 0));
}

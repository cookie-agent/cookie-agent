//! `/sessions`: deleting the highlighted session behind a confirmation,
//! marking it read or unread, Ctrl+A between this directory's sessions
//! and every directory's, and Ctrl+O for older sessions.

use std::sync::{Arc, Mutex};

use cookie_agent_protocol::{SessionId, SessionsChangedNotification};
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

/// A picker over two sessions, the first viewed, talking to a daemon that
/// deletes whatever it is asked to.
async fn picker_app() -> (App, SessionId, SessionId, Arc<Mutex<Vec<Value>>>) {
    let mut app = test_app().await;
    let viewed = SessionId::new_v7();
    let other = SessionId::new_v7();
    app.sessions = vec![
        titled_meta(viewed, "viewed session", 1),
        titled_meta(other, "other session", 1),
    ];
    app.selected = Some(viewed);
    app.tree_root = Some(viewed);
    let (client, recorded) = answering_client(move |method, params| match method {
        "handshake" => Ok(json!({
            "protocol_version": cookie_agent_protocol::CLIENT_PROTOCOL_VERSION,
            "engine_version": "0.3.0",
            "origin": "client:tui-0192f3a45b6c7d8e9f00112233445566",
            "features": []
        })),
        "session.tree" => Ok(json!({ "tree": {
            "session": serde_json::to_value(titled_meta(
                params["session"].as_str().unwrap().parse().unwrap(),
                "tree",
                1,
            ))
            .unwrap(),
            "children": [{
                "session": serde_json::to_value(titled_meta(SessionId::new_v7(), "child", 1))
                    .unwrap(),
                "children": []
            }]
        }})),
        "session.delete" => Ok(json!({ "deleted": [params["session"]] })),
        "session.unread.set" => Ok(json!({ "changed": params["sessions"] })),
        "session.pin.set" => Ok(json!({ "changed": params["sessions"] })),
        "session.list" => Ok(json!({ "sessions": [] })),
        _ => Err(json!({"code": -32601, "message": "not scripted"})),
    });
    client.handshake().await.expect("handshake");
    app.client = client;
    app.modal = Modal::Sessions;
    frame_rows(&mut app, 100, 30);
    (app, viewed, other, recorded)
}

/// Highlights the picker row of `session`.
fn highlight(app: &mut App, session: SessionId) {
    let index = app
        .session_search_ids()
        .iter()
        .position(|id| *id == session)
        .expect("listed session");
    app.picker_state.select(Some(index));
}

async fn next_update(app: &mut App) {
    let update = tokio::time::timeout(std::time::Duration::from_secs(5), app.rpc_updates_rx.recv())
        .await
        .expect("rpc update timeout")
        .expect("rpc update");
    app.handle_rpc_update(update);
}

#[tokio::test]
async fn deleting_asks_first_and_sends_the_guard_the_picker_showed() {
    let (mut app, viewed, other, recorded) = picker_app().await;
    highlight(&mut app, other);
    let shown = app
        .sessions
        .iter()
        .find(|session| session.session_id == other)
        .expect("other")
        .last_event_seq;

    app.handle_key(ctrl('d')).await;
    let prompt = app
        .session_delete
        .clone()
        .expect("a delete waits for confirmation");
    assert_eq!(prompt.session.session_id, other);
    // The tree's size arrives on its own.
    next_update(&mut app).await;
    assert_eq!(app.session_delete.as_ref().unwrap().subagents, Some(1));
    let frame = frame_rows(&mut app, 100, 30).join("\n");
    assert!(frame.contains("Delete “other session”?"), "{frame}");
    assert!(
        frame.contains("Its 1 subagent session goes with it."),
        "{frame}"
    );

    // Esc keeps it, and nothing was sent.
    app.handle_key(key(KeyCode::Esc)).await;
    assert!(app.session_delete.is_none());
    assert_eq!(app.modal, Modal::Sessions);
    assert!(requests(&recorded, "session.delete").is_empty());

    // Delete in the list asks again; y deletes.
    app.session_search.focus_list();
    app.handle_key(key(KeyCode::Delete)).await;
    assert!(app.session_delete.is_some());
    app.handle_key(key(KeyCode::Char('y'))).await;
    while requests(&recorded, "session.delete").is_empty() {
        next_update(&mut app).await;
    }
    loop {
        next_update(&mut app).await;
        if app.status.starts_with("Deleted") {
            break;
        }
    }
    assert_eq!(
        requests(&recorded, "session.delete"),
        [json!({ "session": other, "expected_last_seq": shown })]
    );
    assert!(
        app.sessions
            .iter()
            .all(|session| session.session_id != other)
    );
    assert_eq!(
        app.selected,
        Some(viewed),
        "another session's delete leaves the view"
    );
}

#[tokio::test]
async fn the_buttons_confirm_and_cancel_like_their_keys() {
    let (mut app, _, other, _) = picker_app().await;
    highlight(&mut app, other);
    let (delete, _) = app
        .hit_map
        .session_picker_actions
        .iter()
        .copied()
        .find(|(_, action)| *action == SessionPickerAction::Delete)
        .expect("the delete button");
    app.handle_click(delete.x, delete.y).await;
    assert!(app.session_delete.is_some());
    frame_rows(&mut app, 100, 30);
    // While it waits, the rows behind it do not act.
    let row = app.hit_map.picker_rows[0].rect;
    assert_eq!(app.pointer_target_at(row.x, row.y), None);
    let (cancel, _) = app
        .hit_map
        .confirm_buttons
        .iter()
        .copied()
        .find(|(_, button)| *button == ConfirmButton::Cancel)
        .expect("cancel");
    app.handle_click(cancel.x, cancel.y).await;
    assert!(app.session_delete.is_none());
    assert_eq!(app.status, "Kept “other session”.");
}

#[tokio::test]
async fn ctrl_a_lists_every_directory_and_back() {
    let (mut app, _, _, recorded) = picker_app().await;
    app.cwd = Some("/workspace".into());
    assert!(
        frame_rows(&mut app, 280, 30)
            .join("\n")
            .contains("Sessions — this directory")
    );

    let before = requests(&recorded, "session.list").len();
    app.handle_key(ctrl('a')).await;
    assert!(app.session_scope_all);
    drive_until_recorded_request(&mut app, &recorded, "session.list", before + 1).await;
    let listed = requests(&recorded, "session.list");
    assert_eq!(
        listed.last().map(|params| params.get("cwd_identity")),
        Some(None),
        "no directory filter"
    );
    let frame = frame_rows(&mut app, 280, 30).join("\n");
    assert!(frame.contains("Sessions — all directories"), "{frame}");
    assert!(frame.contains("This directory (ctrl+a)"), "{frame}");

    let (toggle, _) = app
        .hit_map
        .session_picker_actions
        .iter()
        .copied()
        .find(|(_, action)| *action == SessionPickerAction::ToggleScope)
        .expect("the scope button");
    let before = requests(&recorded, "session.list").len();
    app.handle_click(toggle.x, toggle.y).await;
    assert!(!app.session_scope_all);
    drive_until_recorded_request(&mut app, &recorded, "session.list", before + 1).await;
    assert_eq!(
        requests(&recorded, "session.list")
            .last()
            .map(|params| params["cwd_identity"].clone()),
        Some(json!("/workspace"))
    );
}

#[tokio::test]
async fn every_directory_rows_name_the_directory() {
    let (mut app, _, other, _) = picker_app().await;
    let mut elsewhere = titled_meta(SessionId::new_v7(), "elsewhere", 1);
    elsewhere.cwd_identity = cookie_agent_protocol::CwdIdentity::new("/srv/lab/project").unwrap();
    elsewhere.attachments = vec![cookie_agent_protocol::RuntimeAttachment {
        name: cookie_agent_protocol::AttachmentName::new("labpc_project").unwrap(),
        runtime_id: cookie_agent_protocol::RuntimeId::new("labpc").unwrap(),
        capability: cookie_agent_protocol::CapabilityName::coding(),
        kind: cookie_agent_protocol::RuntimeKind::new("coding").unwrap(),
        workspace: Some("/srv/lab/project".into()),
    }];
    app.sessions.push(elsewhere);
    app.session_scope_all = true;
    app.note_sessions_changed();
    // No runtime has reported a home: directories show absolute.
    let frame = frame_rows(&mut app, 100, 30).join("\n");
    assert!(frame.contains("· /srv/lab/project)"), "{frame}");
    assert!(frame.contains("· /workspace)"), "{frame}");

    // Once `labpc` reports its home, its session's directory shows under it;
    // the session without attachments stays absolute.
    let listing: cookie_agent_protocol::RuntimesListResult = serde_json::from_value(json!({
        "runtimes": [{"runtime_id": "labpc", "lifetime": "dial_in", "connected": true,
                      "capabilities": [], "home": "/srv/lab"}],
        "instances": []
    }))
    .unwrap();
    app.install_runtime_homes(
        cookie_agent_client_state::paths::RuntimeHomes::from_listing(&listing),
    );
    let frame = frame_rows(&mut app, 100, 30).join("\n");
    assert!(frame.contains("· ~/project)"), "{frame}");
    assert!(frame.contains("· /workspace)"), "{frame}");
    let _ = other;
}

#[tokio::test]
async fn a_removed_viewed_session_is_left_for_a_new_session() {
    let (mut app, viewed, other, _) = picker_app().await;
    app.modal = Modal::None;
    app.apply_sessions_change(SessionsChangedNotification::Removed { session_id: viewed })
        .await;
    assert_eq!(app.selected, None);
    assert_eq!(app.tree_root, None);
    assert!(
        app.sessions
            .iter()
            .all(|session| session.session_id != viewed)
    );
    assert!(
        app.sessions
            .iter()
            .any(|session| session.session_id == other)
    );
    assert_eq!(app.status, "The session was deleted.");
}

#[tokio::test]
async fn an_unread_session_shows_a_dot_and_ctrl_k_marks_it_read() {
    let (mut app, _, other, recorded) = picker_app().await;
    app.sessions
        .iter_mut()
        .find(|session| session.session_id == other)
        .expect("other")
        .unread = true;
    app.note_sessions_changed();
    highlight(&mut app, other);
    // Wide enough for the full labels.
    let frame = frame_rows(&mut app, 280, 30).join("\n");
    assert!(frame.contains("● other session"), "{frame}");
    assert!(!frame.contains("● viewed session"), "{frame}");
    assert!(frame.contains("Mark read (ctrl+k)"), "{frame}");

    app.handle_key(ctrl('k')).await;
    while app.status.is_empty() || !app.status.starts_with("Marked") {
        next_update(&mut app).await;
    }
    assert_eq!(app.status, "Marked 1 session read.");
    assert_eq!(
        requests(&recorded, "session.unread.set"),
        [json!({ "sessions": [other], "unread": false })]
    );
}

/// Ctrl+T pins the highlighted session, and unpins a pinned one, which
/// leads the picker under a header of its own
/// (`docs/site/specs/session-pins-and-filters.md`).
#[tokio::test]
async fn ctrl_t_pins_the_highlighted_session_and_a_pinned_one_leads() {
    let (mut app, viewed, other, recorded) = picker_app().await;
    highlight(&mut app, other);
    app.status.clear();
    app.handle_key(ctrl('t')).await;
    while app.status.is_empty() {
        next_update(&mut app).await;
    }
    assert_eq!(
        requests(&recorded, "session.pin.set"),
        [json!({ "sessions": [other], "pinned": true })]
    );

    // The daemon's announcement pins it here too.
    app.sessions
        .iter_mut()
        .find(|session| session.session_id == other)
        .expect("other")
        .pinned = true;
    app.note_sessions_changed();
    let rows = app.current_session_search_rows().to_vec();
    assert!(matches!(
        rows[0],
        crate::ui::pickers::SessionSearchRow::Header {
            group: cookie_agent_client_state::rows::SessionSortGroup::Pinned,
            ..
        }
    ));
    assert_eq!(rows[1].session_id(), Some(other));
    assert!(rows[2..].iter().any(|row| row.session_id() == Some(viewed)));
    let frame = frame_rows(&mut app, 120, 30);
    let pinned_row = frame
        .iter()
        .find(|line| line.contains("other session"))
        .expect("the pinned row");
    assert!(
        pinned_row.contains(crate::ui::pickers::PIN_MARK),
        "{pinned_row}"
    );

    highlight(&mut app, other);
    app.status.clear();
    app.handle_key(ctrl('t')).await;
    while app.status.is_empty() {
        next_update(&mut app).await;
    }
    assert_eq!(
        requests(&recorded, "session.pin.set")[1],
        json!({ "sessions": [other], "pinned": false })
    );
}

/// The list asks for the last 30 days, offers older sessions while the
/// daemon has any, and adds them a page at a time
/// (`docs/site/specs/session-storage-v3.md` section 4.3).
#[tokio::test]
async fn ctrl_o_adds_older_sessions_while_the_daemon_has_any() {
    let mut app = test_app().await;
    let recent = titled_meta(SessionId::new_v7(), "recent", 1);
    let older = titled_meta(SessionId::new_v7(), "older", 1);
    let answers = (recent.clone(), older.clone());
    let (client, recorded) = answering_client(move |method, params| match method {
        "handshake" => Ok(json!({
            "protocol_version": cookie_agent_protocol::CLIENT_PROTOCOL_VERSION,
            "engine_version": "0.4.0",
            "origin": "client:tui-0192f3a45b6c7d8e9f00112233445566",
            "features": []
        })),
        "session.list" if params.get("before").is_some() => Ok(json!({
            "sessions": [answers.1.clone()],
        })),
        "session.list" if params.get("active_since").is_some() => Ok(json!({
            "sessions": [answers.0.clone()],
            "older": "2026-09-01T00:00:00Z",
        })),
        "session.list" => Ok(json!({ "sessions": [answers.0.clone(), answers.1.clone()] })),
        _ => Err(json!({"code": -32601, "message": "not scripted"})),
    });
    client.handshake().await.expect("handshake");
    app.client = client;
    app.modal = Modal::Sessions;
    app.session_scope_all = true;

    app.refresh_session_list().await;
    let first = requests(&recorded, "session.list");
    assert!(first[0]["active_since"].is_string(), "{first:?}");
    assert!(first[0].get("before").is_none());
    assert_eq!(app.session_search_ids(), vec![recent.session_id]);
    frame_rows(&mut app, 100, 30);
    assert!(
        app.hit_map
            .session_picker_actions
            .iter()
            .any(|(_, action)| *action == SessionPickerAction::ShowOlder)
    );

    let before = requests(&recorded, "session.list").len();
    app.handle_key(ctrl('o')).await;
    drive_until_recorded_request(&mut app, &recorded, "session.list", before + 1).await;
    let older_id = older.session_id;
    updates_until(&mut app, |app| {
        app.sessions
            .iter()
            .any(|session| session.session_id == older_id)
    })
    .await;
    let page = requests(&recorded, "session.list");
    assert_eq!(
        page.last(),
        Some(&json!({ "before": "2026-09-01T00:00:00Z" }))
    );
    let mut shown = app.session_search_ids().to_vec();
    shown.sort();
    let mut expected = vec![recent.session_id, older.session_id];
    expected.sort();
    assert_eq!(shown, expected);
    frame_rows(&mut app, 100, 30);
    assert!(
        app.hit_map
            .session_picker_actions
            .iter()
            .all(|(_, action)| *action != SessionPickerAction::ShowOlder),
        "nothing is older"
    );

    // Every session is shown now, so the next read asks for every one.
    app.refresh_session_list().await;
    assert_eq!(requests(&recorded, "session.list").last(), Some(&json!({})));
}

/// Below 100 columns the picker takes the full width and every row between
/// the header and the bar, heads each group once with the day in a column,
/// and its actions shrink to their keys, so every one of them fits.
#[tokio::test]
async fn a_narrow_picker_is_compact() {
    let (mut app, _viewed, other, _recorded) = picker_app().await;
    // A day apart: the wide picker heads each day.
    app.sessions
        .iter_mut()
        .find(|session| session.session_id == other)
        .expect("other")
        .last_activity = "2026-08-05T12:00:00Z".parse().expect("timestamp");
    app.note_sessions_changed();
    let headers = |app: &mut App| {
        app.current_session_search_rows()
            .iter()
            .filter(|row| row.session_id().is_none())
            .count()
    };

    let wide = frame_rows(&mut app, 120, 30);
    let wide_picker = app.hit_map.picker.expect("picker");
    let wide_actions = app.hit_map.session_picker_actions.len();
    assert_eq!(headers(&mut app), 2, "{wide:#?}");
    assert!(wide_picker.width < 120);
    // A row too narrow for the full labels takes the key labels, so every
    // action keeps its button.
    assert!(wide_actions >= 6, "{wide:#?}");

    let narrow = frame_rows(&mut app, 80, 24);
    let picker = app.hit_map.picker.expect("picker");
    assert_eq!(picker.width, 80, "{narrow:#?}");
    assert_eq!(headers(&mut app), 1, "{narrow:#?}");
    // Every action has its button, where the wide labels would not fit.
    assert!(
        app.hit_map.session_picker_actions.len() >= wide_actions,
        "{narrow:#?}"
    );
    assert!(app.hit_map.session_picker_actions.len() >= 6, "{narrow:#?}");
    // Both sessions are listed, each with its row.
    assert_eq!(app.hit_map.picker_rows.len(), 2);
    assert!(narrow.iter().any(|row| row.contains("viewed session")));
}

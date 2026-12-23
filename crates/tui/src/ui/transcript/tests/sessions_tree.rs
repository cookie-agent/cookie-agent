use crate::ui::transcript::*;

use cookie_agent_protocol::{
    EventPayload, ModelSelection, RunSelection, SafeErrorMessage, SessionId, SessionStatus,
    SessionTitle, SessionTree, SessionsChangedNotification,
};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::ClientDelivery;

use crate::ui::app::*;

use crate::ui::pickers::SearchPickerFocus;

use crate::ui::slash::SlashCommand;

use super::support::*;

#[tokio::test]
async fn session_picker_rows_invalidate_on_title_patch() {
    let mut app = test_app().await;
    let session = SessionId::new_v7();
    app.sessions.push(titled_meta(session, "before title", 1));
    let labels = |app: &mut App| -> Vec<String> {
        app.current_session_search_rows()
            .iter()
            .filter_map(|row| match row {
                crate::ui::pickers::SessionSearchRow::Session { label, .. } => Some(label.clone()),
                _ => None,
            })
            .collect()
    };
    let before = labels(&mut app);
    assert!(
        before.iter().any(|label| label.contains("before title")),
        "cached rows contain the initial title: {before:?}"
    );

    app.apply_title_patch(
        session,
        Some(SessionTitle::new("after title").expect("title")),
        2,
    );

    let after = labels(&mut app);
    assert!(
        after.iter().any(|label| label.contains("after title")),
        "title patch rebuilds the cached rows: {after:?}"
    );
    assert!(
        !after.iter().any(|label| label.contains("before title")),
        "stale title is gone from the rebuilt rows: {after:?}"
    );
}

#[tokio::test]
async fn title_events_patch_tree_rows_immediately_and_stale_tree_cannot_overwrite() {
    let mut app = test_app().await;
    let root = SessionId::new_v7();
    let child = SessionId::new_v7();
    app.tree_root = Some(root);
    app.selected = Some(root);
    app.tree = Some(SessionTree {
        session: session_meta(root),
        children: vec![SessionTree {
            session: session_meta(child),
            children: Vec::new(),
        }],
    });
    unfold(&mut app, [root]);
    // Immediate patch from the title event.
    app.apply_title_patch(
        child,
        Some(SessionTitle::new("worker done").expect("title")),
        7,
    );
    let entries = app.tree_entries();
    assert!(entries.iter().any(|entry| {
        entry.session_id == child
            && tree_meta(&app, child)
                .title
                .as_ref()
                .is_some_and(|t| t.as_str() == "worker done")
    }));
    assert_eq!(app.title_sequences[&child], 7);

    // A stale tree response (title seq 3 < 7) must not overwrite.
    let mut stale = SessionTree {
        session: session_meta(root),
        children: vec![SessionTree {
            session: titled_meta(child, "old title", 3),
            children: Vec::new(),
        }],
    };
    app.patch_tree_titles(&mut stale);
    assert_eq!(stale.children[0].session.title_updated_seq, 7);
    assert_eq!(
        stale.children[0]
            .session
            .title
            .as_ref()
            .map(|title| title.as_str()),
        Some("worker done")
    );

    // An older event never patches over a newer one.
    app.apply_title_patch(
        child,
        Some(SessionTitle::new("regression").expect("title")),
        5,
    );
    let entries = app.tree_entries();
    assert!(entries.iter().any(|entry| {
        entry.session_id == child
            && tree_meta(&app, child)
                .title
                .as_ref()
                .is_some_and(|t| t.as_str() == "worker done")
    }));

    // A user reset clears the title at a newer sequence.
    app.apply_title_patch(child, None, 9);
    let entries = app.tree_entries();
    assert!(entries.iter().any(|entry| entry.session_id == child
        && tree_meta(&app, child).title.is_none()
        && tree_meta(&app, child).title_updated_seq == 9));
    let _ = root;
}

#[tokio::test]
async fn agent_tree_rows_are_agent_colon_title() {
    let mut app = test_app().await;
    let root = SessionId::new_v7();
    app.tree = Some(SessionTree {
        session: titled_meta(root, "fix the flaky test", 2),
        children: Vec::new(),
    });
    app.selected = Some(root);
    let entries = app.tree_entries();
    // Primary text is exactly `agent-id:session-title` with no session
    // ID, after only the status column: cursor and watch carry no glyphs.
    let label = app.tree_row_label(&entries[0]);
    assert_eq!(label, "   primary:fix the flaky test");
    let root_id = root.to_string();
    assert!(!label.contains(&root_id));
    assert!(!label.contains(&root_id[..8]));
    // Untitled sessions render the exact untitled placeholder.
    let untitled = SessionId::new_v7();
    app.tree = Some(SessionTree {
        session: session_meta(untitled),
        children: Vec::new(),
    });
    let entries = app.tree_entries();
    assert_eq!(app.tree_row_label(&entries[0]), "   primary:untitled");
}

#[tokio::test]
async fn a_refreshed_tree_orders_active_siblings_by_incoming_message() {
    let mut app = test_app().await;
    let root = SessionId::new_v7();
    let ids = [
        SessionId::new_v7(),
        SessionId::new_v7(),
        SessionId::new_v7(),
    ];
    let at = |seconds| jiff::Timestamp::new(seconds, 0).expect("timestamp");
    let child = |id, title, message, activity| SessionTree {
        session: cookie_agent_protocol::SessionMeta {
            status: SessionStatus::Running,
            last_incoming_message: Some(at(message)),
            last_activity: at(activity),
            ..titled_meta(id, title, 2)
        },
        children: Vec::new(),
    };
    app.tree_root = Some(root);
    app.selected = Some(root);
    app.selection_generation = 7;
    app.tree_refresh_in_flight = Some((7, 11));
    app.handle_rpc_update(RpcUpdate::Tree {
        session_id: root,
        generation: 7,
        request_id: 11,
        tree: Box::new(SessionTree {
            session: titled_meta(root, "root", 2),
            children: vec![
                child(ids[2], "older message, newer output", 100, 600),
                child(ids[0], "newest message", 300, 400),
                child(ids[1], "middle message", 200, 500),
            ],
        }),
    });
    let order = app
        .tree_entries()
        .into_iter()
        .skip(1)
        .map(|entry| entry.session_id)
        .collect::<Vec<_>>();
    assert_eq!(order, ids);
}

#[tokio::test]
async fn watched_and_cursor_tree_rows_carry_no_marker_glyph() {
    let mut app = test_app().await;
    let meta = |id: SessionId, title: &str| {
        let mut meta = titled_meta(id, title, 1);
        meta.status = SessionStatus::Failed;
        meta
    };
    let watched = SessionId::new_v7();
    let other = SessionId::new_v7();
    let sibling = SessionId::new_v7();
    let mut other_meta = meta(other, "cursor child");
    other_meta.status = SessionStatus::Running;
    app.selected = Some(watched);
    app.tree_root = Some(watched);
    app.tree = Some(SessionTree {
        session: meta(watched, "watched root"),
        children: vec![
            SessionTree {
                session: other_meta,
                children: Vec::new(),
            },
            SessionTree {
                session: meta(sibling, "plain sibling"),
                children: Vec::new(),
            },
        ],
    });
    // The keyboard cursor sits on the first child, apart from the watched
    // root.
    app.tree_cursor = Some(other);
    rendered_frame(&mut app, 80, 24);
    assert_eq!(app.hit_map.tree_rows.len(), 3);

    // No row carries a cursor or watch glyph.
    let entries = app.tree_entries();
    for entry in &entries {
        let label = app.tree_row_label(entry);
        assert!(!label.contains(['●', '>']), "{label:?}");
    }
}

#[tokio::test]
async fn opening_an_unread_finish_holds_its_priority_not_its_picker_position() {
    let mut app = test_app().await;
    let running = SessionId::new_v7();
    let finished = SessionId::new_v7();
    let history = SessionId::new_v7();
    let mut active = session_meta(running);
    active.status = SessionStatus::Running;
    active.last_incoming_message = Some("2026-08-06T09:00:00Z".parse().unwrap());
    let mut result = session_meta(finished);
    result.status = SessionStatus::Completed;
    result.unread = true;
    result.last_incoming_message = Some("2026-08-06T10:00:00Z".parse().unwrap());
    result.last_activity = "2026-08-06T10:30:00Z".parse().unwrap();
    app.sessions = vec![session_meta(history), active.clone(), result.clone()];

    app.run_command(SlashCommand::Sessions).await;
    assert_eq!(app.session_search_ids(), [finished, running, history]);
    app.choose_picker_entry(0).await;
    assert_eq!(app.viewed_session(), Some(finished));
    result.unread = false;
    app.apply_sessions_change(SessionsChangedNotification::Upserted {
        session: Box::new(result),
    })
    .await;

    app.run_command(SlashCommand::Sessions).await;
    assert_eq!(app.session_search_ids(), [finished, running, history]);
    active.last_incoming_message = Some("2026-08-06T11:00:00Z".parse().unwrap());
    app.apply_sessions_change(SessionsChangedNotification::Upserted {
        session: Box::new(active),
    })
    .await;
    assert_eq!(app.session_search_ids(), [running, finished, history]);
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
        .await;
    assert_eq!(app.viewed_session(), Some(finished));
    assert_eq!(app.session_search_ids(), [running, finished, history]);

    app.run_command(SlashCommand::Sessions).await;
    app.choose_picker_entry(0).await;
    assert_eq!(app.viewed_session(), Some(running));
    assert_eq!(app.session_search_ids(), [running, history, finished]);

    // Reopening it now that it is read does not grant the old hold.
    app.run_command(SlashCommand::Sessions).await;
    app.choose_picker_entry(2).await;
    assert_eq!(app.viewed_session(), Some(finished));
    assert_eq!(app.session_search_ids(), [running, history, finished]);
}

#[tokio::test]
async fn delegation_panel_applies_priority_to_each_sibling_set_and_holds_only_the_watched_node() {
    let mut app = test_app().await;
    let root = SessionId::new_v7();
    let branch = SessionId::new_v7();
    let pinned = SessionId::new_v7();
    let running = SessionId::new_v7();
    let finished = SessionId::new_v7();
    let history = SessionId::new_v7();
    let other_root = SessionId::new_v7();
    let mut root_meta = session_meta(root);
    root_meta.status = SessionStatus::Completed;
    root_meta.unread = true;
    root_meta.last_activity = "2026-08-06T11:00:00Z".parse().unwrap();
    let mut pin = delegated_meta(pinned, root, "pinned");
    pin.pinned = true;
    let mut active = delegated_meta(running, root, "running");
    active.status = SessionStatus::Running;
    active.last_incoming_message = Some("2026-08-06T09:00:00Z".parse().unwrap());
    let mut result = delegated_meta(finished, root, "finished");
    result.status = SessionStatus::Completed;
    result.unread = true;
    result.last_incoming_message = Some("2026-08-06T10:00:00Z".parse().unwrap());
    result.last_activity = "2026-08-06T10:30:00Z".parse().unwrap();
    let leaf = |session| SessionTree {
        session,
        children: Vec::new(),
    };
    let tree = SessionTree {
        session: root_meta.clone(),
        children: vec![SessionTree {
            session: delegated_meta(branch, root, "branch"),
            children: vec![
                leaf(delegated_meta(history, root, "history")),
                leaf(active),
                leaf(result.clone()),
                leaf(pin),
            ],
        }],
    };
    app.sessions = vec![session_meta(other_root), root_meta.clone()];
    app.tree_root = Some(root);
    app.client = answering_client(move |method, _| match method {
        "session.tree" => Ok(serde_json::json!({"tree": tree})),
        _ => Err(serde_json::json!({"code": -32601, "message": "not scripted"})),
    })
    .0;
    app.refresh_tree().await;
    unfold(&mut app, [branch]);
    let ids = |app: &App| {
        session_rows(app)
            .into_iter()
            .map(|entry| entry.session_id)
            .collect::<Vec<_>>()
    };
    // The running subagent leads; the idle ones keep their priority order.
    assert_eq!(
        ids(&app),
        [root, branch, running, pinned, finished, history]
    );
    assert_eq!(app.session_search_ids(), [root, other_root]);

    app.watch_session(finished);
    root_meta.unread = false;
    app.apply_sessions_change(SessionsChangedNotification::Upserted {
        session: Box::new(root_meta),
    })
    .await;
    // Being present on the child can mark the root read, but does not hold
    // that different session up in the picker.
    assert_eq!(app.session_search_ids(), [other_root, root]);
    result.unread = false;
    app.apply_sessions_change(SessionsChangedNotification::Upserted {
        session: Box::new(result),
    })
    .await;
    assert_eq!(
        ids(&app),
        [root, branch, running, pinned, finished, history]
    );
    assert!(
        !app.tree_entries()
            .into_iter()
            .any(|entry| entry.session_id == finished && tree_meta(&app, finished).unread)
    );

    app.watch_session(branch);
    assert_eq!(app.tree_root, Some(root));
    assert_eq!(app.tree_cursor, Some(branch));
    assert_eq!(
        ids(&app),
        [root, branch, running, pinned, history, finished]
    );
}

#[tokio::test]
async fn an_uncached_open_reads_its_priority_before_presence_marks_it_read() {
    let mut app = test_app().await;
    let session = SessionId::new_v7();
    let mut result = session_meta(session);
    result.status = SessionStatus::Completed;
    result.unread = true;
    result.last_activity = "2026-08-06T10:30:00Z".parse().unwrap();
    let tree = SessionTree {
        session: result.clone(),
        children: Vec::new(),
    };
    let (client, recorded) = answering_client(move |method, _| match method {
        "session.tree" => Ok(serde_json::json!({"tree": tree})),
        "client.presence" => Ok(serde_json::json!({})),
        _ => Err(serde_json::json!({"code": -32601, "message": "not scripted"})),
    });
    app.client = client;
    let other = SessionId::new_v7();
    app.sessions = vec![session_meta(other)];
    app.watch_session(session);
    app.focus_changed(true);
    wait_for_method(&recorded, "client.presence", 1).await;
    assert!(last_request_params(&recorded, "client.presence")["session"].is_null());

    updates_until(&mut app, |app| app.tree.is_some()).await;
    app.report_presence();
    wait_for_method(&recorded, "client.presence", 2).await;
    assert_eq!(
        last_request_params(&recorded, "client.presence")["session"],
        session.to_string()
    );

    result.unread = false;
    app.session_scope_all = true;
    app.apply_sessions_change(SessionsChangedNotification::Upserted {
        session: Box::new(result),
    })
    .await;
    assert_eq!(app.session_search_ids(), [session, other]);
}

#[tokio::test]
async fn session_search_filters_titles_and_untitled_placeholder() {
    let mut app = test_app().await;
    let first = titled_meta(SessionId::new_v7(), "quarterly report", 1);
    let second = session_meta(SessionId::new_v7());
    app.sessions = vec![first, second];
    assert_eq!(
        app.current_session_search_rows()
            .iter()
            .filter(|row| row.session_id().is_some())
            .count(),
        2
    );
    app.session_search
        .input_mut()
        .set_buffer("quarterly".into());
    assert_eq!(
        app.current_session_search_rows()
            .iter()
            .filter(|row| row.session_id().is_some())
            .count(),
        1
    );
    app.session_search.input_mut().set_buffer("untitled".into());
    assert_eq!(
        app.current_session_search_rows()
            .iter()
            .filter(|row| row.session_id().is_some())
            .count(),
        1
    );
    app.session_search.input_mut().set_buffer("primary".into());
    assert!(
        app.current_session_search_rows()
            .iter()
            .all(|row| row.session_id().is_none())
    );
}

#[tokio::test]
async fn session_picker_lists_only_root_sessions() {
    let mut app = test_app().await;
    let root = SessionId::new_v7();
    let child = SessionId::new_v7();
    // Watching a delegated child keeps its metadata in the general session
    // cache (titles, statuses, permission-mode rooting all read it), but
    // the picker selects a session tree so the child must not resurface.
    let mut delegated = delegated_meta(child, root, "worker");
    delegated.title =
        Some(cookie_agent_protocol::SessionTitle::new("delegated leaf").expect("title"));
    app.sessions = vec![session_meta(root), delegated];

    let ids = app
        .current_session_search_rows()
        .iter()
        .filter_map(|row| row.session_id())
        .collect::<Vec<_>>();
    assert_eq!(ids, vec![root]);
    assert_eq!(app.picker_sessions().count(), 1);

    app.modal = Modal::Sessions;
    let frame = rendered_frame(&mut app, 80, 24);
    assert!(
        frame.contains("Sessions — this directory (1/1)"),
        "picker header: {frame}"
    );
    assert!(
        frame.contains("untitled"),
        "the root row is missing: {frame}"
    );
    assert!(
        !frame.contains("delegated leaf"),
        "delegated child leaked into the picker: {frame}"
    );
}

#[tokio::test]
async fn session_search_headers_are_not_clickable_and_click_reroots() {
    let mut app = test_app().await;
    let first = SessionId::new_v7();
    let second = SessionId::new_v7();
    app.sessions = vec![
        titled_meta(first, "first session", 1),
        titled_meta(second, "second session", 1),
    ];
    app.modal = Modal::Sessions;
    frame_rows(&mut app, 100, 30);
    assert_eq!(app.hit_map.picker_rows.len(), 2);
    let picker = app.hit_map.picker.expect("picker");
    app.handle_wheel(picker.x + 1, picker.y + 1, false);
    assert_eq!(app.session_search.focus(), SearchPickerFocus::List);
    assert_eq!(app.picker_state.selected(), Some(1));
    let header_y = app.hit_map.picker_rows[0].rect.y.saturating_sub(1);
    let picker_x = picker.x + 1;
    app.handle_click(picker_x, header_y).await;
    assert_eq!(app.modal, Modal::Sessions);
    let hit = app.hit_map.picker_rows[1].rect;
    app.handle_click(hit.x, hit.y).await;
    assert_eq!(app.modal, Modal::None);
    assert_eq!(app.tree_root, Some(second));
}

#[tokio::test]
async fn session_search_enter_selects_and_live_title_patch_updates_open_overlay() {
    let mut app = test_app().await;
    let session = SessionId::new_v7();
    app.sessions = vec![titled_meta(session, "before rename", 1)];
    app.modal = Modal::Sessions;
    let before = frame_rows(&mut app, 100, 30).join("\n");
    assert!(before.contains("before rename"));
    app.apply_title_patch(
        session,
        Some(SessionTitle::new("after rename").expect("title")),
        2,
    );
    let after = frame_rows(&mut app, 100, 30).join("\n");
    assert!(after.contains("after rename"));
    assert!(!after.contains("before rename"));

    // One Enter in the search opens the highlighted session.
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert_eq!(app.modal, Modal::None);
    assert_eq!(app.tree_root, Some(session));
}

#[tokio::test]
async fn agent_panel_stays_visible_for_subagents_waiting_between_turns() {
    use cookie_agent_protocol::WaitingOn;

    let mut app = test_app().await;
    let root = SessionId::new_v7();
    let worker = SessionId::new_v7();
    let mut child = delegated_meta(worker, root, "worker");
    child.status = SessionStatus::Completed;
    app.tree_root = Some(root);
    app.tree = Some(SessionTree {
        session: session_meta(root),
        children: vec![SessionTree {
            session: child.clone(),
            children: Vec::new(),
        }],
    });
    app.set_selected_session(root);
    unfold(&mut app, [root]);
    assert_agent_panel_visible(&mut app, false);
    let child_row = |app: &App| {
        app.tree_entries()
            .into_iter()
            .find(|entry| entry.session_id == worker)
            .expect("the worker in the tree")
    };
    let inactive_label = app.tree_row_label(&child_row(&app));

    for kind in [WaitingOn::BackgroundCall, WaitingOn::Subagent] {
        child.waiting_on = vec![kind];
        assert!(
            app.apply_sessions_change(SessionsChangedNotification::Upserted {
                session: Box::new(child.clone()),
            })
            .await
        );
        assert_agent_panel_visible(&mut app, true);
        let entry = child_row(&app);
        let waiting_label = app.tree_row_label(&entry);
        assert_ne!(waiting_label, inactive_label);
        let mut running = tree_meta(&app, entry.session_id).clone();
        running.status = SessionStatus::Running;
        let running_label = app.tree_row_text(&entry, &running);
        assert_ne!(waiting_label, running_label);
        assert_eq!(
            UnicodeWidthStr::width(waiting_label.as_str()),
            UnicodeWidthStr::width(running_label.as_str())
        );
    }

    child.waiting_on.clear();
    app.apply_sessions_change(SessionsChangedNotification::Upserted {
        session: Box::new(child),
    })
    .await;
    assert_agent_panel_visible(&mut app, false);
}

#[tokio::test]
async fn agent_tree_status_icons_keep_row_hit_geometry_intact() {
    let mut app = test_app().await;
    let statuses = [
        (SessionStatus::Running, "⏳ "),
        (SessionStatus::Idle, "   "),
        (SessionStatus::Completed, "   "),
        (SessionStatus::Failed, "   "),
        (SessionStatus::Cancelled, "   "),
        (SessionStatus::Interrupted, "   "),
    ];
    let root = SessionId::new_v7();
    let mut root_meta = titled_meta(root, "root", 1);
    root_meta.status = statuses[0].0;
    app.tree = Some(SessionTree {
        session: root_meta,
        children: statuses[1..]
            .iter()
            .enumerate()
            .map(|(index, (status, _))| {
                let mut meta = titled_meta(SessionId::new_v7(), &format!("child {index}"), 1);
                meta.status = *status;
                // Waiting for the user keeps it with the running ones
                // whatever its status, so no row moves between groups.
                meta.needs_you = vec![cookie_agent_protocol::NeedsYou::Approval];
                SessionTree {
                    session: meta,
                    children: Vec::new(),
                }
            })
            .collect(),
    });
    let entries = app.tree_entries();
    for (entry, (_, icon)) in entries.iter().zip(statuses) {
        let label = app.tree_row_label(entry);
        assert!(label.contains(&format!("{icon}primary:")));
        if icon == "   " {
            assert!(!label.contains(['✅', '⏳', '✓', '✗']));
        }
        let mut running = tree_meta(&app, entry.session_id).clone();
        running.status = SessionStatus::Running;
        let mut restarted = running.clone();
        restarted.held = Some(cookie_agent_protocol::Open::Known(
            cookie_agent_protocol::HeldReason::Restarted {
                how: cookie_agent_protocol::RestartHow::Crash,
                background_calls: 0,
                subagents: 0,
            },
        ));
        for meta in [running, restarted] {
            let other = app.tree_row_text(entry, &meta);
            assert_eq!(
                UnicodeWidthStr::width(label.split_once("primary:").unwrap().0),
                UnicodeWidthStr::width(other.split_once("primary:").unwrap().0),
                "status changes must not move the agent name: {other:?}"
            );
        }
    }
    frame_rows(&mut app, 80, 30);
    // The six rows exceed the viewport cap, so the hit map covers exactly
    // the visible window and the tail stays reachable by scrolling.
    assert_eq!(
        app.hit_map.tree_rows.len(),
        statuses.len().min(crate::ui::MAX_AGENT_PANEL_ROWS)
    );
    assert!(
        app.hit_map
            .tree_rows
            .iter()
            .all(|hit| hit.rect.width == app.hit_map.tree.expect("tree rect").width)
    );
    app.run_command(SlashCommand::ShowAgentPanel).await;
    for width in [20, 80] {
        frame_rows(&mut app, width, 30);
        let hits = app
            .hit_map
            .tree_rows
            .iter()
            .map(|hit| (hit.session_id, hit.rect))
            .collect::<Vec<_>>();
        for status in [
            SessionStatus::Running,
            SessionStatus::Completed,
            SessionStatus::Failed,
            SessionStatus::Cancelled,
            SessionStatus::Interrupted,
        ] {
            let tree = app.tree.as_mut().unwrap();
            tree.session.status = status;
            for child in &mut tree.children {
                child.session.status = status;
            }
            frame_rows(&mut app, width, 30);
            assert_eq!(
                app.hit_map
                    .tree_rows
                    .iter()
                    .map(|hit| (hit.session_id, hit.rect))
                    .collect::<Vec<_>>(),
                hits
            );
        }
    }
}

#[tokio::test]
async fn run_lifecycle_events_patch_watched_and_background_panel_statuses_without_tree_rpc() {
    let (client, requests) = recording_client();
    let mut app = App::new(client).await.expect("test app");
    let watched = SessionId::new_v7();
    let background = SessionId::new_v7();
    app.selected = Some(watched);
    app.tree_root = Some(watched);
    app.sessions = vec![session_meta(watched), session_meta(background)];
    app.tree = Some(SessionTree {
        session: session_meta(watched),
        children: vec![SessionTree {
            session: session_meta(background),
            children: Vec::new(),
        }],
    });
    unfold(&mut app, [watched]);
    assert!(app.store.apply_event(session_created(watched, 1)));
    assert!(app.store.apply_event(session_created(background, 1)));
    requests.lock().expect("requests lock").clear();

    for session_id in [watched, background] {
        let run = run_id();
        app.handle_delivery(ClientDelivery::Live {
            message: Box::new(cookie_agent_protocol::EventSubscriptionMessage::Event {
                event: std::sync::Arc::new(run_started_with_suffix(
                    session_id,
                    2,
                    run,
                    vec![resolved_model(None)],
                )),
            }),
            generation: 0,
        })
        .await;
        assert_eq!(
            app.sessions
                .iter()
                .find(|meta| meta.session_id == session_id)
                .expect("session list meta")
                .status,
            SessionStatus::Running
        );
        let running_entry = app
            .tree_entries()
            .into_iter()
            .find(|entry| entry.session_id == session_id)
            .expect("tree meta");
        assert_eq!(tree_meta(&app, session_id).status, SessionStatus::Running);
        assert!(app.tree_row_label(&running_entry).contains("⏳ "));

        app.handle_delivery(ClientDelivery::Live {
            message: Box::new(cookie_agent_protocol::EventSubscriptionMessage::Event {
                event: std::sync::Arc::new(event(
                    session_id,
                    3,
                    run,
                    EventPayload::run_finished(cookie_agent_protocol::RunOutcome::completed(None)),
                )),
            }),
            generation: 0,
        })
        .await;
        assert_eq!(
            app.sessions
                .iter()
                .find(|meta| meta.session_id == session_id)
                .expect("session list meta")
                .status,
            SessionStatus::Completed
        );
        let completed_entry = app
            .tree_entries()
            .into_iter()
            .find(|entry| entry.session_id == session_id)
            .expect("tree meta");
        assert_eq!(tree_meta(&app, session_id).status, SessionStatus::Completed);
        let completed_label = app.tree_row_label(&completed_entry);
        assert!(!completed_label.contains(['✅', '⏳']));
        assert!(completed_label.contains("   primary:"));
    }

    let merged = app.merge_session_meta(session_meta(watched));
    assert_eq!(merged.last_event_seq, 3);
    assert_eq!(merged.status, SessionStatus::Completed);
    let mut stale_tree = SessionTree {
        session: session_meta(watched),
        children: vec![SessionTree {
            session: session_meta(background),
            children: Vec::new(),
        }],
    };
    app.patch_tree_titles(&mut stale_tree);
    assert_eq!(stale_tree.session.status, SessionStatus::Completed);
    assert_eq!(
        stale_tree.children[0].session.status,
        SessionStatus::Completed
    );

    tokio::task::yield_now().await;
    assert_eq!(recorded_method_count(&requests, "session.tree"), 0);
}

#[tokio::test]
async fn tree_panel_hides_empty_sessions_until_their_first_message_lands() {
    let mut app = test_app().await;
    let root = SessionId::new_v7();
    let worker = SessionId::new_v7();
    let ghost = SessionId::new_v7();
    let mut ghost_meta = session_meta(ghost);
    // Only `SessionCreated` in the log: no user message yet.
    ghost_meta.last_event_seq = 1;
    app.tree = Some(SessionTree {
        session: session_meta(root),
        children: vec![
            SessionTree {
                session: session_meta(worker),
                children: Vec::new(),
            },
            SessionTree {
                session: ghost_meta,
                children: Vec::new(),
            },
        ],
    });

    unfold(&mut app, [root]);
    // The ghost renders nowhere: flattened entries and click hit rows
    // skip it while content sessions keep their order.
    assert_eq!(
        session_rows(&app)
            .iter()
            .map(|entry| entry.session_id)
            .collect::<Vec<_>>(),
        vec![root, worker]
    );
    frame_rows(&mut app, 100, 30);
    assert_eq!(
        app.hit_map
            .tree_rows
            .iter()
            .filter(|hit| !hit.fold)
            .map(|hit| hit.session_id)
            .collect::<Vec<_>>(),
        vec![root, worker]
    );

    // Its first run event bumps the sequence and the row appears, first
    // since it runs.
    app.apply_status_patch(ghost, SessionStatus::Running, 2);
    assert_eq!(
        session_rows(&app)
            .iter()
            .map(|entry| entry.session_id)
            .collect::<Vec<_>>(),
        vec![root, ghost, worker]
    );

    // A root-only tree stays hidden, including when the root is a ghost.
    let mut solo = session_meta(root);
    solo.last_event_seq = 1;
    app.tree = Some(SessionTree {
        session: solo,
        children: Vec::new(),
    });
    assert!(app.tree_entries().is_empty());
    let rendered = frame_rows(&mut app, 100, 30).join("\n");
    assert!(!rendered.contains("Agents"));
    assert!(!rendered.contains("No sessions yet"));
}

#[tokio::test]
async fn tree_navigation_skips_hidden_sessions_and_heals_a_hidden_cursor() {
    let mut app = test_app().await;
    let root = SessionId::new_v7();
    // Visible siblings sort newest first. Fix their UUIDv7 timestamps so the
    // expected order doesn't depend on whether they are made in the same ms.
    let first: SessionId = "018f0000-0002-7000-8000-000000000001".parse().unwrap();
    let ghost = SessionId::new_v7();
    let last: SessionId = "018f0000-0001-7000-8000-000000000002".parse().unwrap();
    let mut ghost_meta = session_meta(ghost);
    ghost_meta.last_event_seq = 1;
    app.tree = Some(SessionTree {
        session: session_meta(root),
        children: vec![
            SessionTree {
                session: session_meta(first),
                children: Vec::new(),
            },
            SessionTree {
                session: ghost_meta,
                children: Vec::new(),
            },
            SessionTree {
                session: session_meta(last),
                children: Vec::new(),
            },
        ],
    });

    unfold(&mut app, [root]);
    // Navigation walks root → first → last and never lands on the ghost
    // or the fold line.
    app.tree_cursor = Some(root);
    app.move_tree_selection(false);
    assert_eq!(app.tree_cursor, Some(first));
    app.move_tree_selection(false);
    assert_eq!(app.tree_cursor, Some(last));
    app.move_tree_selection(false);
    assert_eq!(app.tree_cursor, Some(last));
    app.move_tree_selection(true);
    assert_eq!(app.tree_cursor, Some(first));

    // A cursor left pointing at a hidden session — the just-created
    // watched session before its first message — never navigates onto
    // the ghost and heals onto the first visible row at render.
    app.tree_cursor = Some(ghost);
    app.move_tree_selection(true);
    assert_eq!(app.tree_cursor, Some(root));
    app.tree_cursor = Some(ghost);
    frame_rows(&mut app, 100, 30);
    assert_eq!(app.tree_cursor, Some(root));
}

#[tokio::test]
async fn hidden_current_session_stays_fully_usable() {
    let mut app = test_app().await;
    let current = SessionId::new_v7();
    let mut meta = session_meta(current);
    meta.last_event_seq = 1;
    app.selected = Some(current);
    app.tree_root = Some(current);
    app.tree = Some(SessionTree {
        session: meta,
        children: Vec::new(),
    });
    app.tree_cursor = Some(current);
    app.draft = Some(RunSelection {
        agent: agent_id(),
        model: ModelSelection {
            model: model_key(),
            variant: None,
        },
        preset: None,
        acp_runtime: None,
    });

    let rendered = frame_rows(&mut app, 100, 30).join("\n");
    // The root-only panel stays hidden with no ghost row or hit region…
    assert!(app.tree_entries().is_empty());
    assert!(app.hit_map.tree_rows.is_empty());
    assert!(!rendered.contains("Agents"));
    assert!(!rendered.contains("No sessions yet"));
    // …while the composer and the Message title bar keep working.
    assert!(app.hit_map.input.is_some());
    assert!(!app.hit_map.title_segments.is_empty());
    assert_eq!(app.selected, Some(current));
}

#[test]
fn run_terminal_status_patches_match_engine_session_projection() {
    let session = SessionId::new_v7();
    let run = run_id();
    let cases = [
        (
            EventPayload::run_finished(cookie_agent_protocol::RunOutcome::completed(None)),
            SessionStatus::Completed,
        ),
        (
            EventPayload::run_finished(cookie_agent_protocol::RunOutcome::Failed {
                error: SafeErrorMessage::new("failed").expect("error"),
                model_error: None,
                resolved_model: None,
            }),
            SessionStatus::Failed,
        ),
        (
            EventPayload::run_finished(cookie_agent_protocol::RunOutcome::Cancelled {
                reason: None,
            }),
            SessionStatus::Cancelled,
        ),
        (
            EventPayload::run_finished(cookie_agent_protocol::RunOutcome::Interrupted {
                reason: None,
            }),
            SessionStatus::Interrupted,
        ),
    ];
    for (payload, expected) in cases {
        assert_eq!(
            status_change_from_event(&event(session, 2, run, payload)),
            Some((session, expected, 2))
        );
    }
    assert_eq!(
        status_change_from_event(&runless_event(
            session,
            3,
            EventPayload::DelegateChildTerminated {
                status: SessionStatus::Cancelled,
                reason: None,
            },
        )),
        Some((session, SessionStatus::Cancelled, 3))
    );
}

#[tokio::test]
async fn runless_delegate_terminal_event_patches_live_session_and_tree_status() {
    let (client, _requests) = recording_client();
    let mut app = App::new(client).await.expect("test app");
    let child = SessionId::new_v7();
    app.sessions = vec![session_meta(child)];
    app.tree_root = Some(child);
    app.tree = Some(SessionTree {
        session: session_meta(child),
        children: Vec::new(),
    });
    assert!(app.store.apply_event(session_created(child, 1)));

    app.handle_delivery(live_event(runless_event(
        child,
        2,
        EventPayload::DelegateChildTerminated {
            status: SessionStatus::Cancelled,
            reason: None,
        },
    )))
    .await;

    assert_eq!(app.sessions[0].status, SessionStatus::Cancelled);
    assert_eq!(
        app.tree.as_ref().expect("tree").session.status,
        SessionStatus::Cancelled
    );
}

#[tokio::test]
async fn watching_a_descendant_keeps_the_stable_root() {
    let mut app = test_app().await;
    let root = SessionId::new_v7();
    let child = SessionId::new_v7();
    app.tree_root = Some(root);
    app.selected = Some(root);
    app.tree = Some(SessionTree {
        session: session_meta(root),
        children: vec![SessionTree {
            session: session_meta(child),
            children: Vec::new(),
        }],
    });
    app.owned_sessions.insert(root);
    app.watch_session(child);
    assert_eq!(app.tree_root, Some(root));
    assert_eq!(app.selected, Some(child));
    assert!(app.tree.is_some());
    // Unanswered, the session takes input: what is sent meanwhile is safe.
    assert!(!app.read_only_sessions.contains_key(&child));
    assert!(app.composer_focused());
    let child_generation = app.ownership_classifications[&child];
    app.handle_rpc_update(RpcUpdate::SessionOwnershipClassified {
        session_id: child,
        generation: child_generation,
        outcome: SessionOwnershipOutcome::Foreign,
    });
    assert!(app.read_only_sessions.contains_key(&child));
    assert!(rendered_frame(&mut app, 100, 30).contains("Read-only snapshot"));
    // Watching a session outside the tree is the intentional reroot.
    let outside = SessionId::new_v7();
    app.watch_session(outside);
    assert_eq!(app.tree_root, Some(outside));
    assert!(app.tree.is_none());
    assert!(!app.read_only_sessions.contains_key(&outside));
    assert!(app.composer_focused());
    let outside_generation = app.ownership_classifications[&outside];
    app.handle_rpc_update(RpcUpdate::SessionOwnershipClassified {
        session_id: outside,
        generation: outside_generation,
        outcome: SessionOwnershipOutcome::Owned(Box::new(session_meta(outside))),
    });
    assert!(app.owned_sessions.contains(&outside));
    assert!(!app.read_only_sessions.contains_key(&outside));
    assert!(app.composer_focused());
}

#[test]
fn ownership_classification_uses_the_error_code_instead_of_message_text() {
    let owned = crate::ClientError::Rpc(cookie_agent_protocol::JsonRpcError {
        code: -32000,
        message: "unrelated wording".into(),
        data: Some(serde_json::json!({"code": "session_owned_elsewhere"})),
    });
    let same_message = crate::ClientError::Rpc(cookie_agent_protocol::JsonRpcError {
        code: -32000,
        message: "session is owned by another cookie process".into(),
        data: None,
    });

    assert!(session_owned_by_another_process(&owned));
    assert!(!session_owned_by_another_process(&same_message));
}

#[test]
fn store_contention_retry_policy_is_exactly_once() {
    let contention = crate::ClientError::Rpc(cookie_agent_protocol::JsonRpcError {
        code: -32000,
        message: "provider connect error".into(),
        data: Some(serde_json::json!({"code": "lock_contention"})),
    });
    let other = crate::ClientError::Rpc(cookie_agent_protocol::JsonRpcError {
        code: -32000,
        message: "provider connect error".into(),
        data: Some(serde_json::json!({"code": "provider_store_write_failed"})),
    });

    assert!(retry_store_contention_once(0, &contention));
    assert!(!retry_store_contention_once(1, &contention));
    assert!(!retry_store_contention_once(0, &other));
    assert_eq!(
        store_contention_message(&contention, "providers"),
        "Another cookie-agent process is writing the providers — try again."
    );
    assert_eq!(
        store_contention_message(&other, "providers"),
        other.to_string()
    );
}

#[tokio::test]
async fn tree_children_use_their_own_ownership_classification() {
    let mut app = test_app().await;
    let root = SessionId::new_v7();
    let child = SessionId::new_v7();
    let grandchild = SessionId::new_v7();
    app.tree_root = Some(root);
    app.selected = Some(root);
    app.selection_generation = 7;
    app.tree_refresh_in_flight = Some((7, 11));
    app.read_only_sessions
        .insert(root, crate::ui::app::ReadOnly::Foreign);
    app.handle_rpc_update(RpcUpdate::Tree {
        session_id: root,
        generation: 7,
        request_id: 11,
        tree: Box::new(SessionTree {
            session: session_meta(root),
            children: vec![SessionTree {
                session: session_meta(child),
                children: vec![SessionTree {
                    session: session_meta(grandchild),
                    children: Vec::new(),
                }],
            }],
        }),
    });

    assert!(!app.read_only_sessions.contains_key(&child));
    assert!(!app.read_only_sessions.contains_key(&grandchild));
    app.watch_session(child);
    let child_generation = app.ownership_classifications[&child];
    app.handle_rpc_update(RpcUpdate::SessionOwnershipClassified {
        session_id: child,
        generation: child_generation,
        outcome: SessionOwnershipOutcome::Foreign,
    });
    assert!(app.read_only_sessions.contains_key(&child));

    app.watch_session(grandchild);
    let grandchild_generation = app.ownership_classifications[&grandchild];
    app.handle_rpc_update(RpcUpdate::SessionOwnershipClassified {
        session_id: grandchild,
        generation: grandchild_generation,
        outcome: SessionOwnershipOutcome::Owned(Box::new(session_meta(grandchild))),
    });
    assert_eq!(app.selected, Some(grandchild));
    assert!(app.owned_sessions.contains(&grandchild));
    assert!(!app.read_only_sessions.contains_key(&grandchild));
    assert!(app.composer_focused());
    assert!(rendered_frame(&mut app, 100, 30).contains("Type a message · / for commands"));
}

#[tokio::test]
async fn a_settled_subagent_is_shown_without_a_resume_until_input_goes_to_it() {
    let mut app = test_app().await;
    let (client, recorded) = answering_client(|method, _| match method {
        "session.submit_input" => Ok(serde_json::json!({
            "outcome": "started",
            "run_id": run_id(),
        })),
        _ => Err(serde_json::json!({"code": -32000, "message": "not in this test"})),
    });
    app.client = client;
    let root = SessionId::new_v7();
    let child = SessionId::new_v7();
    let mut settled = delegated_meta(child, root, "worker");
    settled.status = SessionStatus::Completed;
    app.tree_root = Some(root);
    app.selected = Some(root);
    app.tree = Some(SessionTree {
        session: session_meta(root),
        children: vec![SessionTree {
            session: settled.clone(),
            children: Vec::new(),
        }],
    });
    app.owned_sessions.insert(root);
    app.watch_session(child);
    assert_eq!(app.selected, Some(child));
    assert!(app.subscriptions.contains(child));
    assert!(!app.ownership_classifications.contains_key(&child));
    assert!(app.composer_focused());

    // The daemon took the first input for it: it is owned here now.
    app.store.sessions.insert(
        child,
        SessionState {
            active_run: Some(run_id()),
            run_agent: Some(agent_id()),
            ..SessionState::default()
        },
    );
    app.submit_prompt("go on".into());
    updates_until(&mut app, |app| app.owned_sessions.contains(&child)).await;
    assert_eq!(recorded_method_count(&recorded, "session.resume"), 0);

    // Woken by its parent instead, it is live: it shares the root's
    // ownership.
    app.owned_sessions.remove(&child);
    let mut woken = settled;
    woken.status = SessionStatus::Running;
    let generation = app.selection_generation;
    app.tree_refresh_in_flight = Some((generation, 11));
    app.handle_rpc_update(RpcUpdate::Tree {
        session_id: root,
        generation,
        request_id: 11,
        tree: Box::new(SessionTree {
            session: session_meta(root),
            children: vec![SessionTree {
                session: woken,
                children: Vec::new(),
            }],
        }),
    });
    assert!(app.owned_sessions.contains(&child));
}

#[tokio::test]
async fn session_picker_selection_always_runs_per_session_classification() {
    let mut app = test_app().await;
    let session = SessionId::new_v7();
    app.sessions = vec![session_meta(session)];
    app.modal = Modal::Sessions;
    app.choose_picker_entry(0).await;
    // It shows at once; the classification answers behind it.
    assert_eq!(app.selected, Some(session));
    assert!(app.ownership_classifications.contains_key(&session));
    updates_until(&mut app, |app| {
        !app.ownership_classifications.contains_key(&session)
    })
    .await;

    assert_eq!(app.selected, Some(session));
    assert!(app.read_only_sessions.contains_key(&session));
    assert!(!app.owned_sessions.contains(&session));
    assert!(!app.ownership_classifications.contains_key(&session));
}

#[tokio::test]
async fn opening_a_session_over_a_new_session_draft_sends_the_prompt_to_it() {
    let (_directory, server) = crate::tests::in_process_server();
    let client = server.connect_in_process();
    client.handshake().await.expect("handshake");
    let mut app = App::new(client.clone()).await.expect("app");
    let _deliveries = app.take_deliveries();
    // A pending new-session draft, as plain `cookie` starts on or `/new`
    // leaves once its agent is chosen.
    app.run_command(SlashCommand::New).await;
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    let selection = app.new_session_draft.clone().expect("new-session draft");
    let existing = client
        .create_session(cookie_agent_protocol::SessionCreateParams::new(selection))
        .await
        .expect("existing session")
        .session
        .session_id;
    app.refresh_lists().await;
    assert_eq!(app.sessions.len(), 1);

    // Loading it from the picker shows its conversation and ends the draft…
    app.modal = Modal::Sessions;
    app.choose_picker_entry(0).await;
    assert_eq!(app.selected, Some(existing));
    assert!(app.new_session_draft.is_none());

    // …so the next prompt goes to it rather than to a new root.
    type_input(&mut app, "follow up").await;
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert_eq!(app.selected, Some(existing));
    app.refresh_lists().await;
    assert_eq!(
        app.sessions
            .iter()
            .map(|session| session.session_id)
            .collect::<Vec<_>>(),
        [existing]
    );
}

#[tokio::test]
async fn successful_new_after_delivery_handoff_uses_event_loop_receiver() {
    let (_directory, server) = crate::tests::in_process_server();
    let client = server.connect_in_process();
    client.handshake().await.expect("handshake");
    let mut app = App::new(client).await.expect("app");
    let mut deliveries = app.take_deliveries();

    app.run_command(SlashCommand::New).await;
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    // Agent selection only closes the picker. The first prompt performs
    // session.create, adopts the new root, and then submits run.start.
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    type_input(&mut app, "first message").await;
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    until_session_created(&mut app).await;

    let session_id = app.selected.expect("new session selected");
    assert!(app.owned_sessions.contains(&session_id));
    assert!(app.new_session_draft.is_none());
    assert!(!app.store.sessions.contains_key(&session_id));

    handle_detached_replay(&mut app, &mut deliveries, session_id).await;
    // Creation and its `global` and `local` attachments.
    assert_eq!(app.store.sessions[&session_id].last_seq, 3);
}

#[tokio::test]
async fn successful_sessions_picker_selection_after_delivery_handoff_uses_event_loop_receiver() {
    let (_directory, server) = crate::tests::in_process_server();
    let client = server.connect_in_process();
    client.handshake().await.expect("handshake");
    let mut app = App::new(client.clone()).await.expect("app");
    let mut deliveries = app.take_deliveries();
    let session = client
        .create_session(cookie_agent_protocol::SessionCreateParams::new(
            crate::tests::test_run_selection(),
        ))
        .await
        .expect("create session")
        .session;
    app.refresh_lists().await;

    app.run_command(SlashCommand::Sessions).await;
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await;

    assert_eq!(app.selected, Some(session.session_id));
    updates_until(&mut app, |app| {
        !app.ownership_classifications
            .contains_key(&session.session_id)
    })
    .await;
    assert!(app.owned_sessions.contains(&session.session_id));
    assert!(
        app.store
            .sessions
            .get(&session.session_id)
            .is_none_or(|state| state.last_seq == 0),
        "an auxiliary RPC may have installed a placeholder, not the replay projection"
    );

    handle_detached_replay(&mut app, &mut deliveries, session.session_id).await;
    // Creation and its `global` and `local` attachments.
    assert_eq!(app.store.sessions[&session.session_id].last_seq, 3);
}

#[tokio::test]
async fn adopted_session_upgrades_its_snapshot_subscription_once() {
    let mut app = test_app().await;
    let session = SessionId::new_v7();
    app.selected = Some(session);
    app.sessions = vec![session_meta(session)];
    app.read_only_sessions
        .insert(session, crate::ui::app::ReadOnly::Foreign);
    app.ownership_classifications.insert(session, 7);
    // Subscribed before ownership is known: the reply may be a snapshot.
    app.subscribe_session(session, SubscribeIntent::Follow);
    let snapshot = app.subscriptions.last_attempt();
    assert_eq!(app.subscription_state_for_test(session), "subscribing");
    app.handle_delivery(ClientDelivery::ReplayStart {
        session_id: session,
        generation: 0,
        final_seq: 1,
        rebuild: true,
        history: None,
    })
    .await;
    app.handle_delivery(ClientDelivery::ReplayEvent {
        session_id: session,
        generation: 0,
        final_seq: 1,
        event: Box::new(session_created(session, 1)),
    })
    .await;
    app.handle_rpc_update(RpcUpdate::SessionOwnershipClassified {
        session_id: session,
        generation: 7,
        outcome: SessionOwnershipOutcome::Owned(Box::new(session_meta(session))),
    });
    assert!(app.owned_sessions.contains(&session));
    // Adoption waits for the in-flight request instead of racing it.
    assert_eq!(app.subscriptions.last_attempt(), snapshot);
    app.subscribe_session(session, SubscribeIntent::Open);
    assert_eq!(app.subscriptions.last_attempt(), snapshot);

    // The snapshot finishes, and exactly one live subscription follows it.
    app.handle_rpc_update(RpcUpdate::SubscriptionFinished {
        session_id: session,
        attempt: snapshot,
        outcome: SubscriptionOutcome::Established,
    });
    let live = app.subscriptions.last_attempt();
    assert_eq!(live, snapshot + 1);
    assert_eq!(app.subscription_state_for_test(session), "subscribing");
    app.handle_delivery(ClientDelivery::ReplayEnd {
        session_id: session,
        generation: 0,
        final_seq: 1,
    })
    .await;
    assert_eq!(app.store.sessions[&session].last_seq, 1);
    assert_eq!(app.subscriptions.last_attempt(), live);

    // A recovery replay held the session: the owned request retries once it
    // ends, since that replay may have been served before ownership.
    app.handle_rpc_update(RpcUpdate::SubscriptionFinished {
        session_id: session,
        attempt: live,
        outcome: SubscriptionOutcome::ReplayInProgress,
    });
    let retry = app.subscriptions.last_attempt();
    assert_eq!(retry, live + 1, "the replay had already ended");
    app.handle_rpc_update(RpcUpdate::SubscriptionFinished {
        session_id: session,
        attempt: retry,
        outcome: SubscriptionOutcome::ReplayInProgress,
    });
    assert_eq!(app.subscription_state_for_test(session), "recovering");
    assert_eq!(app.subscriptions.last_attempt(), retry);
    app.handle_delivery(ClientDelivery::ReplayStart {
        session_id: session,
        generation: 1,
        final_seq: 1,
        rebuild: true,
        history: None,
    })
    .await;
    app.handle_delivery(ClientDelivery::ReplayEvent {
        session_id: session,
        generation: 1,
        final_seq: 1,
        event: Box::new(session_created(session, 1)),
    })
    .await;
    app.handle_delivery(ClientDelivery::ReplayEnd {
        session_id: session,
        generation: 1,
        final_seq: 1,
    })
    .await;
    let last = app.subscriptions.last_attempt();
    assert_eq!(last, retry + 1);
    // A stale completion is ignored.
    app.handle_rpc_update(RpcUpdate::SubscriptionFinished {
        session_id: session,
        attempt: retry,
        outcome: SubscriptionOutcome::Established,
    });
    assert_eq!(app.subscription_state_for_test(session), "subscribing");
    app.handle_rpc_update(RpcUpdate::SubscriptionFinished {
        session_id: session,
        attempt: last,
        outcome: SubscriptionOutcome::Established,
    });
    assert_eq!(app.subscription_state_for_test(session), "live");
    // Live now: reopening it, refreshing its tree, or adopting it again
    // subscribes nothing.
    app.subscribe_session(session, SubscribeIntent::Open);
    app.subscribe_session(session, SubscribeIntent::Follow);
    assert_eq!(app.subscriptions.last_attempt(), last);

    let live = runless_event(
        session,
        2,
        EventPayload::Diagnostic {
            source: cookie_agent_protocol::DiagnosticSource::plugin("ownership-test").unwrap(),
            kind: cookie_agent_protocol::PluginDiagnosticKind::HookBlocked.label(),
            message: "live after adoption".into(),
            count: None,
            detail: None,
        },
    );
    // The recovery rebuilt the projection as generation 1.
    let live_event = |event: cookie_agent_protocol::StoredEvent| ClientDelivery::Live {
        message: Box::new(cookie_agent_protocol::EventSubscriptionMessage::Event {
            event: std::sync::Arc::new(event),
        }),
        generation: 1,
    };
    app.handle_delivery(live_event(live.clone())).await;
    assert_eq!(app.store.sessions[&session].last_seq, 2);
    let transcript_len = app.store.sessions[&session].transcript.len();
    app.handle_delivery(live_event(live)).await;
    assert_eq!(app.store.sessions[&session].last_seq, 2);
    assert_eq!(
        app.store.sessions[&session].transcript.len(),
        transcript_len
    );
}

#[tokio::test]
async fn clicking_child_then_root_preserves_multilevel_tree_depth_and_hit_regions() {
    for width in [16, 40] {
        let mut app = test_app().await;
        let root = SessionId::new_v7();
        let child = SessionId::new_v7();
        let grandchild = SessionId::new_v7();
        app.tree_root = Some(root);
        app.selected = Some(root);
        app.tree_cursor = Some(root);
        // Both wait for the user, so they show with the running ones
        // and no fold line comes between the rows.
        let waiting = |session_id, title| cookie_agent_protocol::SessionMeta {
            needs_you: vec![cookie_agent_protocol::NeedsYou::Approval],
            ..titled_meta(session_id, title, 1)
        };
        app.tree = Some(SessionTree {
            session: titled_meta(root, "root", 1),
            children: vec![SessionTree {
                session: waiting(child, "child"),
                children: vec![SessionTree {
                    session: waiting(grandchild, "grandchild"),
                    children: Vec::new(),
                }],
            }],
        });

        let expected = vec![(root, 0), (child, 1), (grandchild, 2)];
        let depths = |app: &App| {
            app.tree_entries()
                .into_iter()
                .map(|entry| (entry.session_id, entry.depth))
                .collect::<Vec<_>>()
        };
        let root_selected = rendered_agent_rows(&mut app, width);
        assert_eq!(depths(&app), expected, "width {width}");
        let child_hit = app
            .hit_map
            .tree_rows
            .iter()
            .find(|hit| hit.session_id == child)
            .copied()
            .expect("child row hit");
        let child_expand = child_hit.expand_rect.expect("child expand hit");

        app.handle_click(
            child_hit.rect.x + child_hit.rect.width - 1,
            child_hit.rect.y,
        )
        .await;
        let child_selected = rendered_agent_rows(&mut app, width);
        assert_eq!(app.selected, Some(child));
        assert_eq!(app.tree_root, Some(root));
        assert_eq!(depths(&app), expected, "width {width}");
        let selected_child_expand = app
            .hit_map
            .tree_rows
            .iter()
            .find(|hit| hit.session_id == child)
            .and_then(|hit| hit.expand_rect)
            .expect("selected child expand hit");
        assert_eq!(selected_child_expand, child_expand, "width {width}");

        app.apply_title_patch(
            grandchild,
            Some(SessionTitle::new("updated").expect("title")),
            2,
        );
        let root_hit = app
            .hit_map
            .tree_rows
            .iter()
            .find(|hit| hit.session_id == root)
            .copied()
            .expect("root row hit");
        app.handle_click(root_hit.rect.x + root_hit.rect.width - 1, root_hit.rect.y)
            .await;
        let root_selected_again = rendered_agent_rows(&mut app, width);

        assert_eq!(app.selected, Some(root));
        assert_eq!(app.tree_root, Some(root));
        assert_eq!(depths(&app), expected, "width {width}");
        // No cursor or watch glyphs: only the expand marker and the depth
        // indent precede the status column, whatever is selected.
        for rows in [&root_selected, &child_selected, &root_selected_again] {
            assert!(rows[0].starts_with("   p"), "width {width}: {rows:?}");
            assert!(rows[1].starts_with("-    p"), "width {width}: {rows:?}");
            assert!(rows[2].starts_with("       p"), "width {width}: {rows:?}");
            // Agent text keeps depth 0/1/2 in the actual rendered buffer.
            assert_eq!(text_column(&rows[0], "p"), 3);
            assert_eq!(text_column(&rows[1], "p"), 5);
            assert_eq!(text_column(&rows[2], "p"), 7);
        }
    }
}

fn meta_with_status(
    session_id: SessionId,
    status: SessionStatus,
) -> cookie_agent_protocol::SessionMeta {
    cookie_agent_protocol::SessionMeta {
        status,
        ..session_meta(session_id)
    }
}

async fn subscribed_sessions(
    recorded: &std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    expected: usize,
) -> std::collections::BTreeSet<String> {
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while recorded_method_count(recorded, "event.subscribe") < expected {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("subscriptions sent");
    recorded
        .lock()
        .expect("recorded")
        .iter()
        .filter(|value| value["method"] == "event.subscribe")
        .map(|value| value["params"]["session"].as_str().expect("id").to_owned())
        .collect()
}

#[tokio::test]
async fn attaching_a_tree_replays_only_its_live_nodes() {
    let mut app = test_app().await;
    let (client, recorded, _incoming) = live_recording_client();
    app.client = client;
    let root = SessionId::new_v7();
    let running = SessionId::new_v7();
    let finished = SessionId::new_v7();
    let waiting = SessionId::new_v7();
    let mut waiting_meta = meta_with_status(waiting, SessionStatus::Completed);
    waiting_meta.waiting_on = vec![cookie_agent_protocol::WaitingOn::BackgroundCall];
    let woken_grandchild = SessionId::new_v7();
    app.tree_root = Some(root);
    app.selected = Some(root);
    app.selection_generation = 7;
    app.tree_refresh_in_flight = Some((7, 11));
    app.handle_rpc_update(RpcUpdate::Tree {
        session_id: root,
        generation: 7,
        request_id: 11,
        tree: Box::new(SessionTree {
            session: meta_with_status(root, SessionStatus::Idle),
            children: vec![
                SessionTree {
                    session: meta_with_status(running, SessionStatus::Running),
                    children: Vec::new(),
                },
                SessionTree {
                    session: waiting_meta,
                    children: Vec::new(),
                },
                SessionTree {
                    session: meta_with_status(finished, SessionStatus::Completed),
                    children: vec![SessionTree {
                        session: meta_with_status(woken_grandchild, SessionStatus::Running),
                        children: Vec::new(),
                    }],
                },
            ],
        }),
    });

    let expected = [root, running, waiting, woken_grandchild]
        .map(|id| id.to_string())
        .into_iter()
        .collect();
    assert_eq!(subscribed_sessions(&recorded, 4).await, expected);
    assert_eq!(app.subscription_state_for_test(finished), "idle");

    // Opening the finished child is what replays it: at once, as a
    // snapshot, while its ownership is still being classified.
    app.watch_session(finished);
    assert_eq!(app.subscription_state_for_test(finished), "subscribing");
    assert!(
        subscribed_sessions(&recorded, 5)
            .await
            .contains(&finished.to_string())
    );
    // Ownership arriving mid-replay sends nothing more yet: the snapshot
    // becomes live once it finishes.
    let generation = app.ownership_classifications[&finished];
    app.handle_rpc_update(RpcUpdate::SessionOwnershipClassified {
        session_id: finished,
        generation,
        outcome: SessionOwnershipOutcome::Owned(Box::new(meta_with_status(
            finished,
            SessionStatus::Completed,
        ))),
    });
    // Watching it, the root and it again replays nothing more.
    app.watch_session(root);
    app.watch_session(finished);
    app.watch_session(running);
    tokio::task::yield_now().await;
    assert_eq!(recorded_method_count(&recorded, "event.subscribe"), 5);
}

#[tokio::test]
async fn a_parent_delegation_lifecycle_event_refreshes_the_tree() {
    let mut app = test_app().await;
    let (client, recorded, _incoming) = live_recording_client();
    app.client = client;
    let root = SessionId::new_v7();
    app.tree_root = Some(root);
    app.selected = Some(root);
    let before = recorded_method_count(&recorded, "session.tree");
    app.handle_delivery(ClientDelivery::Live {
        message: Box::new(cookie_agent_protocol::EventSubscriptionMessage::Event {
            event: std::sync::Arc::new(cookie_agent_protocol::StoredEvent {
                engine_version: None,
                origin: None,
                session_id: root,
                run_id: None,
                seq: 3,
                timestamp: jiff::Timestamp::now(),
                payload: EventPayload::delegation_progressed(
                    cookie_agent_protocol::InvocationId::new_v7(),
                    cookie_agent_protocol::DelegationStage::RunStarted {
                        child_run_id: cookie_agent_protocol::RunId::new_v7(),
                    },
                ),
            }),
        }),
        generation: 0,
    })
    .await;
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while recorded_method_count(&recorded, "session.tree") == before {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("a woken child's parent event re-reads the tree");
}

#[tokio::test]
async fn daemon_wide_session_changes_update_the_picker_and_permission_mode() {
    use cookie_agent_protocol::{PermissionMode, SessionsChangedNotification as Change};

    let mut app = test_app().await;
    let viewed = SessionId::new_v7();
    app.sessions = vec![session_meta(viewed)];
    app.selected = Some(viewed);

    // Another client's new root shows up in the picker without a refetch.
    let created = SessionId::new_v7();
    app.apply_sessions_change(Change::Upserted {
        session: Box::new(session_meta(created)),
    })
    .await;
    assert!(
        app.picker_sessions()
            .any(|session| session.session_id == created)
    );

    // A status change replaces the cached entry instead of adding one.
    let mut running = session_meta(created);
    running.status = cookie_agent_protocol::SessionStatus::Running;
    running.last_event_seq += 1;
    app.apply_sessions_change(Change::Upserted {
        session: Box::new(running),
    })
    .await;
    assert_eq!(
        app.sessions
            .iter()
            .filter(|session| session.session_id == created)
            .map(|session| session.status)
            .collect::<Vec<_>>(),
        [cookie_agent_protocol::SessionStatus::Running]
    );

    // Another client switching the viewed tree to yolo is shown, with who.
    app.apply_sessions_change(Change::PermissionModeChanged {
        root_session_id: viewed,
        mode: PermissionMode::Yolo,
        changed_by: cookie_agent_protocol::EventOrigin::new("client:tui-other").unwrap(),
    })
    .await;
    assert_eq!(
        app.permission_modes.get(&viewed),
        Some(&PermissionMode::Yolo)
    );
    assert!(
        app.status.contains("changed by another client"),
        "{}",
        app.status
    );
}

#[tokio::test]
async fn trees_beyond_the_recent_few_release_settled_subscriptions_but_keep_running_ones() {
    let (startup_client, _startup) = recording_client();
    let mut app = App::new(startup_client).await.expect("test app");
    let (client, recorded, _incoming) = live_recording_client();
    app.client = client;
    let (settled, running) = (SessionId::new_v7(), SessionId::new_v7());
    app.store.sessions.insert(settled, SessionState::default());
    app.store.sessions.insert(
        running,
        SessionState {
            active_run: Some(run_id()),
            ..SessionState::default()
        },
    );
    for session in [settled, running] {
        app.reroot_tree(session);
        app.subscribe_session(session, SubscribeIntent::Follow);
    }
    // Recently viewed trees stay subscribed for instant switching back.
    for _ in 0..6 {
        app.reroot_tree(SessionId::new_v7());
    }
    assert_eq!(recorded_method_count(&recorded, "event.unsubscribe"), 0);
    // Two more push both out of the recent set: only the settled one goes.
    for _ in 0..2 {
        app.reroot_tree(SessionId::new_v7());
    }
    wait_for_recorded_request(&recorded, "event.unsubscribe", 1).await;
    assert_eq!(
        last_request_params(&recorded, "event.unsubscribe")["session"],
        serde_json::json!(settled)
    );
    assert_eq!(recorded_method_count(&recorded, "event.unsubscribe"), 1);
}

#[tokio::test]
async fn a_subagent_of_the_viewed_tree_is_released_when_its_run_ends_unless_it_shows_a_warning() {
    let (startup_client, _startup) = recording_client();
    let mut app = App::new(startup_client).await.expect("test app");
    let (client, recorded, _incoming) = live_recording_client();
    app.client = client;
    let root = SessionId::new_v7();
    let (quiet, warned, opened) = (
        SessionId::new_v7(),
        SessionId::new_v7(),
        SessionId::new_v7(),
    );
    app.reroot_tree(root);
    app.tree = Some(SessionTree {
        session: session_meta(root),
        children: [quiet, warned, opened]
            .map(|child| SessionTree {
                session: delegated_meta(child, root, "helper"),
                children: Vec::new(),
            })
            .into(),
    });
    let mut runs = Vec::new();
    for child in [quiet, warned, opened] {
        let run = run_id();
        let mut state = SessionState {
            active_run: Some(run),
            ..SessionState::default()
        };
        if child == warned {
            state.transcript.push(TranscriptItem::Event {
                id: 1,
                version: 0,
                level: crate::state::EventLevel::Warning,
                text: "provider hiccup".into(),
                repeat: 1,
            });
        }
        app.store.sessions.insert(child, state);
        app.subscribe_session(child, SubscribeIntent::Follow);
        runs.push((child, run));
    }
    app.selected = Some(opened);
    for (child, run) in runs {
        let finished = event(
            child,
            1,
            run,
            EventPayload::run_finished(cookie_agent_protocol::RunOutcome::completed(None)),
        );
        app.handle_delivery(ClientDelivery::Live {
            message: Box::new(cookie_agent_protocol::EventSubscriptionMessage::Event {
                event: std::sync::Arc::new(finished),
            }),
            generation: 0,
        })
        .await;
    }
    // Only the subagent nothing shows goes: the viewed one stays, and so
    // does the one whose warning the root's transcript splices in.
    wait_for_recorded_request(&recorded, "event.unsubscribe", 1).await;
    assert_eq!(
        last_request_params(&recorded, "event.unsubscribe")["session"],
        serde_json::json!(quiet)
    );
    assert_eq!(recorded_method_count(&recorded, "event.unsubscribe"), 1);
    assert!(!app.store.sessions.contains_key(&quiet));
    assert!(app.store.sessions.contains_key(&warned));
    assert!(app.store.sessions.contains_key(&opened));
}

/// A daemon error shows its message and hint in the status line; its
/// technical detail waits, collapsed, in an error row of the viewed session.
#[tokio::test]
async fn a_daemon_error_shows_message_and_hint_and_keeps_its_detail_collapsed() {
    let mut app = test_app().await;
    let session = SessionId::new_v7();
    app.selected = Some(session);
    app.store.sessions.entry(session).or_default();
    let error = crate::ClientError::Rpc(
        cookie_agent_protocol::errors::ENGINE_FAILED
            .error()
            .detail("disk full at /data/sessions")
            .build(),
    );
    app.handle_rpc_update(RpcUpdate::failure(&error));
    assert_eq!(
        app.status,
        "The daemon could not complete the request. See the details for the cause."
    );
    let rows = app.store.sessions[&session]
        .transcript
        .iter()
        .filter_map(|item| match item {
            TranscriptItem::Event {
                level: crate::state::EventLevel::Error,
                text,
                ..
            } => Some(text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [format!(
            "{}\ndetails: disk full at /data/sessions",
            app.status
        )]
    );

    // An error without detail adds no row.
    let plain = crate::ClientError::Rpc(
        cookie_agent_protocol::errors::NO_RUNNABLE_MODEL
            .error()
            .build(),
    );
    app.handle_rpc_update(RpcUpdate::failure(&plain));
    assert!(
        app.status.starts_with("No model is ready to run."),
        "{}",
        app.status
    );
    assert_eq!(
        app.store.sessions[&session]
            .transcript
            .iter()
            .filter(|item| matches!(
                item,
                TranscriptItem::Event {
                    level: crate::state::EventLevel::Error,
                    ..
                }
            ))
            .count(),
        1
    );
}

#[tokio::test]
async fn only_a_delivery_that_changes_what_is_drawn_asks_for_a_frame() {
    use cookie_agent_protocol::SessionsChangedNotification as Change;

    let mut app = test_app().await;
    app.cwd = Some("/workspace".into());
    let viewed = SessionId::new_v7();
    app.sessions = vec![session_meta(viewed)];
    app.selected = Some(viewed);
    // A root of another directory, which this view does not list.
    let mut elsewhere = session_meta(SessionId::new_v7());
    elsewhere.cwd_identity = cookie_agent_protocol::CwdIdentity::new("/elsewhere").expect("cwd");
    assert!(
        !app.handle_delivery(ClientDelivery::SessionsChanged(Box::new(
            Change::Upserted {
                session: Box::new(elsewhere),
            }
        )))
        .await
    );
    // The listed session's change shows in the picker.
    let mut running = session_meta(viewed);
    running.status = cookie_agent_protocol::SessionStatus::Running;
    running.last_event_seq += 1;
    assert!(
        app.handle_delivery(ClientDelivery::SessionsChanged(Box::new(
            Change::Upserted {
                session: Box::new(running),
            }
        )))
        .await
    );
    // A change notice with no panel open only starts a read.
    assert!(
        !app.handle_delivery(ClientDelivery::CronsChanged(
            cookie_agent_protocol::CronsChangedNotification {},
        ))
        .await
    );
    app.modal = Modal::Cron;
    assert!(
        app.handle_delivery(ClientDelivery::CronsChanged(
            cookie_agent_protocol::CronsChangedNotification {},
        ))
        .await
    );
}

/// The tree's metadata of `session_id`.
fn tree_meta(app: &App, session_id: SessionId) -> &cookie_agent_protocol::SessionMeta {
    app.tree_meta(session_id).expect("in the tree")
}

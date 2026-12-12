use crate::ui::transcript::*;

use std::sync::{Arc, Mutex};

use cookie_agent_protocol::SessionId;
use serde_json::Value;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::state::AssistantChild;

use crate::ui::app::*;

use super::support::*;

#[tokio::test]
async fn user_message_click_opens_the_menu_only_on_user_rows() {
    let (mut app, session, _) = app_with_user_messages().await;
    // A thinking block gives an assistant-owned row with a real click
    // action of its own; it must never open the message menu.
    app.store
        .sessions
        .get_mut(&session)
        .expect("session")
        .transcript
        .push(crate::state::TranscriptItem::Assistant {
            id: 9,
            version: 0,
            attribution: attribution(None),
            committed_turn_seq: Some(1),
            child_times: Vec::new(),
            children: vec![AssistantChild::Thinking {
                id: 1,
                version: 0,
                text: "thought".into(),
            }],
        });
    rendered_frame(&mut app, 80, 24);
    let hit = user_hit(&app, 1);
    app.handle_click(hit.rect.x + 2, hit.rect.y).await;
    assert_eq!(app.modal, Modal::UserMessage);
    let menu = app.user_menu.as_ref().expect("menu state");
    assert_eq!(
        menu.target,
        CutPoint::UserMessage {
            seq: 1,
            text: "first question".into()
        }
    );
    // The menu does not open from assistant/tool rows; they keep their
    // expand/collapse toggle. (The menu closes first so its overlay
    // does not swallow the click.)
    app.modal = Modal::None;
    app.user_menu = None;
    let block = app.hit_map.blocks.first().copied().expect("block hit");
    app.handle_click(block.rect.x, block.rect.y).await;
    assert_eq!(app.modal, Modal::None);
    assert!(app.user_menu.is_none());
    assert!(
        app.expanded_blocks
            .get(&session)
            .is_some_and(|set| set.contains(&block.id)),
        "the block kept its toggle"
    );
}

#[tokio::test]
async fn menu_copy_captures_the_message_text() {
    let (mut app, _, copied) = app_with_user_messages().await;
    rendered_frame(&mut app, 80, 24);
    let hit = user_hit(&app, 2);
    app.handle_click(hit.rect.x + 2, hit.rect.y).await;
    assert_eq!(app.modal, Modal::UserMessage);
    // Copy is the first row: Enter activates the keyboard selection.
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert_eq!(app.modal, Modal::None);
    assert_eq!(
        copied.lock().expect("capture").as_slice(),
        ["second question"]
    );
}

#[tokio::test]
async fn menu_revert_is_confirm_guarded_and_targets_seq_minus_one() {
    let (mut app, session, _) = app_with_user_messages().await;
    let (client, recorded, _incoming) = live_recording_client();
    app.client = client;
    rendered_frame(&mut app, 80, 24);
    let hit = user_hit(&app, 2);
    app.handle_click(hit.rect.x + 2, hit.rect.y).await;
    // Choosing revert opens the confirm guard; Esc backs out to the
    // menu without any RPC.
    app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE))
        .await;
    assert_eq!(app.modal, Modal::RevertConfirm);
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
        .await;
    assert_eq!(app.modal, Modal::UserMessage);
    assert_eq!(recorded_method_count(&recorded, "session.revert"), 0);
    // Confirming dispatches with through_seq = seq - 1: the message
    // itself leaves the visible branch.
    app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE))
        .await;
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert_eq!(app.modal, Modal::None);
    let id = wait_for_recorded_request(&recorded, "session.revert", 1).await;
    let request = recorded
        .lock()
        .expect("recorded")
        .iter()
        .find(|value| value["id"].as_i64() == Some(id))
        .cloned()
        .expect("revert request");
    assert_eq!(
        request["params"]["session"].as_str(),
        Some(session.to_string().as_str())
    );
    assert_eq!(request["params"]["through_seq"].as_u64(), Some(1));
}

#[tokio::test]
async fn revert_confirm_fits_a_standard_terminal_and_its_buttons_click() {
    let (mut app, _, _) = app_with_user_messages().await;
    let (client, recorded, _incoming) = live_recording_client();
    app.client = client;
    rendered_frame(&mut app, 80, 24);
    let hit = user_hit(&app, 2);
    app.handle_click(hit.rect.x + 2, hit.rect.y).await;
    let revert = KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE);
    app.handle_key(revert).await;
    // The panel sizes to its content: both buttons and their hotkeys fit
    // 80x24.
    let frame = rendered_frame(&mut app, 80, 24);
    for text in ["Confirm", "enter/y", "Cancel", "esc/n"] {
        assert!(frame.contains(text), "{text} rendered");
    }
    let button = |app: &App, which: ConfirmButton| {
        app.hit_map
            .confirm_buttons
            .iter()
            .find(|(_, button)| *button == which)
            .map(|(rect, _)| *rect)
            .expect("button rendered")
    };
    // Cancel backs out to the menu without any RPC.
    let cancel = button(&app, ConfirmButton::Cancel);
    app.handle_click(cancel.x + 1, cancel.y + 1).await;
    assert_eq!(app.modal, Modal::UserMessage);
    assert_eq!(recorded_method_count(&recorded, "session.revert"), 0);
    // Confirm dispatches the revert.
    app.handle_key(revert).await;
    rendered_frame(&mut app, 80, 24);
    let confirm = button(&app, ConfirmButton::Confirm);
    app.handle_click(confirm.x + 1, confirm.y + 1).await;
    assert_eq!(app.modal, Modal::None);
    wait_for_recorded_request(&recorded, "session.revert", 1).await;
}

#[tokio::test]
async fn menu_fork_leaves_the_message_out_and_edits_it_in_the_fork() {
    let (mut app, session, _) = app_with_user_messages().await;
    let (client, recorded, _incoming) = live_recording_client();
    app.client = client;
    rendered_frame(&mut app, 80, 24);
    let hit = user_hit(&app, 2);
    app.handle_click(hit.rect.x + 2, hit.rect.y).await;
    app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE))
        .await;
    assert_eq!(app.modal, Modal::ForkConfirm);
    app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE))
        .await;
    assert_eq!(app.modal, Modal::None);
    let id = wait_for_recorded_request(&recorded, "session.fork", 1).await;
    let request = recorded
        .lock()
        .expect("recorded")
        .iter()
        .find(|value| value["id"].as_i64() == Some(id))
        .cloned()
        .expect("fork request");
    assert_eq!(
        request["params"]["session"].as_str(),
        Some(session.to_string().as_str())
    );
    // The fork cuts where a revert there would: through_seq = seq - 1.
    assert_eq!(request["params"]["through_seq"].as_u64(), Some(1));
    // The committed fork switches the viewed session, with the message to
    // edit in its composer.
    let forked = SessionId::new_v7();
    app.handle_rpc_update(RpcUpdate::Forked {
        forked,
        text: Some("second question".into()),
    });
    assert_eq!(app.selected, Some(forked));
    assert_eq!(app.input.as_str(), "second question");
}

/// The `through_seq` of the `method` request `app` sent last.
async fn sent_through_seq(recorded: &Arc<Mutex<Vec<Value>>>, method: &str, count: usize) -> u64 {
    let id = wait_for_recorded_request(recorded, method, count).await;
    recorded
        .lock()
        .expect("recorded")
        .iter()
        .find(|value| value["id"].as_i64() == Some(id))
        .and_then(|value| value["params"]["through_seq"].as_u64())
        .expect("through_seq")
}

#[tokio::test]
async fn a_reply_footer_reverts_and_forks_at_the_end_of_the_reply() {
    let (mut app, _) = app_with_finished_replies().await;
    let (client, recorded, _incoming) = live_recording_client();
    app.client = client;
    rendered_frame(&mut app, 80, 40);
    // The first reply ends before the compaction that follows its run.
    let footer = reply_end_hit(&app, 0);
    app.handle_click(footer.rect.x + 4, footer.rect.y).await;
    assert_eq!(app.modal, Modal::UserMessage);
    assert_eq!(
        app.user_menu.as_ref().expect("menu").target,
        CutPoint::ReplyEnd {
            through_seq: 5,
            at_tip: false
        }
    );
    app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE))
        .await;
    assert_eq!(app.modal, Modal::RevertConfirm);
    app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE))
        .await;
    assert_eq!(sent_through_seq(&recorded, "session.revert", 1).await, 5);

    rendered_frame(&mut app, 80, 40);
    let footer = reply_end_hit(&app, 0);
    app.handle_click(footer.rect.x + 4, footer.rect.y).await;
    app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE))
        .await;
    app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE))
        .await;
    assert_eq!(sent_through_seq(&recorded, "session.fork", 1).await, 5);
}

#[tokio::test]
async fn the_last_reply_forks_the_whole_session_and_has_nothing_to_revert() {
    let (mut app, _) = app_with_finished_replies().await;
    let (client, recorded, _incoming) = live_recording_client();
    app.client = client;
    rendered_frame(&mut app, 80, 40);
    let footer = reply_end_hit(&app, 1);
    app.handle_click(footer.rect.x + 4, footer.rect.y).await;
    let actions = app
        .user_menu_actions()
        .into_iter()
        .map(|(action, _)| action)
        .collect::<Vec<_>>();
    assert_eq!(actions, [MenuAction::Copy, MenuAction::Fork]);
    app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE))
        .await;
    assert_eq!(app.modal, Modal::UserMessage, "no revert to confirm");
    app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE))
        .await;
    app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE))
        .await;
    assert_eq!(sent_through_seq(&recorded, "session.fork", 1).await, 11);
    assert_eq!(recorded_method_count(&recorded, "session.revert"), 0);
}

#[tokio::test]
async fn a_reply_menu_copies_the_reply_markdown() {
    let (mut app, _) = app_with_finished_replies().await;
    let copied = Arc::new(Mutex::new(Vec::new()));
    app.clipboard_sink = ClipboardSink::Capture(copied.clone());
    rendered_frame(&mut app, 80, 40);
    let footer = reply_end_hit(&app, 0);
    app.handle_click(footer.rect.x + 4, footer.rect.y).await;
    app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE))
        .await;
    assert_eq!(app.modal, Modal::None);
    assert!(app.user_menu.is_none());
    assert_eq!(copied.lock().expect("capture").as_slice(), ["first answer"]);
}

#[tokio::test]
async fn a_compaction_reverts_to_before_it_behind_its_guard() {
    let (mut app, _) = app_with_finished_replies().await;
    let (client, recorded, _incoming) = live_recording_client();
    app.client = client;
    rendered_frame(&mut app, 80, 40);
    let button = app
        .hit_map
        .blocks
        .iter()
        .find(|hit| matches!(hit.id, BlockId::Compaction(_)))
        .and_then(|hit| hit.action_rect)
        .expect("revert button");
    app.handle_click(button.x, button.y).await;
    assert_eq!(app.modal, Modal::RevertConfirm);
    // Cancel closes: the button has no menu to go back to.
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
        .await;
    assert_eq!(app.modal, Modal::None);
    assert!(app.user_menu.is_none());
    rendered_frame(&mut app, 80, 40);
    app.handle_click(button.x, button.y).await;
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert_eq!(sent_through_seq(&recorded, "session.revert", 1).await, 5);
}

#[tokio::test]
async fn a_reverted_reply_leaves_the_composer_alone() {
    let (mut app, session, _) = app_with_user_messages().await;
    app.handle_rpc_update(RpcUpdate::Reverted {
        session_id: session,
        text: None,
    });
    assert_eq!(app.input.as_str(), "");
}

#[tokio::test]
async fn reverted_update_restores_the_message_text_into_the_composer() {
    let (mut app, session, _) = app_with_user_messages().await;
    app.handle_rpc_update(RpcUpdate::Reverted {
        session_id: session,
        text: Some("second question".into()),
    });
    assert_eq!(app.input.as_str(), "second question");
    assert!(app.composer_focused());
}

#[test]
fn user_message_hit_rects_clip_and_shift_like_block_hits() {
    let region = UserRegion {
        seq: 7,
        start_line: 10,
        end_line: 20,
    };
    let viewport = Rect::new(0, 0, 40, 5);
    let lines = (0..20)
        .map(|index| Line::from(vec![Span::raw("│ "), Span::raw(format!("row {index}"))]))
        .collect::<Vec<_>>();
    let hit = user_message_hit(region, |index| lines.get(index), viewport, 8).expect("hit");
    assert_eq!(hit.rect.y, 2);
    assert_eq!(hit.rect.height, 3);
    assert_eq!(hit.seq, 7);
    // The hover covers the same rows past the `│ ` gutter.
    assert_eq!(hit.hover_rect, Rect::new(2, 2, 38, 3));
    assert!(user_message_hit(region, |index| lines.get(index), viewport, 25).is_none());
}

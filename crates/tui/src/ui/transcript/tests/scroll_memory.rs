//! A session's scroll position across switches, the `↓ new output` marker,
//! and Ctrl+End back to the tail.

use cookie_agent_protocol::{AttemptId, SessionId};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};

use super::support::*;
use crate::ui::app::App;

async fn two_tall_sessions() -> (App, SessionId, SessionId) {
    let mut app = test_app().await;
    let first = SessionId::new_v7();
    let second = SessionId::new_v7();
    for session in [first, second] {
        app.store
            .sessions
            .insert(session, tall_transcript_state(300));
    }
    app.selected = Some(first);
    app.tree_root = Some(first);
    rendered_frame(&mut app, 80, 50);
    (app, first, second)
}

#[tokio::test]
async fn a_session_comes_back_scrolled_where_the_user_left_it() {
    let (mut app, first, second) = two_tall_sessions().await;
    app.conversation_scroll.scroll_to(100);
    let before = conversation_rows(&mut app, 80, 50);
    assert!(!app.conversation_scroll.following);

    app.set_selected_session(second);
    conversation_rows(&mut app, 80, 50);
    // The other session starts at its tail, as before.
    assert!(app.conversation_scroll.following);

    app.set_selected_session(first);
    assert_eq!(conversation_rows(&mut app, 80, 50), before);
    assert!(!app.conversation_scroll.following);

    // Left at its tail, a session comes back at its tail.
    app.set_selected_session(second);
    conversation_rows(&mut app, 80, 50);
    app.set_selected_session(first);
    conversation_rows(&mut app, 80, 50);
    app.conversation_scroll.bottom();
    conversation_rows(&mut app, 80, 50);
    app.set_selected_session(second);
    conversation_rows(&mut app, 80, 50);
    app.set_selected_session(first);
    conversation_rows(&mut app, 80, 50);
    assert!(app.conversation_scroll.following);
}

async fn streaming_app() -> (App, SessionId, cookie_agent_protocol::RunId, AttemptId) {
    let mut app = test_app().await;
    let session = SessionId::new_v7();
    let run = run_id();
    let attempt = AttemptId::new_v7();
    app.selected = Some(session);
    app.tree_root = Some(session);
    for event in [
        session_created(session, 1),
        attempt_started(session, 2, run, attempt, None),
        text_delta(session, 3, run, attempt, &"agent progress\n\n".repeat(40)),
    ] {
        app.store.apply_event(event);
    }
    (app, session, run, attempt)
}

#[tokio::test]
async fn output_below_a_scrolled_up_view_shows_a_marker_that_follows_the_tail() {
    let (mut app, session, run, attempt) = streaming_app().await;
    conversation_rows(&mut app, 60, 24);
    app.handle_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE))
        .await;
    conversation_rows(&mut app, 60, 24);
    // Scrolling up alone is not new output.
    assert!(app.hit_map.new_output.is_none());

    app.store
        .apply_event(text_delta(session, 4, run, attempt, "more text\n\n"));
    let rows = conversation_rows(&mut app, 60, 24);
    let marker = app.hit_map.new_output.expect("the new-output marker");
    // It sits on the pane's edge, not over what the user reads.
    let viewport = app.hit_map.conversation.expect("viewport");
    assert_eq!(marker.y, viewport.bottom());
    assert!(!app.conversation_scroll.following);
    assert_eq!(conversation_rows(&mut app, 60, 24), rows);

    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        marker.x,
        marker.y,
    ))
    .await;
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        marker.x,
        marker.y,
    ))
    .await;
    conversation_rows(&mut app, 60, 24);
    assert!(app.conversation_scroll.following);
    assert!(app.hit_map.new_output.is_none());
}

#[tokio::test]
async fn ctrl_end_jumps_to_the_tail_once_the_draft_cursor_is_at_its_end() {
    let ctrl_end = || KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL);
    let (mut app, _, _) = two_tall_sessions().await;
    app.conversation_scroll.scroll_to(100);
    conversation_rows(&mut app, 80, 50);

    // An empty draft has nothing to move through: the view jumps.
    app.handle_key(ctrl_end()).await;
    conversation_rows(&mut app, 80, 50);
    assert!(app.conversation_scroll.following);

    // With the cursor inside a draft, Ctrl+End moves it to the end first.
    app.conversation_scroll.scroll_to(100);
    conversation_rows(&mut app, 80, 50);
    type_input(&mut app, "draft").await;
    app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE))
        .await;
    app.handle_key(ctrl_end()).await;
    conversation_rows(&mut app, 80, 50);
    assert_eq!(app.input.cursor_byte(), "draft".len());
    assert!(!app.conversation_scroll.following);
    app.handle_key(ctrl_end()).await;
    conversation_rows(&mut app, 80, 50);
    assert!(app.conversation_scroll.following);
    assert_eq!(app.input.as_str(), "draft");
}

use std::time::{Duration, Instant};

use super::support::{
    app_with_active_run, frame_rows, goal_item, mouse, rendered_frame, test_app, test_goal,
};
use crate::ui::terminal_layout_with_tree_rows;

#[tokio::test]
async fn a_status_message_dims_out_and_clears_after_five_seconds() {
    let mut app = test_app().await;
    let shown = Instant::now();
    app.status = "rename failed: no such session".into();
    assert!(!app.expire_status_at(shown));
    assert_eq!(app.status_fade_at(shown + Duration::from_millis(3_900)), 0);
    let early = app.status_fade_at(shown + Duration::from_millis(4_100));
    let late = app.status_fade_at(shown + Duration::from_millis(4_900));
    assert!(0 < early && early < late, "{early} then {late}");
    assert!(!app.expire_status_at(shown + Duration::from_millis(4_900)));
    assert_eq!(app.status, "rename failed: no such session");
    assert!(app.expire_status_at(shown + Duration::from_secs(5)));
    assert!(app.status.is_empty());
    assert!(!app.expire_status_at(shown + Duration::from_secs(6)));
}

#[tokio::test]
async fn a_new_message_starts_its_own_five_seconds() {
    let mut app = test_app().await;
    let first = Instant::now();
    app.status = "first".into();
    assert!(!app.expire_status_at(first));
    let second = first + Duration::from_secs(4);
    app.status = "second".into();
    assert!(!app.expire_status_at(second));
    assert_eq!(app.status_fade_at(second), 0);
    assert!(!app.expire_status_at(first + Duration::from_secs(6)));
    assert!(app.expire_status_at(second + Duration::from_secs(5)));
    // The same message again shows again once it was cleared.
    app.status = "second".into();
    let again = second + Duration::from_secs(7);
    assert!(!app.expire_status_at(again));
    assert_eq!(app.status, "second");
}

#[tokio::test]
async fn the_status_shows_in_the_composers_bottom_border_and_takes_no_row() {
    let mut app = test_app().await;
    let (width, height) = (60, 16);
    let layout = terminal_layout_with_tree_rows(
        ratatui::layout::Rect::new(0, 0, width, height),
        0,
        0,
        false,
        false,
        1,
    );
    // The conversation runs down to the composer.
    assert_eq!(layout.conversation.bottom(), layout.input.y);
    app.status = "no compaction to cancel".into();
    let rows = frame_rows(&mut app, width, height);
    let border = &rows[usize::from(layout.input.bottom() - 1)];
    assert!(border.contains(" no compaction to cancel ─╯"), "{border}");
    assert!(
        rows.iter()
            .filter(|row| row.contains("no compaction"))
            .count()
            == 1,
        "{rows:#?}"
    );
}

#[tokio::test]
async fn a_dropped_connection_shows_a_banner_that_retries_now() {
    let mut app = test_app().await;
    app.reconnecting = true;
    app.note_reconnect_started();
    let first = frame_rows(&mut app, 80, 16);
    let retry = app.hit_map.ux.reconnect_retry.expect("retry button");
    let row = usize::from(retry.y);
    let banner = first[row].clone();
    // The bar says the connection is down.
    assert!(
        first
            .iter()
            .any(|row| row.contains(crate::ui::app::disconnect::DISCONNECTED)),
        "{first:#?}"
    );

    // A failed try counts on the banner; why it failed shows, and stays.
    app.handle_rpc_update(crate::ui::app::RpcUpdate::ReconnectFailed(
        "connection refused".into(),
    ));
    let shown = Instant::now();
    assert!(!app.expire_status_at(shown + Duration::from_secs(60)));
    let rows = frame_rows(&mut app, 80, 16);
    assert_ne!(rows[row], banner, "{rows:#?}");
    assert!(
        rows.iter().any(|row| row.contains("connection refused")),
        "{rows:#?}"
    );

    // *Retry now* wakes the redial loop from its wait.
    app.handle_click(retry.x, retry.y).await;
    tokio::time::timeout(
        Duration::from_millis(500),
        app.ux.reconnect.retry.notified(),
    )
    .await
    .expect("the redial loop is woken");

    // Back: no banner, no button.
    app.reconnecting = false;
    let rows = frame_rows(&mut app, 80, 16);
    assert!(app.hit_map.ux.reconnect_retry.is_none());
    assert!(
        !rows
            .iter()
            .any(|row| row.contains(crate::ui::app::disconnect::DISCONNECTED)),
        "{rows:#?}"
    );
}

#[tokio::test]
async fn an_error_stays_until_the_user_acts_after_it_was_seen() {
    let mut app = test_app().await;
    let shown = Instant::now();
    app.show_error("fork failed: no such message");
    assert!(app.status_is_error());
    assert!(!app.expire_status_at(shown));
    // No clock clears or dims it.
    assert!(!app.expire_status_at(shown + Duration::from_secs(60)));
    assert_eq!(app.status_fade_at(shown + Duration::from_secs(60)), 0);
    assert_eq!(app.status, "fork failed: no such message");

    // A key the moment it appears does not take it away unseen.
    app.dismiss_error_status_at(shown + Duration::from_millis(100));
    assert!(app.status_is_error());
    // One after it has been on screen does.
    app.dismiss_error_status_at(shown + Duration::from_secs(2));
    assert!(app.status.is_empty());
    assert!(!app.status_is_error());
}

#[tokio::test]
async fn a_notice_after_an_error_fades_as_usual() {
    let mut app = test_app().await;
    let first = Instant::now();
    app.show_error("upload failed");
    assert!(!app.expire_status_at(first));
    let second = first + Duration::from_secs(1);
    app.status = "copied 3 characters".into();
    assert!(!app.status_is_error());
    assert!(!app.expire_status_at(second));
    assert!(app.expire_status_at(second + Duration::from_secs(5)));
    // The same text shown again as a notice is not an error either.
    app.status = "upload failed".into();
    assert!(!app.status_is_error());
}

#[tokio::test]
async fn hover_labels_never_replace_an_error() {
    use crossterm::event::MouseEventKind;

    use cookie_agent_protocol::GoalRequirementStatus;
    use cookie_agent_protocol::GoalStatus;

    let (mut app, session, _) = app_with_active_run().await;
    app.store.sessions.get_mut(&session).unwrap().goal = Some(test_goal(
        GoalStatus::Active,
        vec![goal_item("Keep the error", GoalRequirementStatus::Pending)],
    ));
    rendered_frame(&mut app, 80, 24);
    let (action, _) = app.hit_map.goal_actions[0];
    app.show_error("fork failed: no such message");
    app.handle_mouse(mouse(MouseEventKind::Moved, action.x, action.y))
        .await;
    assert_eq!(app.status, "fork failed: no such message");
    assert!(app.status_is_error());

    // Without an error the hover label shows as before.
    app.status.clear();
    app.handle_mouse(mouse(MouseEventKind::Moved, 0, 0)).await;
    app.handle_mouse(mouse(MouseEventKind::Moved, action.x, action.y))
        .await;
    assert!(!app.status.is_empty());
}

#[tokio::test]
async fn messages_lists_what_the_status_line_showed_errors_marked() {
    let mut app = test_app().await;
    let start = Instant::now();
    app.status = "copied 3 characters".into();
    app.expire_status_at(start);
    app.show_error("upload failed: too large");
    app.expire_status_at(start + Duration::from_secs(1));
    app.status = "renamed".into();
    app.expire_status_at(start + Duration::from_secs(2));

    app.run_command(crate::ui::slash::SlashCommand::Messages)
        .await;
    assert_eq!(app.modal, crate::ui::app::Modal::About);
    let shown = app
        .about_panel
        .shown_messages()
        .expect("the messages page")
        .iter()
        .map(|message| (message.text.as_str(), message.error))
        .collect::<Vec<_>>();
    // Whatever the test app said before, these come last, oldest first.
    assert_eq!(
        shown[shown.len() - 3..],
        [
            ("copied 3 characters", false),
            ("upload failed: too large", true),
            ("renamed", false),
        ]
    );
    // The page draws.
    let frame = rendered_frame(&mut app, 80, 24);
    assert!(frame.contains("upload failed: too large"), "{frame}");

    // /about shows the about page again.
    app.run_command(crate::ui::slash::SlashCommand::About).await;
    assert!(app.about_panel.shown_messages().is_none());
}

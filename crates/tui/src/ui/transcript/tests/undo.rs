//! Ctrl+Z takes back the composer's destructive edits.

use cookie_agent_protocol::SessionId;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::support::*;
use crate::ui::app::App;

fn ctrl(character: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(character), KeyModifiers::CONTROL)
}

async fn press(app: &mut App, key: KeyEvent) {
    app.handle_key(key).await;
}

#[tokio::test]
async fn ctrl_z_restores_a_draft_typed_over_after_select_all() {
    let mut app = test_app().await;
    app.selected = Some(SessionId::new_v7());
    type_input(&mut app, "a long draft").await;
    press(&mut app, ctrl('a')).await;
    type_input(&mut app, "x").await;
    assert_eq!(app.input.as_str(), "x");

    press(&mut app, ctrl('z')).await;
    assert_eq!(app.input.as_str(), "a long draft");
    // Undo is not a suspend, and typing goes on where the draft was.
    assert!(!app.pending_suspend);
    type_input(&mut app, "!").await;
    assert_eq!(app.input.as_str(), "a long draft!");

    // With nothing left to undo, Ctrl+Z suspends as before.
    press(&mut app, ctrl('z')).await;
    assert_eq!(app.pending_suspend, cfg!(unix));
    assert_eq!(app.input.as_str(), "a long draft!");
}

#[tokio::test]
async fn ctrl_z_steps_back_through_pastes_cuts_and_word_deletes() {
    let mut app = test_app().await;
    app.selected = Some(SessionId::new_v7());
    type_input(&mut app, "one two").await;
    app.handle_paste(" three");
    assert_eq!(app.input.as_str(), "one two three");
    press(
        &mut app,
        KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL),
    )
    .await;
    assert_eq!(app.input.as_str(), "one two ");
    press(&mut app, ctrl('a')).await;
    press(&mut app, ctrl('x')).await;
    assert_eq!(app.input.as_str(), "");

    press(&mut app, ctrl('z')).await;
    assert_eq!(app.input.as_str(), "one two ");
    press(&mut app, ctrl('z')).await;
    assert_eq!(app.input.as_str(), "one two three");
    press(&mut app, ctrl('z')).await;
    assert_eq!(app.input.as_str(), "one two");
    assert!(!app.pending_suspend);
}

#[tokio::test]
async fn sending_the_draft_clears_its_undo_history() {
    let mut app = test_app().await;
    app.selected = Some(SessionId::new_v7());
    type_input(&mut app, "draft").await;
    app.handle_paste(" more");
    assert!(app.input.can_undo());
    // Submitting takes the draft out of the composer.
    let _ = app.input.take();
    assert!(!app.input.can_undo());
}

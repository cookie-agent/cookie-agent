//! What the empty composer tells the user about its keys.

use cookie_agent_protocol::SessionId;

use super::support::*;

#[tokio::test]
async fn the_empty_composer_names_ctrl_j_only_where_shift_enter_sends() {
    let mut app = test_app().await;
    app.selected = Some(SessionId::new_v7());
    let frame = rendered_frame(&mut app, 100, 24);
    assert!(!frame.contains("ctrl+j"), "{frame}");

    // The terminal sends Shift+Enter as Enter: the placeholder points at
    // the key that still inserts a newline.
    app.newline_hint = true;
    let frame = rendered_frame(&mut app, 100, 24);
    assert!(frame.contains("ctrl+j"), "{frame}");

    // It is a placeholder: text in the composer replaces it.
    type_input(&mut app, "draft").await;
    let frame = rendered_frame(&mut app, 100, 24);
    assert!(!frame.contains("ctrl+j"), "{frame}");
}

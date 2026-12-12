//! Esc during a run: the first says how to stop it, the second stops it.

use cookie_agent_protocol::SessionId;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::support::*;

fn esc() -> KeyEvent {
    KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
}

fn requests(
    recorded: &std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    method: &str,
) -> usize {
    recorded
        .lock()
        .expect("recorded lock")
        .iter()
        .filter(|request| request["method"] == method)
        .count()
}

#[tokio::test]
async fn the_first_esc_in_a_run_says_how_to_stop_it_and_the_second_stops_it() {
    let (mut app, _session, _run) = app_with_active_run().await;
    let (client, recorded, _incoming) = live_recording_client();
    app.client = client;
    assert!(app.run_stoppable());

    app.handle_key(esc()).await;
    assert!(!app.status.is_empty(), "the first Esc says something");
    let hint = app.status.clone();
    tokio::task::yield_now().await;
    assert_eq!(requests(&recorded, "run.cancel"), 0);

    app.handle_key(esc()).await;
    wait_for_recorded_request(&recorded, "run.cancel", 1).await;
    // The hint does not linger once the run is being stopped.
    assert_ne!(app.status, hint);
}

#[tokio::test]
async fn esc_with_nothing_running_says_nothing() {
    let mut app = test_app().await;
    app.selected = Some(SessionId::new_v7());
    assert!(!app.run_stoppable());
    let before = app.status.clone();
    app.handle_key(esc()).await;
    assert_eq!(app.status, before);
}

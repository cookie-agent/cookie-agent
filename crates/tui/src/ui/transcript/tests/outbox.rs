//! A sent message shows at once and is never lost, and no key waits on the
//! daemon (`docs/site/specs/send-feedback.md`).

use std::time::Duration;

use cookie_agent_client_state::outbox::{OutgoingState, SEND_DEADLINE};
use cookie_agent_protocol::{ClientRunId, EventPayload};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::{Value, json};

use super::support::*;
use crate::ui::app::*;

/// Handles a key press, failing when handling it waited on the daemon.
async fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
    tokio::time::timeout(
        Duration::from_secs(2),
        app.handle_key(KeyEvent::new(code, modifiers)),
    )
    .await
    .expect("a key waited on the daemon");
}

async fn type_text(app: &mut App, text: &str) {
    for character in text.chars() {
        press(app, KeyCode::Char(character), KeyModifiers::NONE).await;
    }
}

fn only_entry(app: &App) -> cookie_agent_client_state::outbox::Outgoing {
    let entries = app.store.outbox.entries();
    assert_eq!(entries.len(), 1, "{entries:?}");
    entries[0].clone()
}

/// The `client_run_id` of every `session.submit_input` sent so far.
fn submitted_keys(recorded: &std::sync::Arc<std::sync::Mutex<Vec<Value>>>) -> Vec<Value> {
    recorded
        .lock()
        .expect("recorded")
        .iter()
        .filter(|value| value["method"] == "session.submit_input")
        .map(|value| value["params"]["client_run_id"].clone())
        .collect()
}

#[tokio::test]
async fn a_sent_message_shows_until_its_record_replaces_it() {
    let (mut app, session, run) = app_with_active_run().await;
    let (client, recorded, _incoming) = live_recording_client();
    app.client = client;
    type_text(&mut app, "hello there").await;
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE).await;
    assert!(app.input.as_str().is_empty());
    let entry = only_entry(&app);
    assert_eq!(entry.session, Some(session));
    assert_eq!(entry.state, OutgoingState::Sending);
    let rendered = rendered_frame(&mut app, 100, 30);
    assert!(rendered.contains("hello there"), "{rendered}");
    wait_for_recorded_request(&recorded, "session.submit_input", 1).await;
    assert_eq!(submitted_keys(&recorded), [json!(entry.key)]);

    // The session's record of it, by its key, takes its place.
    app.handle_delivery(live_event(event(
        session,
        1,
        run,
        EventPayload::UserInputAdmitted {
            content: "hello there".into(),
            client_input_id: Some(entry.key),
        },
    )))
    .await;
    assert!(app.store.outbox.is_empty());
}

#[tokio::test]
async fn no_key_waits_on_a_daemon_that_never_answers() {
    let mut app = test_app().await;
    let (client, recorded, _incoming) = live_recording_client();
    app.client = client;
    // The first message of a new session: the session is created in the
    // background while the message shows.
    type_text(&mut app, "first").await;
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE).await;
    let entry = only_entry(&app);
    assert_eq!(entry.session, None);
    assert_eq!(entry.state, OutgoingState::Creating);
    wait_for_recorded_request(&recorded, "session.create", 1).await;
    // The composer keeps taking keys, and a second message waits for the
    // same session rather than creating another.
    type_text(&mut app, "xyz").await;
    assert_eq!(app.input.as_str(), "xyz");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE).await;
    assert_eq!(app.store.outbox.entries().len(), 2);
    assert_eq!(recorded_method_count(&recorded, "session.create"), 1);
    // The palette, and the session picker's scope and older sessions.
    press(&mut app, KeyCode::Char('p'), KeyModifiers::CONTROL).await;
    assert!(app.command_palette_visible());
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE).await;
    app.modal = Modal::Sessions;
    press(&mut app, KeyCode::Char('a'), KeyModifiers::CONTROL).await;
    press(&mut app, KeyCode::Char('o'), KeyModifiers::CONTROL).await;
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE).await;
    // Compaction and skills ask in the background too.
    app.selected = Some(cookie_agent_protocol::SessionId::new_v7());
    app.compact_selected_session(None);
    app.invoke_skill("review".into(), String::new());
    wait_for_recorded_request(&recorded, "session.compact", 1).await;
}

#[tokio::test]
async fn a_message_the_daemon_refused_waits_for_retry_or_edit() {
    let (mut app, _session, _run) = app_with_active_run().await;
    let (client, recorded) = answering_client(|method, _| {
        if method == "session.submit_input" {
            Err(json!({"code": -32000, "message": "run rejected"}))
        } else {
            Ok(Value::Null)
        }
    });
    app.client = client;
    type_text(&mut app, "keep me").await;
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE).await;
    updates_until(&mut app, |app| {
        matches!(only_entry(app).state, OutgoingState::Failed { .. })
    })
    .await;
    // Retry sends it again under its key.
    let key = only_entry(&app).key;
    press(&mut app, KeyCode::Char('r'), KeyModifiers::NONE).await;
    assert!(app.input.as_str().is_empty(), "r retried, not typed");
    wait_for_recorded_request(&recorded, "session.submit_input", 2).await;
    assert_eq!(submitted_keys(&recorded), [json!(key), json!(key)]);
    updates_until(&mut app, |app| {
        matches!(only_entry(app).state, OutgoingState::Failed { .. })
    })
    .await;
    // Edit puts it back in the composer and out of the outbox.
    press(&mut app, KeyCode::Char('e'), KeyModifiers::NONE).await;
    assert_eq!(app.input.as_str(), "keep me");
    assert!(app.store.outbox.is_empty());
    // With text in the composer, `r` is typed.
    press(&mut app, KeyCode::Char('r'), KeyModifiers::NONE).await;
    assert_eq!(app.input.as_str(), "keep mer");
}

#[tokio::test]
async fn a_message_without_a_connection_goes_out_again_with_its_key() {
    let (mut app, _session, _run) = app_with_active_run().await;
    // The test app's client is closed: the send fails for the connection.
    type_text(&mut app, "later").await;
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE).await;
    updates_until(&mut app, |app| {
        only_entry(app).state == OutgoingState::Offline
    })
    .await;
    let key = only_entry(&app).key;
    let (client, recorded, _incoming) = live_recording_client();
    app.client = client;
    app.resend_outbox();
    wait_for_recorded_request(&recorded, "session.submit_input", 1).await;
    assert_eq!(submitted_keys(&recorded), [json!(key)]);
    assert_eq!(only_entry(&app).state, OutgoingState::Sending);
}

#[tokio::test]
async fn a_message_nothing_was_heard_of_in_time_reads_as_not_sent() {
    let (mut app, _session, _run) = app_with_active_run().await;
    let (client, _recorded, _incoming) = live_recording_client();
    app.client = client;
    type_text(&mut app, "anyone?").await;
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE).await;
    assert!(!app.expire_outbox(), "just sent");
    let mut entry = only_entry(&app);
    let key: ClientRunId = entry.key.clone();
    entry.heard_at = jiff::Timestamp::now()
        - jiff::SignedDuration::try_from(SEND_DEADLINE).expect("deadline")
        - jiff::SignedDuration::from_secs(1);
    app.store.outbox.remove(&key);
    app.store.outbox.restore([entry]);
    assert!(app.expire_outbox());
    assert!(matches!(
        only_entry(&app).state,
        OutgoingState::Failed { .. }
    ));
}

#[tokio::test]
async fn the_bar_says_a_message_is_on_its_way_and_the_border_counts_those_not_sent() {
    let (mut app, _session, _run) = app_with_active_run().await;
    let (client, _recorded, _incoming) = live_recording_client();
    app.client = client;
    assert_eq!(app.outbox_bar(), None);
    type_text(&mut app, "on its way").await;
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE).await;
    assert_eq!(app.outbox_bar(), Some(OutboxBar::Sending));
    let bar = |app: &mut App| frame_rows(app, 100, 30).pop().expect("the bar");
    let before = bar(&mut app);

    // Past the slow mark the bar says so instead.
    let mut entry = only_entry(&app);
    let key = entry.key.clone();
    entry.sent_at = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(15);
    entry.heard_at = entry.sent_at;
    app.store.outbox.remove(&key);
    app.store.outbox.restore([entry]);
    assert_eq!(app.outbox_bar(), Some(OutboxBar::Slow));
    assert_ne!(bar(&mut app), before);
    assert_eq!(app.unsent_count(), 0);

    // Not sent: the bar lets go, and the composer's border counts it.
    app.store.outbox.failed(&key, "refused");
    assert_eq!(app.outbox_bar(), None);
    assert_eq!(app.unsent_count(), 1);
    let rows = frame_rows(&mut app, 100, 30);
    let border = rows
        .iter()
        .find(|row| row.starts_with('╰') && row.contains('1'))
        .unwrap_or_else(|| panic!("a count on the composer's border: {rows:#?}"));
    assert!(border.contains("not sent"), "{border}");
}

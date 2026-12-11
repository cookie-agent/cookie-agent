//! Model catalog refresh from the native model and provider pickers.

use std::time::Duration;

use cookie_agent_protocol::{
    CATALOG_GET_METHOD, CATALOG_REFRESH_METHOD, CATALOG_REFRESH_SINCE, CatalogRefreshOutcome,
    CatalogRefreshResult, MessageFrame, ModelCatalogView, RuntimeChangeReason,
    RuntimeChangedNotification, SESSION_SELECT_MODEL_METHOD, SessionId,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::{Value, json};

use crate::ClientDelivery;
use crate::ui::{app::*, pickers::SearchPickerFocus, provider::ProviderForm, slash::SlashCommand};

use super::support::*;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn hello(version: &str) -> Value {
    json!({
        "protocol_version": version,
        "engine_version": "0.4.0",
        "origin": "client:tui-0192f3a45b6c7d8e9f00112233445566",
        "features": []
    })
}

fn catalog(revision: &str, order: &[&str]) -> ModelCatalogView {
    runtime_snapshot(
        revision,
        order
            .iter()
            .map(|id| provider_descriptor(id, "supported", "current", false))
            .collect(),
        order
            .iter()
            .map(|id| catalog_model(&format!("{id}/default"), &["fast", "high"], None))
            .collect(),
        vec![descriptor("primary", true)],
    )
}

async fn picker_app() -> App {
    let mut app = test_app().await;
    let baseline = app.runtime.revision().cloned();
    assert!(app.install_runtime_response(
        baseline.as_ref(),
        catalog("2", &["shared-a", "other", "shared-b"]),
    ));
    app
}

#[tokio::test]
async fn catalog_refresh_f5_answers_without_a_notification_or_blocking_the_picker() {
    use CatalogRefreshOutcome::{Changed, Unavailable, Unchanged};

    let mut app = picker_app().await;
    let (client, recorded, incoming) = live_recording_client();
    let handshake = tokio::spawn({
        let client = client.clone();
        async move { client.handshake().await.expect("handshake") }
    });
    let id = wait_for_recorded_request(&recorded, "handshake", 1).await;
    incoming
        .send(MessageFrame::Value(json!({
            "jsonrpc": "2.0", "id": id, "result": hello(&CATALOG_REFRESH_SINCE.to_string()),
        })))
        .expect("handshake response");
    handshake.await.expect("handshake task");
    app.client = client;
    let revision = app.runtime.revision().cloned();
    let draft = app.draft.clone();

    for (index, (command, models_dev, chatgpt)) in [
        (SlashCommand::Model, Unchanged, Unchanged),
        (SlashCommand::Connect, Changed, Unavailable),
    ]
    .into_iter()
    .enumerate()
    {
        let request_count = index + 1;
        app.run_command(command).await;
        let modal = app.modal;
        type_input(&mut app, "shared").await;
        app.handle_key(key(KeyCode::Down)).await; // focus results
        app.handle_key(key(KeyCode::Down)).await; // highlight shared-b
        assert_eq!(app.picker_state.selected(), Some(1));
        assert!(
            frame_rows(&mut app, 100, 35)
                .iter()
                .any(|row| row.contains("F5"))
        );

        // The daemon deliberately has not answered yet. F5 returns to the
        // key loop, leaves the cursor alone, and repeated presses coalesce.
        tokio::time::timeout(Duration::from_secs(2), app.handle_key(key(KeyCode::F(5))))
            .await
            .expect("F5 does not await the daemon");
        let id = wait_for_recorded_request(&recorded, CATALOG_REFRESH_METHOD, request_count).await;
        app.handle_key(key(KeyCode::F(5))).await;
        assert_eq!(app.picker_state.selected(), Some(1));
        // Esc would close the picker if F5 had stolen focus from the list.
        app.handle_key(key(KeyCode::Esc)).await;
        assert_eq!(app.modal, modal);
        type_input(&mut app, "-b").await;

        let result = CatalogRefreshResult {
            models_dev,
            chatgpt,
        };
        incoming
            .send(MessageFrame::Value(
                json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            ))
            .expect("refresh response");
        updates_until(&mut app, |app| !app.catalog_refresh_in_flight).await;
        let search = if modal == Modal::Models {
            &app.model_search
        } else {
            &app.provider_search
        };
        assert_eq!(search.query(), "shared-b");
        assert_eq!(search.focus(), SearchPickerFocus::Input);
        assert_eq!(app.modal, modal);
        assert_eq!(app.picker_state.selected(), Some(0));
        assert_eq!(app.runtime.revision(), revision.as_ref());
        assert_eq!(app.draft, draft);
        assert_eq!(
            app.status,
            cookie_agent_client_state::catalog_refresh_status(&result)
        );
        assert_eq!(
            recorded_method_count(&recorded, CATALOG_REFRESH_METHOD),
            request_count
        );
        assert_eq!(recorded_method_count(&recorded, CATALOG_GET_METHOD), 0);

        if modal == Modal::ConnectProviders {
            // The provider catalog can change even without giving this
            // client a runnable model. Keep the partial outcome visible if
            // that notification arrives after the RPC result.
            let notification = RuntimeChangedNotification {
                previous_revision: app.runtime.revision().cloned(),
                snapshot: runtime_snapshot("3", app.providers.clone(), Vec::new(), Vec::new()),
                reasons: vec![RuntimeChangeReason::CatalogRefreshed],
            };
            assert!(
                app.handle_delivery(ClientDelivery::RuntimeChanged(Box::new(notification)))
                    .await
            );
            assert!(app.runtime.is_empty());
            assert_eq!(
                app.status,
                cookie_agent_client_state::catalog_refresh_status(&result)
            );
        }

        type_input(&mut app, "-no-match").await;
        assert_eq!(app.picker_entry_count(), 0);
        assert!(
            frame_rows(&mut app, 70, 18)
                .iter()
                .any(|row| row.contains("F5"))
        );
    }
}

#[tokio::test]
async fn catalog_refresh_notifications_keep_the_filtered_row_by_id_in_both_pickers() {
    for (command, modal) in [
        (SlashCommand::Model, Modal::Models),
        (SlashCommand::Connect, Modal::ConnectProviders),
    ] {
        let mut app = picker_app().await;
        app.run_command(command).await;
        type_input(&mut app, "shared").await;
        app.handle_key(key(KeyCode::Down)).await;
        app.handle_key(key(KeyCode::Down)).await;
        assert_eq!(app.picker_state.selected(), Some(1));
        let draft = app.draft.clone();

        // No local F5: another client's update reorders the two matches.
        let notification = RuntimeChangedNotification {
            previous_revision: app.runtime.revision().cloned(),
            snapshot: catalog("3", &["other", "shared-b", "shared-a"]),
            reasons: vec![RuntimeChangeReason::CatalogRefreshed],
        };
        assert!(
            app.handle_delivery(ClientDelivery::RuntimeChanged(Box::new(notification)))
                .await
        );
        assert_eq!(app.modal, modal);
        let search = if modal == Modal::Models {
            &app.model_search
        } else {
            &app.provider_search
        };
        assert_eq!(search.query(), "shared");
        assert_eq!(search.focus(), SearchPickerFocus::List);
        let selected = app.picker_state.selected().expect("highlighted match");
        assert_eq!(selected, 0);
        if modal == Modal::Models {
            assert_eq!(
                app.filtered_draft_models()[selected]
                    .model
                    .provider_id()
                    .as_str(),
                "shared-b"
            );
        } else {
            assert_eq!(app.filtered_providers()[selected].id.as_str(), "shared-b");
        }
        assert_eq!(app.draft, draft);

        // Removing the highlighted row leaves Enter unbound. Even drawing
        // the updated list must not silently highlight the remaining match.
        let notification = RuntimeChangedNotification {
            previous_revision: app.runtime.revision().cloned(),
            snapshot: catalog("4", &["other", "shared-a"]),
            reasons: vec![RuntimeChangeReason::CatalogRefreshed],
        };
        assert!(
            app.handle_delivery(ClientDelivery::RuntimeChanged(Box::new(notification)))
                .await
        );
        assert_eq!(app.picker_entry_count(), 1);
        frame_rows(&mut app, 100, 35);
        assert_eq!(app.picker_state.selected(), None);
        app.handle_key(key(KeyCode::Enter)).await;
        assert_eq!(app.modal, modal);
        assert_eq!(app.picker_state.selected(), None);
        assert_eq!(app.draft, draft);
        app.handle_key(key(KeyCode::Down)).await;
        assert_eq!(app.picker_state.selected(), Some(0));
    }
}

#[tokio::test]
async fn catalog_refresh_does_not_apply_a_variant_after_its_model_disappears() {
    let mut app = picker_app().await;
    let draft = app.draft.clone();
    app.run_command(SlashCommand::Model).await;
    type_input(&mut app, "shared-b").await;
    app.handle_key(key(KeyCode::Down)).await;
    app.handle_key(key(KeyCode::Enter)).await;
    assert_eq!(app.modal, Modal::Variants);

    let notification = RuntimeChangedNotification {
        previous_revision: app.runtime.revision().cloned(),
        snapshot: catalog("3", &["other", "shared-a"]),
        reasons: vec![RuntimeChangeReason::CatalogRefreshed],
    };
    app.handle_delivery(ClientDelivery::RuntimeChanged(Box::new(notification)))
        .await;
    app.handle_key(key(KeyCode::Enter)).await;
    assert_eq!(app.modal, Modal::Variants);
    assert_eq!(app.draft, draft);
    app.handle_key(key(KeyCode::Esc)).await;
    assert_eq!(app.modal, Modal::Models);
    assert_eq!(app.model_search.query(), "shared-b");
    assert_eq!(app.picker_state.selected(), None);
}

#[tokio::test]
async fn catalog_refresh_explains_a_removed_draft_model_and_never_publishes_its_fallback() {
    let mut app = picker_app().await;
    let (client, recorded, _incoming) = live_recording_client();
    app.client = client;
    let session = SessionId::new_v7();
    let draft = app.draft.clone().expect("draft before refresh");
    let removed = draft.model.model.to_string();
    let mut meta = titled_meta(session, "live session", 1);
    meta.creation_selection = draft.clone();
    app.sessions.push(meta);
    app.selected = Some(session);
    // A previously queued user pick must not publish a different model when
    // the timer finally lands after automatic draft revalidation.
    app.publish_draft_selection();
    let notification = RuntimeChangedNotification {
        previous_revision: app.runtime.revision().cloned(),
        snapshot: catalog("3", &["shared-b"]),
        reasons: vec![RuntimeChangeReason::CatalogRefreshed],
    };
    app.handle_delivery(ClientDelivery::RuntimeChanged(Box::new(notification)))
        .await;
    let next = app.draft.as_ref().expect("replacement draft");
    let replacement = next.model.model.to_string();
    assert_ne!(replacement, removed);
    assert!(app.status.contains(&removed));
    assert!(app.status.contains(&replacement));
    assert_eq!(app.sessions[0].creation_selection, draft);
    let update = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let update = app.rpc_updates_rx.recv().await.expect("RPC update");
            if matches!(update, RpcUpdate::PublishDraft { .. }) {
                break update;
            }
            app.handle_rpc_update(update);
        }
    })
    .await
    .expect("draft publish timer");
    app.handle_rpc_update(update);
    settle_recording().await;
    assert_eq!(
        recorded_method_count(&recorded, SESSION_SELECT_MODEL_METHOD),
        0
    );
}

#[tokio::test]
async fn catalog_refresh_is_not_offered_by_old_daemons_or_other_modals() {
    let mut app = picker_app().await;
    for (version, modals) in [
        (
            "3.0.0".to_owned(),
            vec![Modal::Models, Modal::ConnectProviders],
        ),
        (
            CATALOG_REFRESH_SINCE.to_string(),
            vec![
                Modal::AgentOptions,
                Modal::ConnectDetails,
                Modal::ConnectSetup,
            ],
        ),
    ] {
        let (client, recorded) = answering_client(move |method, _| match method {
            "handshake" => Ok(hello(&version)),
            _ => Err(json!({"code": -32601, "message": "not scripted"})),
        });
        client.handshake().await.expect("handshake");
        app.client = client;
        for modal in modals {
            app.modal = modal;
            if modal == Modal::ConnectDetails {
                app.open_provider_details(catalog_provider());
            } else if modal == Modal::ConnectSetup {
                app.provider_form = ProviderForm::new(catalog_provider(), false);
            }
            assert!(
                !frame_rows(&mut app, 100, 35)
                    .iter()
                    .any(|row| row.contains("F5"))
            );
            app.handle_key(key(KeyCode::F(5))).await;
            assert!(!app.catalog_refresh_in_flight);
        }
        assert_eq!(recorded_method_count(&recorded, CATALOG_REFRESH_METHOD), 0);
    }
}

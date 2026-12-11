//! Each session is subscribed at most once per connection while its
//! subscription is healthy, counted on the wire against the real client,
//! server and engine: opening, switching away and back, and watching a tree
//! node again reuse the live subscription; a recovery and a new connection
//! are what replay a session again.

use std::sync::Arc;

use cookie_agent_protocol::{
    ClientRenameId, SessionCreateParams, SessionId, SessionRenameChange, SessionRenameParams,
    SessionTitle,
};
use cookie_agent_protocol_transport::ClientDelivery;
use tokio::sync::mpsc;

use super::live_stream::{attached_app, settle};
use crate::ui::App;

async fn create_session(server: &Arc<cookie_agent_server::Server>) -> SessionId {
    let client = Arc::clone(server).connect_in_process();
    client.handshake().await.expect("handshake");
    client
        .create_session(SessionCreateParams::new(crate::tests::test_run_selection()))
        .await
        .expect("create session")
        .session
        .session_id
}

/// Appends a durable event to `session` from another connection.
async fn rename_elsewhere(server: &Arc<cookie_agent_server::Server>, session: SessionId) {
    let client = Arc::clone(server).connect_in_process();
    client.handshake().await.expect("handshake");
    client
        .rename_session(SessionRenameParams {
            session,
            client_rename_id: ClientRenameId::new(format!("rename-{}", uuid::Uuid::now_v7()))
                .expect("rename ID"),
            change: SessionRenameChange::Set {
                title: SessionTitle::new("renamed elsewhere").expect("title"),
            },
        })
        .await
        .expect("rename session");
}

async fn open(
    app: &mut App,
    deliveries: &mut mpsc::UnboundedReceiver<ClientDelivery>,
    session: SessionId,
) {
    app.open_session(session);
    settle(app, deliveries).await;
    assert_eq!(app.selected, Some(session));
}

#[tokio::test]
async fn opening_and_switching_between_sessions_subscribes_each_once() {
    let (_directory, server) = crate::tests::in_process_server();
    let first = create_session(&server).await;
    let (mut app, mut deliveries, subscribes) = attached_app(&server).await;
    settle(&mut app, &mut deliveries).await;
    assert_eq!(app.selected, Some(first));
    assert_eq!(subscribes.count(first), 1, "startup attach");
    assert_eq!(app.subscription_state_for_test(first), "live");

    let second = create_session(&server).await;
    open(&mut app, &mut deliveries, second).await;
    assert_eq!(subscribes.count(second), 1, "opening another session");

    // Its tail keeps a session left in the background current, so coming
    // back only switches the view.
    let seen = app.store.sessions[&first].last_seq;
    rename_elsewhere(&server, first).await;
    settle(&mut app, &mut deliveries).await;
    assert!(app.store.sessions[&first].last_seq > seen);
    for _ in 0..2 {
        open(&mut app, &mut deliveries, first).await;
        open(&mut app, &mut deliveries, second).await;
    }
    assert_eq!(subscribes.count(first), 1, "switching back to the first");
    assert_eq!(subscribes.count(second), 1, "switching back to the second");
    assert_eq!(subscribes.total(), 2);
}

#[tokio::test]
async fn watching_a_tree_node_again_reuses_its_subscription() {
    let (_directory, server) = crate::tests::in_process_server();
    let session = create_session(&server).await;
    let (mut app, mut deliveries, subscribes) = attached_app(&server).await;
    settle(&mut app, &mut deliveries).await;
    app.refresh_tree().await;
    assert!(app.tree.is_some());
    for _ in 0..2 {
        app.watch_session(session);
        settle(&mut app, &mut deliveries).await;
        app.refresh_tree().await;
    }
    assert_eq!(app.selected, Some(session));
    assert_eq!(subscribes.count(session), 1);
}

#[tokio::test]
async fn a_recovery_replays_once_and_the_session_stays_live_after_it() {
    let (_directory, server) = crate::tests::in_process_server();
    let session = create_session(&server).await;
    let (mut app, mut deliveries, subscribes) = attached_app(&server).await;
    settle(&mut app, &mut deliveries).await;
    assert_eq!(subscribes.count(session), 1);

    app.recover_session(session);
    assert_eq!(app.subscription_state_for_test(session), "recovering");
    // Opening it while it recovers joins the recovery.
    open(&mut app, &mut deliveries, session).await;
    assert_eq!(subscribes.count(session), 2, "the recovery replays it");
    assert_eq!(app.subscription_state_for_test(session), "live");

    open(&mut app, &mut deliveries, session).await;
    assert_eq!(subscribes.count(session), 2, "reopening after it");
    // It still follows the tail.
    let seen = app.store.sessions[&session].last_seq;
    rename_elsewhere(&server, session).await;
    settle(&mut app, &mut deliveries).await;
    assert!(app.store.sessions[&session].last_seq > seen);
}

#[tokio::test]
async fn a_new_connection_subscribes_each_watched_session_once_again() {
    let (_directory, server) = crate::tests::in_process_server();
    let first = create_session(&server).await;
    let second = create_session(&server).await;
    let (client, subscribes, sever) = crate::tests::connect_counting(&server);
    client.handshake().await.expect("handshake");
    let mut app = App::new(client).await.expect("app");
    let mut deliveries = app.take_deliveries();
    settle(&mut app, &mut deliveries).await;
    let startup = app.selected.expect("startup session");
    let other = if startup == first { second } else { first };
    open(&mut app, &mut deliveries, other).await;
    open(&mut app, &mut deliveries, startup).await;
    assert_eq!(subscribes.count(first), 1);
    assert_eq!(subscribes.count(second), 1);

    sever.sever();
    settle(&mut app, &mut deliveries).await;
    assert!(app.status.contains("connection failed"), "{}", app.status);
    for session in [first, second] {
        assert_eq!(app.subscription_state_for_test(session), "idle");
    }

    // The view has no reconnect of its own; a replacement connection
    // stands in for one.
    let (client, resubscribes, _sever) = crate::tests::connect_counting(&server);
    client.handshake().await.expect("handshake");
    deliveries = client.subscribe_deliveries().expect("deliveries");
    app.client = client;
    for _ in 0..2 {
        open(&mut app, &mut deliveries, other).await;
        open(&mut app, &mut deliveries, startup).await;
    }
    assert_eq!(resubscribes.count(first), 1);
    assert_eq!(resubscribes.count(second), 1);
    assert_eq!(subscribes.total(), 2, "nothing more on the dead connection");
}

#[tokio::test]
async fn local_startup_creates_a_fresh_root_while_attach_keeps_existing_selection() {
    let (_directory, server) = crate::tests::in_process_server();
    let existing = create_session(&server).await;

    let (mut attached, mut deliveries, _) = attached_app(&server).await;
    assert_eq!(attached.selected, Some(existing));
    super::live_stream::pump_until(
        &mut attached,
        &mut deliveries,
        existing,
        "startup replay",
        |app| {
            app.store
                .sessions
                .get(&existing)
                .is_some_and(|state| state.creation_agent.is_some())
        },
    )
    .await;
    assert_eq!(attached.store.sessions.len(), 1);

    let local = server.connect_in_process();
    local.handshake().await.expect("local handshake");
    let local_app = App::new_with_new_session(local)
        .await
        .expect("local TUI config");
    assert!(local_app.selected.is_none());
    assert!(local_app.store.sessions.is_empty());
}

/// Keep unrelated RPCs pending at the transport while real replay messages
/// from the daemon still come through. In particular, this exercises startup
/// before the terminal loop has taken ownership of the delivery receiver.
#[tokio::test]
async fn startup_and_switch_replay_without_tree_background_or_adoption() {
    use cookie_agent_protocol::{MessageFrame, Transport, TransportError};

    struct ReplayOnly {
        inner: cookie_agent_protocol::InProcessStream,
        held: mpsc::UnboundedSender<String>,
    }

    #[async_trait::async_trait]
    impl Transport for ReplayOnly {
        async fn send(&mut self, frame: MessageFrame) -> Result<(), TransportError> {
            let value = match &frame {
                MessageFrame::Value(value) => value.clone(),
                MessageFrame::Text(text) => serde_json::from_str(text).unwrap_or_default(),
                MessageFrame::Bytes(bytes) => serde_json::from_slice(bytes).unwrap_or_default(),
            };
            if let Some(
                method @ ("session.tree"
                | "session.resume"
                | cookie_agent_protocol::SESSION_BACKGROUND_LIST_METHOD),
            ) = value["method"].as_str()
            {
                let _ = self.held.send(method.to_owned());
                return Ok(());
            }
            self.inner.send(frame).await
        }

        async fn recv(&mut self) -> Result<Option<MessageFrame>, TransportError> {
            self.inner.recv().await
        }
    }

    let (_directory, server) = crate::tests::in_process_server();
    let startup = create_session(&server).await;
    rename_elsewhere(&server, startup).await;
    let (inner, service) = cookie_agent_protocol::in_process_pair(128);
    tokio::spawn(Arc::clone(&server).serve_stream(
        service,
        cookie_agent_protocol_transport::Authentication::Authenticated,
    ));
    let (held, mut requests) = mpsc::unbounded_channel();
    let client = crate::Client::connect_stream(ReplayOnly { inner, held });
    client.handshake().await.expect("handshake");
    let mut app = tokio::time::timeout(std::time::Duration::from_secs(1), App::new(client))
        .await
        .expect("startup must not wait for ancillary RPCs")
        .expect("app");
    let mut deliveries = app.take_deliveries();
    super::live_stream::pump_until(&mut app, &mut deliveries, startup, "first replay", |app| {
        app.store
            .sessions
            .get(&startup)
            .is_some_and(|state| state.last_seq >= 2)
            && app.subscription_state_for_test(startup) == "live"
    })
    .await;
    assert_eq!(app.selected, Some(startup));
    assert!(app.tree.is_none());
    // None of these responded, yet the projection is already available to
    // draw and the subscription was marked live.
    let mut pending = std::collections::HashSet::new();
    for _ in 0..3 {
        pending.insert(
            tokio::time::timeout(std::time::Duration::from_secs(1), requests.recv())
                .await
                .unwrap()
                .unwrap(),
        );
    }
    assert_eq!(pending.len(), 3);

    let other = create_session(&server).await;
    rename_elsewhere(&server, other).await;
    app.open_session(other);
    assert_eq!(app.selected, Some(other));
    super::live_stream::pump_until(&mut app, &mut deliveries, other, "switched replay", |app| {
        app.store
            .sessions
            .get(&other)
            .is_some_and(|state| state.last_seq >= 2)
    })
    .await;
}

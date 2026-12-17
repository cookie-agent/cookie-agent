//! The push events route through a running daemon: what a ticket opens, and
//! the one 404 for everything else.

use std::{sync::Arc, time::Duration};

use cookie_agent_protocol::{SessionId, WebhookCreateParams, WebhookTarget};
use jiff::Timestamp;
use tokio::{io::AsyncReadExt as _, io::AsyncWriteExt as _, net::TcpStream};

use super::{issue, ticket};

const WAIT: Duration = Duration::from_secs(10);

struct Answer {
    status: u16,
    head: String,
    body: String,
}

async fn request(port: u16, method: &str, path: &str, body: &str) -> Answer {
    let stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let (mut reader, mut writer) = stream.into_split();
    let text = format!(
        "{method} {path} HTTP/1.1\r\nhost: 127.0.0.1\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let writing = tokio::spawn(async move {
        let _ = writer.write_all(text.as_bytes()).await;
        writer
    });
    let mut response = Vec::new();
    tokio::time::timeout(WAIT, reader.read_to_end(&mut response))
        .await
        .expect("an answer")
        .unwrap();
    drop(writing.await);
    let split = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("a header block");
    let head = String::from_utf8_lossy(&response[..split]).to_ascii_lowercase();
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .expect("a status line");
    Answer {
        status,
        head,
        body: String::from_utf8_lossy(&response[split + 4..]).into_owned(),
    }
}

/// A daemon with a session that takes events from a webhook, whether or not
/// it can run.
struct Daemon {
    harness: crate::tests::Harness,
    running: crate::RunningServer,
    token: zeroize::Zeroizing<String>,
    session: SessionId,
    hook: String,
}

impl Daemon {
    async fn start() -> Self {
        let mut catalog = (*crate::tests::openai_catalog()).clone();
        Arc::make_mut(&mut catalog.providers)
            .values_mut()
            .next()
            .expect("OpenAI provider")
            .record
            .as_mut()
            .expect("OpenAI provider record")
            .api = Some("http://127.0.0.1:9/v1".into());
        let harness = crate::tests::harness_with_catalog(Arc::new(catalog), |_| {});
        let token = crate::generate_token().unwrap();
        let running = Arc::clone(&harness.server)
            .serve_on(
                std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
                token.clone(),
                None,
            )
            .await
            .unwrap();
        let revision = harness.engine.runtime_snapshot().unwrap().snapshot.revision;
        harness
            .engine
            .connect_provider(
                serde_json::from_value(serde_json::json!({
                    "provider_id": "openai",
                    "expected_revision": revision,
                    "setup_values": {},
                    "auth_method": "bearer-api-key-v1",
                    "auth_values": { "api_key": "test-secret" },
                    "client_connect_id": "push-events-tests",
                }))
                .unwrap(),
            )
            .expect("connected");
        let session = harness
            .engine
            .create_session(
                serde_json::from_value(serde_json::json!({
                    "agent": "default",
                    "model": { "model": "openai/gpt-5-mini", "variant": null },
                }))
                .unwrap(),
            )
            .expect("a session")
            .session_id;
        let hook = harness
            .engine
            .create_webhook(WebhookCreateParams::new(WebhookTarget::Root(session)))
            .await
            .expect("created")
            .webhook
            .path;
        Self {
            harness,
            running,
            token,
            session,
            hook,
        }
    }

    fn port(&self) -> u16 {
        self.running.address().port()
    }

    /// A webhook post: an event in the session.
    async fn post(&self) {
        let accepted = request(self.port(), "POST", &self.hook, "{}").await;
        assert_eq!(accepted.status, 202, "{}", accepted.body);
    }

    /// The route for `session`, with a ticket the daemon's own token made
    /// valid for ten minutes, and `extra` query members.
    async fn fetch(&self, session: SessionId, extra: &str) -> Answer {
        let (ticket, expires) = issue(&self.token, session, Timestamp::now());
        self.fetch_with(session, &ticket, &expires, extra).await
    }

    async fn fetch_with(
        &self,
        session: SessionId,
        ticket: &str,
        expires: &str,
        extra: &str,
    ) -> Answer {
        request(
            self.port(),
            "GET",
            &format!("/push-events/{session}?ticket={ticket}&expires={expires}{extra}"),
            "",
        )
        .await
    }

    async fn stop(self) {
        self.harness.server.shutdown();
        self.running.wait().await;
        self.harness.engine.shutdown().await;
    }
}

fn json(answer: &Answer) -> serde_json::Value {
    serde_json::from_str(&answer.body).unwrap_or_else(|error| panic!("{error}: {}", answer.body))
}

/// The seq and timestamp of the newest event an answer holds.
fn newest(answer: &serde_json::Value) -> (u64, String) {
    let last = answer["events"].as_array().unwrap().last().unwrap();
    (
        last["seq"].as_u64().unwrap(),
        last["timestamp"].as_str().unwrap().to_owned(),
    )
}

/// A valid ticket reads the session's display view: a tail without a
/// cursor, only what follows it with one, and neither leaves a live tail
/// behind.
#[tokio::test]
async fn a_ticket_reads_the_tail_and_then_the_events_after_a_cursor() {
    let daemon = Daemon::start().await;
    daemon.post().await;

    let tail = daemon.fetch(daemon.session, "").await;
    assert_eq!(tail.status, 200, "{}", tail.body);
    assert!(tail.head.contains("access-control-allow-origin: *"));
    assert!(tail.head.contains("cache-control: no-store"));
    assert!(tail.head.contains("referrer-policy: no-referrer"));
    assert!(!tail.head.contains("access-control-allow-credentials"));
    let tail = json(&tail);
    assert!(tail["window"].is_object(), "a tail answer: {tail}");
    assert!(!tail["events"].as_array().unwrap().is_empty());
    let (cursor, timestamp) = newest(&tail);

    daemon.post().await;
    let resumed = daemon
        .fetch(
            daemon.session,
            &format!("&cursor={cursor}&cursor_timestamp={timestamp}"),
        )
        .await;
    assert_eq!(resumed.status, 200, "{}", resumed.body);
    let resumed = json(&resumed);
    assert!(
        resumed["window"].is_null(),
        "resumed, not a tail: {resumed}"
    );
    let events = resumed["events"].as_array().unwrap();
    assert!(!events.is_empty());
    assert!(
        events
            .iter()
            .all(|event| event["seq"].as_u64().unwrap() > cursor)
    );

    // A cursor whose event is another than the one the caller saw.
    let stale = daemon
        .fetch(
            daemon.session,
            &format!("&cursor={cursor}&cursor_timestamp=2001-01-01T00:00:00Z"),
        )
        .await;
    assert_eq!(json(&stale)["stale_cursor"], true);

    assert!(!daemon.harness.engine.has_live_tail(daemon.session));
    daemon.stop().await;
}

/// Everything but a ticket that is this session's, this token's, and not
/// expired is the same 404, which says nothing of why.
#[tokio::test]
async fn every_other_ticket_is_the_same_404() {
    let daemon = Daemon::start().await;
    daemon.post().await;
    let session = daemon.session;
    let other = SessionId::new_v7();
    let now = Timestamp::now();
    let (good, expires) = issue(&daemon.token, session, now);
    assert_eq!(
        daemon.fetch_with(session, &good, &expires, "").await.status,
        200
    );

    let past = Timestamp::from_second(now.as_second() - 2 * super::TICKET_SECONDS).unwrap();
    let (expired, past_expires) = issue(&daemon.token, session, past);
    let rotated = crate::generate_token().unwrap();
    let (after_rotation, rotated_expires) = issue(&rotated, session, now);
    let (for_other, other_expires) = issue(&daemon.token, other, now);
    // A longer expiry than the ticket was made for.
    let later = Timestamp::from_second(now.as_second() + 10 * super::TICKET_SECONDS)
        .unwrap()
        .to_string();
    let refused = [
        ("an expired ticket", expired, past_expires),
        (
            "a wrong ticket",
            "AAAAAAAAAAAAAAAAAAAAAA".to_owned(),
            expires.clone(),
        ),
        ("no ticket", String::new(), expires.clone()),
        ("a rotated token", after_rotation, rotated_expires),
        ("another session's ticket", for_other, other_expires),
        ("a stretched expiry", good.clone(), later),
        (
            "an unparsable expiry",
            ticket(&daemon.token, session, "soon"),
            "soon".into(),
        ),
    ];
    let mut bodies = Vec::new();
    for (what, ticket, expires) in refused {
        let answer = daemon.fetch_with(session, &ticket, &expires, "").await;
        assert_eq!(answer.status, 404, "{what}");
        bodies.push((answer.body, answer.head.contains("cache-control: no-store")));
    }
    assert!(
        bodies.iter().all(|body| body == &bodies[0] && body.1),
        "{bodies:?}"
    );

    // The ticket is one session's: another session's path is refused even
    // when that session exists.
    let answer = daemon.fetch_with(other, &good, &expires, "").await;
    assert_eq!(answer.status, 404);
    // A valid ticket for a session the daemon does not have (deleted, or
    // never made) is the same 404.
    let (gone_ticket, gone_expires) = issue(&daemon.token, other, now);
    let answer = daemon
        .fetch_with(other, &gone_ticket, &gone_expires, "")
        .await;
    assert_eq!(answer.status, 404);
    assert_eq!(answer.body, bodies[0].0);
    // Only GET; a path that is no session.
    let post = request(
        daemon.port(),
        "POST",
        &format!("/push-events/{session}?ticket={good}&expires={expires}"),
        "{}",
    )
    .await;
    assert_eq!(post.status, 404);
    let junk = request(daemon.port(), "GET", "/push-events/nonsense", "").await;
    assert_eq!(junk.status, 404);
    daemon.stop().await;
}

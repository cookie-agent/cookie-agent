//! A session watched for long drops its oldest runs while the view follows
//! its tail, and scrolling up reads them again.

use std::sync::{Arc, Mutex};

use cookie_agent_protocol::{
    AttemptId, EventPayload, EventsView, PageHeader, RunId, RunOutcome, SessionId, StoredEvent,
    display_view,
};
use cookie_agent_protocol_transport::{ClientDelivery, ReplayHistory};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::support::*;
use crate::ui::app::App;

const WIDTH: u16 = 100;
const HEIGHT: u16 = 40;

/// The run `index` of `session`, after sequence `seq`.
fn run(session: SessionId, seq: u64, index: usize) -> Vec<StoredEvent> {
    let run = RunId::new_v7();
    let attempt = AttemptId::new_v7();
    let mut events = vec![
        run_started_with_suffix(session, seq + 1, run, vec![resolved_model(None)]),
        user_input(session, seq + 2, run, &format!("question {index}")),
        attempt_started(session, seq + 3, run, attempt, None),
        turn_committed(
            session,
            seq + 4,
            run,
            attempt,
            seq + 4,
            vec![text_part(&format!("answer {index}\n\nand more of it"))],
            Vec::new(),
            None,
        ),
        event(
            session,
            seq + 5,
            run,
            EventPayload::run_finished(RunOutcome::completed(None)),
        ),
    ];
    for event in &mut events {
        event.timestamp =
            jiff::Timestamp::from_second(1_000 + i64::try_from(event.seq).unwrap()).unwrap();
    }
    events
}

/// An app that watches a session from its start, and the session's log,
/// which its daemon pages.
struct Watched {
    app: App,
    session: SessionId,
    log: Arc<Mutex<Vec<Arc<StoredEvent>>>>,
    runs: usize,
}

impl Watched {
    async fn new() -> Self {
        let session = SessionId::new_v7();
        let created = session_created(session, 1);
        let log = Arc::new(Mutex::new(vec![Arc::new(created.clone())]));
        let paged = log.clone();
        let (client, _) = answering_client(move |method, params| {
            if method != cookie_agent_protocol::EVENT_PAGE_METHOD {
                return Err(serde_json::json!({"code": -32601, "message": "not here"}));
            }
            let log = paged.lock().unwrap();
            let before = params["before"].as_u64().unwrap();
            let page = display_view::older_page(&log, before, EventsView::Display, 64 * 1024);
            assert_eq!(params["header"], serde_json::json!(PageHeader::Delta));
            let end = log.partition_point(|event| event.seq < before);
            Ok(serde_json::json!({
                "events": page.events,
                "header": display_view::header_delta(
                    &display_view::state_events(&log[..end]),
                    page.header,
                ),
                "older_cursor": page.older_cursor,
                "cut": page.cut,
            }))
        });
        let mut app = test_app().await;
        app.client = client;
        app.selected = Some(session);
        app.tree_root = Some(session);
        for delivery in [
            ClientDelivery::ReplayStart {
                session_id: session,
                generation: 0,
                final_seq: 1,
                rebuild: true,
                history: Some(Box::new(ReplayHistory {
                    window: Some(Default::default()),
                    cut: Vec::new(),
                })),
            },
            ClientDelivery::ReplayEvent {
                session_id: session,
                generation: 0,
                final_seq: 1,
                event: Box::new(created),
            },
            ClientDelivery::ReplayEnd {
                session_id: session,
                generation: 0,
                final_seq: 1,
            },
        ] {
            app.handle_delivery(delivery).await;
        }
        Self {
            app,
            session,
            log,
            runs: 0,
        }
    }

    /// Runs once more; whether the session then has history not loaded.
    async fn run(&mut self) -> bool {
        let seq = self.log.lock().unwrap().last().unwrap().seq;
        self.runs += 1;
        for event in run(self.session, seq, self.runs) {
            self.log.lock().unwrap().push(Arc::new(event.clone()));
            self.app.handle_delivery(live_event(event)).await;
        }
        self.app.store.next_history(self.session).is_some()
    }

    /// Opens the find bar, or closes it.
    async fn find(&mut self) {
        self.app
            .handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL))
            .await;
    }

    fn rows(&mut self) -> Vec<String> {
        conversation_rows(&mut self.app, WIDTH, HEIGHT)
    }
}

#[tokio::test]
async fn a_watched_session_drops_its_oldest_runs_at_the_tail_and_reads_them_back() {
    let mut watched = Watched::new().await;
    // Searching keeps everything, however long the session gets.
    watched.find().await;
    for _ in 0..850 {
        assert!(!watched.run().await);
    }
    watched.find().await;
    watched.rows();

    // So does a view scrolled up, and a selection.
    let session = watched.session;
    let lines = watched.app.layout_cache.layout.lines.len();
    watched.app.conversation_scroll.up(5);
    watched.rows();
    assert!(!watched.run().await);
    watched.app.conversation_scroll.bottom();
    watched.app.selection = Some(crate::ui::app::TextSelection::Conversation {
        anchor: (0, 0),
        head: (1, 0),
    });
    assert!(!watched.run().await);
    watched.app.selection = None;

    // At the tail the oldest runs go, and nothing on screen moves.
    let before = watched.rows();
    watched.app.trim_watched(session);
    assert!(watched.app.store.next_history(session).is_some());
    assert_eq!(watched.rows(), before);
    assert!(watched.app.conversation_scroll.following);
    let kept = watched.app.layout_cache.layout.lines.len();
    assert!(kept < lines * 2 / 3, "{kept} of {lines} lines");
    watched.run().await;

    // Scrolled to the top, the runs dropped are read again above the row
    // the user was at.
    watched.app.conversation_scroll.scroll_to(0);
    watched.rows();
    watched.app.load_history_in_view();
    let update = watched.app.rpc_updates_rx.recv().await.unwrap();
    let first = |watched: &mut Watched| {
        watched
            .rows()
            .iter()
            .find(|row| row.contains("question"))
            .cloned()
    };
    let read = first(&mut watched);
    assert!(read.is_some());
    watched.app.handle_rpc_update(update);
    assert_eq!(first(&mut watched), read);
    assert!(!watched.app.conversation_scroll.following);
    assert!(watched.app.layout_cache.layout.lines.len() > kept);

    // Scrolled up, it keeps them.
    let state = &watched.app.store.sessions[&session];
    let rows = state.transcript.len();
    watched.run().await;
    assert!(watched.app.store.sessions[&session].transcript.len() > rows);
}

/// Another root out of view is trimmed too, unless it was left scrolled up.
#[tokio::test]
async fn a_root_out_of_view_is_trimmed_unless_left_scrolled_up() {
    for scrolled in [false, true] {
        let mut watched = Watched::new().await;
        for _ in 0..30 {
            watched.run().await;
        }
        watched.rows();
        if scrolled {
            watched.app.conversation_scroll.up(5);
            watched.rows();
        }
        let other = SessionId::new_v7();
        watched
            .app
            .store
            .sessions
            .insert(other, tall_transcript_state(300));
        watched.app.set_selected_session(other);
        let mut trimmed = false;
        for _ in 0..800 {
            trimmed |= watched.run().await;
        }
        assert_eq!(trimmed, !scrolled);
    }
}

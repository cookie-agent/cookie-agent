use std::sync::Arc;

use cookie_agent_protocol::{
    EventsView, StoredEvent,
    display_view::{self, Window},
};
use cookie_agent_protocol_transport::{ClientDelivery, EventsPage, ReplayHistory, ReplayWindow};

use super::*;
use crate::{DeliveryOutcome, reduce::reduce_session_events};

/// The `coding` golden history: three runs with tool calls, approvals, a
/// compaction, and a 66 KB tool result at seq 36.
const CODING: &str = include_str!(
    "../../engine/tests/fixtures/history/1/coding/01a152fa-2785-7822-b056-5a3ad818855f/events.jsonl"
);

#[path = "../../../test-support/goal_history.rs"]
mod goal_history;

fn log(text: &str) -> Vec<Arc<StoredEvent>> {
    text.lines()
        .map(|line| Arc::new(serde_json::from_str(line).unwrap()))
        .collect()
}

/// Opens `events`' session as a newest-first replay of `window` delivers it.
fn open(store: &mut StateStore, events: &[Arc<StoredEvent>], window: Window) -> SessionId {
    let session_id = events[0].session_id;
    for delivery in window_deliveries(session_id, window) {
        assert_eq!(store.apply_delivery(delivery), DeliveryOutcome::Applied);
    }
    session_id
}

fn window_deliveries(session_id: SessionId, window: Window) -> Vec<ClientDelivery> {
    window_deliveries_in(session_id, 0, window)
}

fn window_deliveries_in(
    session_id: SessionId,
    generation: u64,
    window: Window,
) -> Vec<ClientDelivery> {
    let final_seq = window.events.last().unwrap().seq;
    let mut deliveries = vec![ClientDelivery::ReplayStart {
        session_id,
        generation,
        final_seq,
        rebuild: true,
        history: Some(Box::new(ReplayHistory {
            window: Some(ReplayWindow {
                header: window
                    .header
                    .iter()
                    .map(|event| (**event).clone())
                    .collect(),
                older_cursor: window.older_cursor,
                gap: window.gap,
            }),
            cut: window.cut.clone(),
        })),
    }];
    deliveries.extend(
        window
            .events
            .iter()
            .map(|event| ClientDelivery::ReplayEvent {
                session_id,
                generation,
                final_seq,
                event: Box::new((**event).clone()),
            }),
    );
    deliveries.push(ClientDelivery::ReplayEnd {
        session_id,
        generation,
        final_seq,
    });
    deliveries
}

/// What the client folds of an answer that continues a held session: the
/// events after its cursor, in the display view, as a resume the daemon
/// answered with events is delivered (not a rebuild, no window).
fn catch_up_deliveries(session_id: SessionId, after: &[Arc<StoredEvent>]) -> Vec<ClientDelivery> {
    let (events, cut) = display_view::display_events(after, true);
    let final_seq = events.last().unwrap().seq;
    let mut deliveries = vec![ClientDelivery::ReplayStart {
        session_id,
        generation: 0,
        final_seq,
        rebuild: false,
        history: Some(Box::new(ReplayHistory { window: None, cut })),
    }];
    deliveries.extend(events.iter().map(|event| ClientDelivery::ReplayEvent {
        session_id,
        generation: 0,
        final_seq,
        event: Box::new((**event).clone()),
    }));
    deliveries.push(ClientDelivery::ReplayEnd {
        session_id,
        generation: 0,
        final_seq,
    });
    deliveries
}

/// The daemon's answer to `params` from `events`.
fn page(events: &[Arc<StoredEvent>], params: &EventsPageParams, budget: usize) -> EventsPage {
    let before = params.before;
    let page = display_view::older_page(events, before, EventsView::Display, budget);
    let header = match params.header {
        PageHeader::Full => page.header,
        PageHeader::None => Vec::new(),
        PageHeader::Delta => display_view::header_delta(
            &display_view::state_events(
                &events[..events.partition_point(|event| event.seq < before)],
            ),
            page.header,
        ),
    };
    EventsPage {
        events: page
            .events
            .iter()
            .map(|event| (**event).clone().into())
            .collect(),
        header: header.iter().map(|event| (**event).clone()).collect(),
        header_kind: params.header,
        older_cursor: page.older_cursor,
        cut: page.cut,
    }
}

/// Reads the history `before` stands for from `events`, as the daemon
/// answers `event.page`.
fn load(
    store: &mut StateStore,
    events: &[Arc<StoredEvent>],
    session_id: SessionId,
    before: u64,
    budget: usize,
) {
    let (params, request) = store
        .request_history(session_id, before, TranscriptMode::Full)
        .expect("the history is not loaded");
    assert_eq!(params.before, before);
    let page = page(events, &params, budget);
    assert!(
        store.apply_history_page(request, Ok(page)),
        "the page went in"
    );
}

/// Loads every page of history the transcript leaves out.
fn load_all(
    store: &mut StateStore,
    events: &[Arc<StoredEvent>],
    session_id: SessionId,
    budget: usize,
) {
    let mut pages = 0;
    while let Some(before) = store.next_history(session_id) {
        load(store, events, session_id, before, budget);
        pages += 1;
        assert!(pages < events.len(), "loading makes progress");
    }
}

/// What the transcript shows, without row ids: each row's debug form.
fn rows(state: &SessionState) -> Vec<String> {
    state
        .transcript
        .iter()
        .filter(|item| !matches!(item, TranscriptItem::History { .. }))
        .map(|item| {
            let text = format!("{item:?}");
            // Ids differ between folds; what the rows hold does not.
            let mut kept = String::new();
            let mut rest = text.as_str();
            while let Some(at) = rest.find("id: ") {
                kept.push_str(&rest[..at]);
                rest = &rest[at + 4..];
                rest = rest.trim_start_matches(|c: char| c.is_ascii_digit());
            }
            kept.push_str(rest);
            kept
        })
        .collect()
}

/// The state a session's settings leave, which a window's header must
/// carry.
fn settings(state: &SessionState) -> String {
    format!(
        "{:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?}",
        state.created_at,
        state.system_prompt,
        state.run_agent,
        state.active_run,
        state.model_tools,
        state.settings,
        state.runtime_attachments,
        state.goal,
        state.acp.commands,
        state.acp.options,
        state.held,
        state.queued_inputs,
        state.deferred_tool_groups,
    )
}

#[test]
fn a_window_folds_to_the_settings_a_full_replay_reaches() {
    for events in [log(CODING), goal_history::golden_delegation_events()] {
        let full = reduce_session_events(events[0].session_id, 0, &events);
        for budget in [8 * 1024, 24 * 1024, 64 * 1024] {
            let mut store = StateStore::default();
            let window = display_view::tail_window(&events, EventsView::Display, budget);
            let session_id = open(&mut store, &events, window);
            let state = &store.sessions[&session_id];
            assert_eq!(settings(state), settings(&full), "budget {budget}");
            assert_eq!(state.last_seq, events.last().unwrap().seq);
        }
    }
}

/// `events`' session as its listing gives it, with `model` its settings'
/// model.
fn listed(events: &[Arc<StoredEvent>], model: &str) -> cookie_agent_protocol::SessionMeta {
    let selection = |model: &str| serde_json::json!({"agent": "primary", "model": {"model": model, "variant": null}});
    serde_json::from_value(serde_json::json!({
        "session_id": events[0].session_id,
        "origin": {"type": "root"},
        "short_id": "listed",
        "cwd_identity": "/w",
        "title": null,
        "last_agent_activity": null,
        "creation_selection": selection("custom.local/created"),
        "settings": {
            "model": {"selection": selection(model)},
            "tool_exposure": {"tool_groups": [{"selector": "mcp:docs", "state": "off"}]},
        },
        "runtime_revision": format!("sha256:{}", "1".repeat(64)),
        "catalog_revision": format!("sha256:{}", "2".repeat(64)),
        "provider_state_revision": format!("sha256:{}", "3".repeat(64)),
        "model_revision": format!("sha256:{}", "4".repeat(64)),
        "agent_revision": format!("sha256:{}", "5".repeat(64)),
        "recipe_registry_revision": format!("sha256:{}", "6".repeat(64)),
        "manifest_revision": format!("sha256:{}", "7".repeat(64)),
        "title_updated_seq": 0,
        "last_event_seq": 1,
        "last_activity": "2026-12-22T00:00:00Z",
        "status": "idle",
        "skipped_events": [],
    }))
    .expect("session meta")
}

/// A session's model and tool exposure come from its listing, not its
/// events: a projection built anew by a replay or an older page keeps them,
/// and a listing that moves the model says so (`docs/site/specs/session-setup.md`
/// phase 4).
#[test]
fn a_projection_shows_its_listings_settings_through_replays_and_pages() {
    let events = log(CODING);
    let mut store = StateStore::default();
    assert!(
        !store.note_session_meta(&listed(&events, "custom.local/picked")),
        "the first listing moves nothing"
    );
    let window = display_view::tail_window(&events, EventsView::Display, 8 * 1024);
    let session_id = open(&mut store, &events, window);
    let model = |store: &StateStore| {
        let state = &store.sessions[&session_id];
        (
            state.current_model().map(|model| model.model.to_string()),
            crate::exposure::groups_off(&state.settings.tool_exposure),
        )
    };
    assert_eq!(model(&store), (Some("custom.local/picked".into()), 1));
    load_all(&mut store, &events, session_id, 8 * 1024);
    assert_eq!(model(&store), (Some("custom.local/picked".into()), 1));
    assert!(!store.note_session_meta(&listed(&events, "custom.local/picked")));
    assert!(store.note_session_meta(&listed(&events, "custom.local/other")));
    assert_eq!(model(&store), (Some("custom.local/other".into()), 1));
    // With no model of its own the session runs on its creation selection.
    let mut created = listed(&events, "custom.local/other");
    created.settings.model = None;
    assert!(store.note_session_meta(&created));
    assert_eq!(model(&store).0.as_deref(), Some("custom.local/created"));
}

#[test]
fn loading_every_page_shows_what_the_whole_display_view_shows() {
    for events in [log(CODING), goal_history::golden_delegation_events()] {
        let (whole, _) = display_view::display_events(&events, true);
        let expected = reduce_session_events(events[0].session_id, 0, &whole);
        let mut store = StateStore::default();
        let window = display_view::tail_window(&events, EventsView::Display, 8 * 1024);
        let session_id = open(&mut store, &events, window);
        assert!(store.next_history(session_id).is_some());
        load_all(&mut store, &events, session_id, 8 * 1024);
        let state = &store.sessions[&session_id];
        assert_eq!(state.history, HistoryState::default());
        assert!(
            !state
                .transcript
                .iter()
                .any(|item| matches!(item, TranscriptItem::History { .. }))
        );
        // Each page keeps only its own last published tools, which no row
        // shows.
        assert_eq!(rows(state), rows(&expected));
        assert_eq!(settings(state), settings(&expected));
    }
}

#[test]
fn rows_already_shown_keep_their_ids_when_older_history_arrives() {
    // Pages this small start at model attempts inside a run, so a reply
    // shown in part starts again in the page before it: that reply is the
    // one row a page may give a new id.
    for events in [log(CODING), goal_history::golden_delegation_events()] {
        let budget = 2 * 1024;
        let mut store = StateStore::default();
        let window = display_view::tail_window(&events, EventsView::Display, budget);
        let session_id = open(&mut store, &events, window);
        let ids = |store: &StateStore| {
            store.sessions[&session_id]
                .transcript
                .iter()
                .filter(|item| !matches!(item, TranscriptItem::History { .. }))
                .map(TranscriptItem::id)
                .collect::<Vec<_>>()
        };
        let mut pages = 0;
        while let Some(older) = store.next_history(session_id) {
            let before = ids(&store);
            load(&mut store, &events, session_id, older, budget);
            let after = ids(&store);
            let lost = before.iter().filter(|id| !after.contains(id)).count();
            assert!(
                lost <= 1,
                "page {pages} renumbered {lost} rows:\n{before:?}\n{after:?}"
            );
            pages += 1;
        }
        assert!(pages > 3, "{pages} pages");
    }
}

/// A page of older history leaves the revision of every call it did not
/// change, so the page draws none of their rows again
/// (`docs/site/specs/web-transcript-virtualization.md`).
#[test]
fn calls_already_shown_keep_their_revisions_when_older_history_arrives() {
    let events = log(CODING);
    let budget = 8 * 1024;
    let mut store = StateStore::default();
    let window = display_view::tail_window(&events, EventsView::Display, budget);
    let session_id = open(&mut store, &events, window);
    let mut pages = 0;
    let mut kept = 0;
    while let Some(older) = store.next_history(session_id) {
        let before = store.sessions[&session_id].tools.clone();
        load(&mut store, &events, session_id, older, budget);
        let after = &store.sessions[&session_id].tools;
        for (call, tool) in &before {
            let now = &after[call];
            // Only a call the page changed (its run's start arrived) is new.
            assert_eq!(
                now.revision == tool.revision,
                now.shows_as(tool),
                "page {pages}: {call}"
            );
            kept += usize::from(now.revision == tool.revision);
        }
        pages += 1;
    }
    assert!(pages > 0 && kept > 0, "{pages} pages, {kept} kept");
}

#[test]
fn a_gap_shows_a_row_and_closes_when_its_events_arrive() {
    let events = log(CODING);
    let last_run = events
        .iter()
        .rposition(|event| {
            matches!(
                event.payload,
                EventPayload::RunStarted { .. } | EventPayload::UserInputSubmitted { .. }
            )
        })
        .unwrap();
    let (run, _) = display_view::display_events(&events[last_run..], true);
    let run_bytes = serde_json::to_vec(&run).unwrap().len();
    let mut store = StateStore::default();
    let window = display_view::tail_window(&events, EventsView::Display, run_bytes / 3);
    let gap = window.gap.expect("the newest run does not fit");
    let session_id = open(&mut store, &events, window);
    let state = &store.sessions[&session_id];
    assert_eq!(state.history.gap, Some(gap));
    assert!(state.transcript.iter().any(|item| matches!(
        item,
        TranscriptItem::History { before, skipped: Some(_), .. } if *before == gap.before_seq
    )));
    assert_eq!(store.next_history(session_id), Some(gap.before_seq));
    while store.sessions[&session_id].history.gap.is_some() {
        let before = store.next_history(session_id).unwrap();
        load(&mut store, &events, session_id, before, run_bytes / 3);
    }
    assert!(
        !store.sessions[&session_id]
            .transcript
            .iter()
            .any(|item| matches!(
                item,
                TranscriptItem::History {
                    skipped: Some(_),
                    ..
                }
            ))
    );
}

#[test]
fn a_page_nothing_waits_for_is_dropped_and_a_failed_one_shows() {
    let events = log(CODING);
    let mut store = StateStore::default();
    let window = display_view::tail_window(&events, EventsView::Display, 16 * 1024);
    let session_id = open(&mut store, &events, window);
    let before = store.next_history(session_id).unwrap();
    // Only one page at a time, and only for history the transcript lacks.
    assert!(
        store
            .request_history(session_id, before + 1, TranscriptMode::Full)
            .is_none()
    );
    let (_, request) = store
        .request_history(session_id, before, TranscriptMode::Full)
        .unwrap();
    assert!(
        store
            .request_history(session_id, before, TranscriptMode::Full)
            .is_none()
    );
    store.apply_history_page(request, Err("timed out".into()));
    store.refold(session_id);
    let state = &store.sessions[&session_id];
    assert_eq!(state.history.failed.as_deref(), Some("timed out"));
    assert_eq!(state.history.loading, None);
    let version = store.sessions[&session_id].version;
    store.apply_history_page(request, Err("late".into()));
    assert_eq!(store.sessions[&session_id].version, version);
    assert!(
        store
            .request_history(session_id, before, TranscriptMode::Full)
            .is_some()
    );
}

#[test]
fn only_the_page_a_read_waits_for_goes_in() {
    let events = log(CODING);
    let budget = 16 * 1024;
    let mut store = StateStore::default();
    let window = display_view::tail_window(&events, EventsView::Display, budget);
    let session_id = open(&mut store, &events, window);
    let before = store.next_history(session_id).unwrap();
    let (params, request) = store
        .request_history(session_id, before, TranscriptMode::Full)
        .unwrap();
    // A failure shows on the row; no rows go in.
    assert!(!store.apply_history_page(request, Err("timed out".into())));
    // Nothing waits for a page now.
    assert!(!store.apply_history_page(request, Ok(page(&events, &params, budget))));
    assert_eq!(
        store.sessions[&session_id].history.older_cursor,
        Some(before)
    );
    let (params, retry) = store
        .request_history(session_id, before, TranscriptMode::Full)
        .unwrap();
    // Nor for one of another session or for the previous try at this cursor.
    assert!(!store.apply_history_page(
        HistoryPageRead {
            session_id: SessionId::new_v7(),
            ..retry
        },
        Ok(page(&events, &params, budget))
    ));
    assert!(!store.apply_history_page(request, Ok(page(&events, &params, budget))));
    let request = retry;
    assert!(store.apply_history_page(request, Ok(page(&events, &params, budget))));
    assert_ne!(
        store.sessions[&session_id].history.older_cursor,
        Some(before)
    );
    // The same answer again is dropped.
    assert!(!store.apply_history_page(request, Ok(page(&events, &params, budget))));
}

#[test]
fn a_cut_result_is_read_whole_on_request() {
    let events = log(CODING);
    let mut store = StateStore::default();
    let window = display_view::tail_window(&events, EventsView::Display, usize::MAX / 2);
    let session_id = open(&mut store, &events, window);
    let whole = display_view::event_at(&events, 36).unwrap();
    let EventPayload::ToolCallTerminated { termination } = &whole.payload else {
        panic!("seq 36 is a tool result");
    };
    let call = termination.tool_call_id;
    let tool = &store.sessions[&session_id].tools[&call];
    let cut = tool.cut.clone().expect("the view cut it");
    assert_eq!(cut.seq, 36);
    assert_eq!(cut.state, CutState::Cut);
    let shown = tool.display.clone();

    let (params, request) = store.request_cut_result(session_id, call).expect("a read");
    assert_eq!(params.seq, 36);
    assert!(
        store.request_cut_result(session_id, call).is_none(),
        "one read at a time"
    );
    store.apply_cut_result(request, Err("closed".into()));
    assert_eq!(
        store.sessions[&session_id].tools[&call]
            .cut
            .as_ref()
            .map(|cut| &cut.state),
        Some(&CutState::Failed("closed".into()))
    );
    let (_, retry) = store
        .request_cut_result(session_id, call)
        .expect("tried again");
    store.apply_cut_result(request, Ok(Some((**whole).clone())));
    assert_eq!(
        cut_state(&store, session_id, call),
        Some(&CutState::Loading)
    );
    store.apply_cut_result(retry, Ok(Some((**whole).clone())));
    let tool = &store.sessions[&session_id].tools[&call];
    assert_eq!(tool.cut, None);
    assert_ne!(tool.display, shown);
    assert_eq!(tool.display, termination.result.as_ref().unwrap().display);
}

fn cut_state(store: &StateStore, session_id: SessionId, call: ToolCallId) -> Option<&CutState> {
    store.sessions[&session_id].tools[&call]
        .cut
        .as_ref()
        .map(|cut| &cut.state)
}

fn terminated_call(event: &StoredEvent) -> ToolCallId {
    let EventPayload::ToolCallTerminated { termination } = &event.payload else {
        panic!("seq {} is not a tool termination", event.seq);
    };
    termination.tool_call_id
}

#[test]
fn an_older_page_and_a_whole_result_can_finish_in_either_order() {
    let events = log(CODING);
    let events = &events[..events.partition_point(|event| event.seq <= 36)];
    let whole = display_view::event_at(events, 36).unwrap();
    let call = terminated_call(whole);
    let budget = 1000;
    for page_first in [true, false] {
        let mut store = StateStore::default();
        let window = display_view::tail_window(events, EventsView::Display, budget);
        let session = open(&mut store, events, window);
        let before = store.sessions[&session]
            .history
            .older_cursor
            .expect("older history");
        let (params, paging) = store
            .request_history(session, before, TranscriptMode::Full)
            .unwrap();
        let (_, reading) = store.request_cut_result(session, call).unwrap();
        let answer = page(events, &params, budget);
        if page_first {
            assert!(store.apply_history_page(paging, Ok(answer)));
            assert_eq!(cut_state(&store, session, call), Some(&CutState::Loading));
            assert!(store.request_cut_result(session, call).is_none());
            store.apply_cut_result(reading, Ok(Some((**whole).clone())));
        } else {
            store.apply_cut_result(reading, Ok(Some((**whole).clone())));
            let state = &store.sessions[&session];
            assert_eq!(state.history.loading, Some(before));
            assert!(state.transcript.iter().any(|item| matches!(item,
                TranscriptItem::History { before: row, older, loading: true, .. }
                if *row == before || *older == Some(before)
            )));
            assert!(
                store
                    .request_history(session, before, TranscriptMode::Full)
                    .is_none()
            );
            assert!(store.apply_history_page(paging, Ok(answer)));
        }
        assert_eq!(store.sessions[&session].history.loading, None);
        assert_ne!(store.sessions[&session].history.older_cursor, Some(before));
        assert_eq!(cut_state(&store, session, call), None);
    }
}

#[test]
fn independent_cut_reads_keep_their_states_and_require_the_requested_event() {
    let mut events = log(CODING);
    // Give the golden history a second long result without changing the fixture.
    let early = Arc::make_mut(&mut events[17]);
    assert_eq!(early.seq, 18);
    let EventPayload::ToolCallTerminated { termination } = &mut early.payload else {
        panic!("seq 18 is a tool result");
    };
    termination.result.as_mut().unwrap().output = "x".repeat(128 * 1024);
    let events = &events[..36];
    let early = &events[17];
    let late = &events[35];
    let (first, second) = (terminated_call(early), terminated_call(late));
    let window = display_view::tail_window(events, EventsView::Display, usize::MAX / 2);
    let mut store = StateStore::default();
    let session = open(&mut store, events, window);
    let (_, read_first) = store.request_cut_result(session, first).unwrap();
    let (_, read_second) = store.request_cut_result(session, second).unwrap();
    store.apply_cut_result(read_first, Ok(Some((**early).clone())));
    assert_eq!(cut_state(&store, session, first), None);
    assert_eq!(cut_state(&store, session, second), Some(&CutState::Loading));
    assert!(store.request_cut_result(session, second).is_none());

    let mut wrong_seq = (**late).clone();
    wrong_seq.seq += 1;
    store.apply_cut_result(read_second, Ok(Some(wrong_seq)));
    store.refold(session);
    assert_eq!(
        cut_state(&store, session, second),
        Some(&CutState::Failed(
            "the session no longer holds this result".into(),
        ))
    );
    let (_, retry) = store.request_cut_result(session, second).unwrap();
    store.apply_cut_result(retry, Ok(Some((**late).clone())));
    assert_eq!(cut_state(&store, session, second), None);
}

#[test]
fn replacing_a_window_rejects_old_answers_even_with_the_same_cursor_and_call() {
    let events = log(CODING);
    let events = &events[..36];
    let whole = &events[35];
    let call = terminated_call(whole);
    let budget = 1000;
    let window = || display_view::tail_window(events, EventsView::Display, budget);
    for reset in ["reset", "rewind", "staged replay", "forget"] {
        let mut store = StateStore::default();
        let session = open(&mut store, events, window());
        let before = store.sessions[&session].history.older_cursor.unwrap();
        let (params, old_page) = store
            .request_history(session, before, TranscriptMode::Full)
            .unwrap();
        let (_, old_cut) = store.request_cut_result(session, call).unwrap();
        let answer = || page(events, &params, budget);
        let deliveries = window_deliveries(session, window());
        let mut deliveries = deliveries.into_iter();
        if reset == "reset" {
            assert!(store.reset_session(session, 0));
        } else if reset == "forget" {
            store.forget_session(session);
            assert!(!store.holds_history(session));
        } else {
            if reset == "rewind" {
                store.rewind_session(session, 36);
            } else {
                assert_eq!(
                    store.apply_delivery(deliveries.next().unwrap()),
                    DeliveryOutcome::Applied
                );
            }
            // The old projection is still visible until replay commits.
            assert!(!store.apply_history_page(old_page, Ok(answer())));
            store.apply_cut_result(old_cut, Ok(Some((**whole).clone())));
            assert_eq!(store.sessions[&session].history.loading, None);
            assert_eq!(cut_state(&store, session, call), Some(&CutState::Cut));
            assert!(store.request_cut_result(session, call).is_none());
            assert!(
                store
                    .request_history(session, before, TranscriptMode::Full)
                    .is_none()
            );
        }
        for delivery in deliveries {
            assert_eq!(store.apply_delivery(delivery), DeliveryOutcome::Applied);
        }
        let (_, new_page) = store
            .request_history(session, before, TranscriptMode::Full)
            .unwrap();
        let (_, new_cut) = store.request_cut_result(session, call).unwrap();
        let version = store.sessions[&session].version;
        assert!(!store.apply_history_page(old_page, Ok(answer())));
        store.apply_cut_result(old_cut, Err("late failure".into()));
        store.apply_cut_result(old_cut, Ok(Some((**whole).clone())));
        assert_eq!(store.sessions[&session].version, version);
        assert_eq!(store.sessions[&session].history.loading, Some(before));
        assert_eq!(cut_state(&store, session, call), Some(&CutState::Loading));
        assert!(store.apply_history_page(new_page, Ok(answer())));
        store.apply_cut_result(new_cut, Ok(Some((**whole).clone())));
        assert_eq!(cut_state(&store, session, call), None);
    }
}

#[test]
fn live_events_after_a_window_survive_a_fold() {
    let events = log(CODING);
    let split = events.len() - 10;
    let mut store = StateStore::default();
    let window = display_view::tail_window(&events[..split], EventsView::Display, 16 * 1024);
    let session_id = open(&mut store, &events, window);
    for event in &events[split..] {
        assert!(store.apply_event((**event).clone()));
    }
    let live = rows(&store.sessions[&session_id]);
    let older = store.next_history(session_id).unwrap();
    load(&mut store, &events, session_id, older, 16 * 1024);
    let folded = rows(&store.sessions[&session_id]);
    assert!(folded.ends_with(&live[live.len() - 10..]));
    assert_eq!(
        store.sessions[&session_id].last_seq,
        events.last().unwrap().seq
    );
}

/// A session folded from a tail answer, then read on from its cursor, ends
/// as one read whole from a fresh tail does: when the events after the cursor
/// fit the budget the answer continues it, and when they do not the answer is
/// a tail, which replaces it.
#[test]
fn a_session_read_on_from_its_cursor_ends_as_one_read_whole_from_a_tail() {
    let events = log(CODING);
    let split = events.len() - 10;
    let budget = 1 << 20;
    let whole = display_view::tail_window(&events, EventsView::Display, budget);
    let mut fresh = StateStore::default();
    let session_id = open(&mut fresh, &events, whole);
    let expected = &fresh.sessions[&session_id];

    // The events after the cursor fit: the held view continues.
    let mut resumed = StateStore::default();
    let kept = display_view::tail_window(&events[..split], EventsView::Display, budget);
    open(&mut resumed, &events, kept);
    for delivery in catch_up_deliveries(session_id, &events[split..]) {
        assert_eq!(resumed.apply_delivery(delivery), DeliveryOutcome::Applied);
    }
    let state = &resumed.sessions[&session_id];
    assert_eq!(rows(state), rows(expected));
    assert_eq!(settings(state), settings(expected));
    assert_eq!(state.last_seq, expected.last_seq);

    // They do not: the answer is a tail, a rebuild of the next generation.
    let small = 16 * 1024;
    let mut replaced = StateStore::default();
    let kept = display_view::tail_window(&events[..split], EventsView::Display, small);
    open(&mut replaced, &events, kept);
    let tail = display_view::tail_window(&events, EventsView::Display, small);
    let mut direct = StateStore::default();
    open(&mut direct, &events, tail.clone());
    for delivery in window_deliveries_in(session_id, 1, tail) {
        assert_eq!(replaced.apply_delivery(delivery), DeliveryOutcome::Applied);
    }
    let state = &replaced.sessions[&session_id];
    let expected = &direct.sessions[&session_id];
    assert_eq!(rows(state), rows(expected));
    assert_eq!(settings(state), settings(expected));
    assert_eq!(state.last_seq, expected.last_seq);
    assert_eq!(
        replaced.next_history(session_id),
        direct.next_history(session_id),
        "older history is read from where the new window starts"
    );
}

#[test]
fn blank_text_is_hidden_live_and_on_reload_without_moving_part_indices() {
    use cookie_agent_protocol::{
        AttachSource, AttachTag, AttachmentOutcome, AttemptId, ModelCallId, PersistedAssistantPart,
        SafeCode, Sha256Digest,
    };

    let session_id = SessionId::new_v7();
    let run = cookie_agent_protocol::RunId::new_v7();
    for substantive in [false, true] {
        let mut live = StateStore::default();
        let attempt = AttemptId::new_v7();
        let event = |seq, payload| StoredEvent {
            engine_version: None,
            origin: None,
            session_id,
            run_id: Some(run),
            seq,
            timestamp: jiff::Timestamp::UNIX_EPOCH,
            payload,
        };
        let delta = |store: &mut StateStore, after_seq, payload| {
            store.apply_transient_for_generation(
                TransientEvent {
                    session_id,
                    run_id: Some(run),
                    after_seq,
                    timestamp: jiff::Timestamp::UNIX_EPOCH,
                    payload,
                },
                0,
            );
        };
        let text_delta = |text: &str| EventPayload::TextDelta {
            attempt_id: attempt,
            text: text.into(),
        };
        let mut commit = crate::tests::committed_turn(1);
        let EventPayload::ModelTurnCommitted {
            attempt_id,
            turn,
            resolved_model,
            ..
        } = &mut commit
        else {
            unreachable!();
        };
        *attempt_id = attempt;
        let mut events = vec![event(
            1,
            EventPayload::ModelAttemptStarted {
                attempt_id: attempt,
                attempt_ordinal: 1,
                fallback_index: 0,
                retry_ordinal: 0,
                resolved_model: resolved_model.clone(),
                prompt_fingerprint: Sha256Digest::new("a".repeat(64)).unwrap(),
            },
        )];
        assert!(live.apply_event(events[0].clone()));
        let blank = "\n\u{2003}";
        let reply = "\n\u{2003}reply\t ";
        let text = |text: &str| PersistedAssistantPart::Text {
            text: text.into(),
            metadata: None,
        };
        fn children(state: &SessionState) -> Option<(u64, &[crate::AssistantChild])> {
            state.transcript.iter().find_map(|item| match item {
                TranscriptItem::Assistant { id, children, .. } => Some((*id, children.as_slice())),
                _ => None,
            })
        }
        let version = live.sessions[&session_id].version;
        delta(&mut live, 1, text_delta(blank));
        let state = &live.sessions[&session_id];
        assert!(children(state).unwrap().1.is_empty());
        assert!(state.pending_attempt.is_none());
        assert_ne!(state.version, version, "leaving request-pending is visible");
        if substantive {
            delta(&mut live, 1, text_delta("reply"));
            delta(&mut live, 1, text_delta("\t "));
            assert!(matches!(children(&live.sessions[&session_id]).unwrap().1,
                [crate::AssistantChild::Text { markdown, .. }] if markdown.as_str() == reply));
            delta(
                &mut live,
                1,
                EventPayload::ReasoningDelta {
                    attempt_id: attempt,
                    text: "thinking".into(),
                },
            );
            delta(&mut live, 1, text_delta(blank));
        }
        let (_, visible) = children(&live.sessions[&session_id]).unwrap();
        assert_eq!(visible.len(), if substantive { 2 } else { 0 });
        if substantive {
            turn.content = vec![
                text(reply),
                PersistedAssistantPart::Reasoning {
                    text: "thinking".into(),
                    metadata: None,
                },
                text(blank),
                PersistedAssistantPart::ToolCall {
                    id: ModelCallId::new("call").unwrap(),
                    provider_item_id: None,
                    name: SafeCode::new("read").unwrap(),
                    input: serde_json::json!({}),
                    raw_input: None,
                    metadata: None,
                },
                text("  <attach src=\"report.html\"/>\n"),
            ];
        } else {
            turn.content = vec![text(blank), text("")];
        }
        events.push(event(2, commit));
        if substantive {
            events.push(event(
                3,
                EventPayload::AssistantAttachment {
                    model_turn_seq: 1,
                    content_index: 4,
                    ordinal: 0,
                    tag: AttachTag {
                        source: AttachSource::Path {
                            path: "report.html".into(),
                            machine: None,
                            main: None,
                        },
                        title: None,
                    },
                    outcome: AttachmentOutcome::PendingApproval,
                },
            ));
        }
        events.push(event(
            events.len() as u64 + 1,
            EventPayload::RunFinished {
                outcome: cookie_agent_protocol::RunOutcome::Completed {
                    final_text: Some(if substantive { reply } else { blank }.into()),
                    silent: false,
                }
                .into(),
            },
        ));
        for event in &events[1..] {
            assert!(live.apply_event(event.clone()));
        }

        // Check raw durable events and a daemon display-view replay from their
        // serialized log, not just commits applied to a live session.
        let jsonl = events
            .iter()
            .map(|event| serde_json::to_string(event).unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        let persisted = log(&jsonl);
        let raw = reduce_session_events(session_id, 0, &persisted);
        let mut replayed = StateStore::default();
        open(
            &mut replayed,
            &persisted,
            display_view::tail_window(&persisted, EventsView::Display, 16 * 1024),
        );
        for state in [
            &live.sessions[&session_id],
            &raw,
            &replayed.sessions[&session_id],
        ] {
            use crate::{
                AssistantChild,
                transcript_mode::{ChildFold, ItemFold},
            };
            if substantive {
                let (item_id, visible) = children(state).unwrap();
                let [
                    AssistantChild::Text {
                        id: first,
                        markdown,
                        ..
                    },
                    AssistantChild::Thinking { .. },
                    AssistantChild::CommittedTool {
                        content_index: 3, ..
                    },
                    AssistantChild::Text { id: attached, .. },
                ] = visible
                else {
                    panic!("wrong visible children: {visible:?}");
                };
                assert_eq!(markdown.as_str(), reply);
                assert_eq!(state.text_part(*first), Some((1, 0)));
                assert_eq!(state.text_part(*attached), Some((1, 4)));
                assert!(state.attachments_of(*attached).unwrap().contains_key(&0));
                let plan = state.fold_plan();
                let Some(ItemFold::Block(block)) = plan.get(item_id) else {
                    panic!("reduced block")
                };
                assert_eq!(block.children.len(), 4);
                assert_eq!(block.children[3], ChildFold::Shown);
            } else {
                assert!(
                    children(state).is_none(),
                    "blank-only turn left a reply header"
                );
            }
        }
    }
}

/// Held live state keeps only the newest value of each: a call's
/// presentation until its end, the context use until the run's end.
#[test]
fn held_live_state_keeps_the_newest_of_each_until_its_end() {
    use cookie_agent_protocol::{
        AcpContextUsage, AcpLiveUpdate, AcpToolPresentation, PreparedPresentation, RunId,
        SafeDisplayText, ToolCallId, TransientEvent,
    };
    let session_id = SessionId::new_v7();
    let run = RunId::new_v7();
    let (first, second) = (ToolCallId::new_v7(), ToolCallId::new_v7());
    let live = |update: AcpLiveUpdate| TransientEvent {
        session_id,
        run_id: Some(run),
        after_seq: 1,
        timestamp: jiff::Timestamp::UNIX_EPOCH,
        payload: EventPayload::AcpLiveUpdate { update },
    };
    let presentation = |call, title: &str| AcpLiveUpdate {
        tool_presentation: Some(AcpToolPresentation {
            tool_call_id: call,
            presentation: PreparedPresentation::new(SafeDisplayText::new(title).unwrap(), None),
        }),
        context: None,
    };
    let context = |used| AcpLiveUpdate {
        tool_presentation: None,
        context: Some(AcpContextUsage { used, size: None }),
    };
    let mut held = HeldHistory::default();
    for update in [
        presentation(first, "Read"),
        context(1),
        presentation(second, "Edit"),
        presentation(first, "Read notes.txt"),
        context(2),
    ] {
        held.hold_transient(&live(update));
    }
    let kept = |held: &HeldHistory| {
        held.in_flight
            .iter()
            .filter_map(|event| match &event.payload {
                EventPayload::AcpLiveUpdate { update } => Some(update.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        kept(&held),
        [
            presentation(second, "Edit"),
            presentation(first, "Read notes.txt"),
            context(2)
        ]
    );
    let terminated: EventPayload = serde_json::from_value(serde_json::json!({
        "type": "tool_call_terminated",
        "tool_call_id": first,
        "owner": {"model_turn_seq": 1, "content_index": 0, "model_call_id": "call", "provider_item_id": null},
        "outcome": "completed",
        "result": {"title": "Read", "output": "", "display": [], "metadata": null, "attachments": []},
        "error": null,
    }))
    .unwrap();
    held.settle(Some(run), &terminated);
    assert_eq!(kept(&held), [presentation(second, "Edit"), context(2)]);
    held.settle(
        Some(run),
        &EventPayload::run_finished(cookie_agent_protocol::RunOutcome::Cancelled { reason: None }),
    );
    assert!(kept(&held).is_empty());
}

#[test]
fn held_tool_messages_stay_bounded_and_refold_with_ordered_display() {
    use cookie_agent_protocol::{DisplayDelta, SafeDisplayText};

    let events = log(CODING);
    let opened = &events[..16];
    let window = display_view::tail_window(opened, EventsView::Display, usize::MAX / 2);
    let mut store = StateStore::default();
    let session = open(&mut store, opened, window);
    let last = opened.last().unwrap();
    let (first, second) = (terminated_call(&events[17]), terminated_call(&events[18]));
    let progress = |store: &mut StateStore, tool_call_id, message: &str, append: Option<&str>| {
        store.apply_transient_for_generation(
            TransientEvent {
                session_id: session,
                run_id: last.run_id,
                after_seq: last.seq,
                timestamp: last.timestamp,
                payload: EventPayload::ToolCallProgress {
                    tool_call_id,
                    message: SafeDisplayText::new(message).unwrap(),
                    display: append.map(|text| DisplayDelta::append(0, text).into()),
                },
            },
            0,
        );
    };
    let check = |store: &StateStore, call, status: Option<&str>, text: &str| {
        let tool = &store.sessions[&session].tools[&call];
        assert_eq!(tool.progress.as_deref(), status);
        assert_eq!(tool.shown_text(), text);
    };

    progress(&mut store, first, "started", Some("first"));
    for i in 0..4096 {
        progress(&mut store, first, &format!("working {i}"), None);
        progress(&mut store, second, &format!("other {i}"), None);
    }
    assert_eq!(store.histories[&session].progress.len(), 2);
    assert_eq!(store.histories[&session].in_flight.len(), 1);
    store.refold(session);
    check(&store, first, Some("working 4095"), "first");
    check(&store, second, Some("other 4095"), "");

    // A display-bearing update replaces the status too. It supersedes the
    // older message-only event, not the first display append.
    progress(&mut store, first, "display update", Some(" then second"));
    assert_eq!(store.histories[&session].progress.len(), 1);
    store.refold(session);
    check(&store, first, Some("display update"), "first then second");
    check(&store, second, Some("other 4095"), "");

    // A blank status-only message clears the status without clearing the
    // display, and following another refold the stream still appends in order.
    progress(&mut store, first, " ", None);
    progress(&mut store, second, "second call", Some("unrelated"));
    store.refold(session);
    check(&store, first, None, "first then second");
    check(&store, second, Some("second call"), "unrelated");
    progress(&mut store, first, "last", Some(" then third"));
    progress(&mut store, first, "ready", None);
    progress(&mut store, second, "still running", None);
    check(&store, first, Some("ready"), "first then second then third");
    store.refold(session);
    check(&store, first, Some("ready"), "first then second then third");
    check(&store, second, Some("still running"), "unrelated");
    assert_eq!(store.histories[&session].progress.len(), 2);
    assert_eq!(store.histories[&session].in_flight.len(), 4);

    assert!(store.apply_event((*events[17]).clone())); // First call settles.
    assert_eq!(store.histories[&session].progress.len(), 1);
    assert_eq!(store.histories[&session].in_flight.len(), 1);
    // The run finishes while disconnected; the display catch-up also
    // settles live progress and deltas retained before the disconnect.
    let final_seq = 50;
    for delivery in [
        ClientDelivery::ReplayStart {
            session_id: session,
            generation: 0,
            final_seq,
            rebuild: false,
            history: Some(Box::default()),
        },
        ClientDelivery::ReplayEvent {
            session_id: session,
            generation: 0,
            final_seq,
            event: Box::new((*events[49]).clone()),
        },
        ClientDelivery::ReplayEnd {
            session_id: session,
            generation: 0,
            final_seq,
        },
    ] {
        assert_eq!(store.apply_delivery(delivery), DeliveryOutcome::Applied);
    }
    assert!(store.histories[&session].progress.is_empty());
    assert!(store.histories[&session].in_flight.is_empty());
}

/// The reply cut of each finished run's last block, in transcript order,
/// and the revert cut of each compaction.
fn cuts(state: &SessionState) -> (Vec<u64>, Vec<u64>) {
    let replies = state
        .transcript
        .iter()
        .filter_map(|item| state.reply_cut(item.id()))
        .collect();
    let compactions = state
        .transcript
        .iter()
        .filter_map(|item| match item {
            TranscriptItem::Compaction { seq, .. } => state.compaction_point(*seq),
            _ => None,
        })
        .map(|point| point.through_seq())
        .collect();
    (replies, compactions)
}

#[test]
fn each_reply_ends_before_what_starts_after_it_paged_or_whole() {
    let events = log(CODING);
    let (whole, _) = display_view::display_events(&events, true);
    let expected = reduce_session_events(events[0].session_id, 0, &whole);
    // The runs end at 50, 124, 141, 154, and 168, the session's last event.
    // The third's reply stops at its run's end: a producer's message comes
    // in at 142, before the next run. So does the fourth's: the compaction
    // after it read through 154, and committed at 158.
    assert_eq!(cuts(&expected), (vec![50, 124, 141, 154, 168], vec![154]));
    let mut store = StateStore::default();
    let window = display_view::tail_window(&events, EventsView::Display, 8 * 1024);
    let session_id = open(&mut store, &events, window);
    load_all(&mut store, &events, session_id, 8 * 1024);
    assert_eq!(cuts(&store.sessions[&session_id]), cuts(&expected));
}

#[test]
fn a_reply_has_its_cut_once_its_run_finishes_and_keeps_later_settings() {
    let events = log(CODING);
    let session_id = events[0].session_id;
    let mut store = StateStore::default();
    // The first run, up to its `run_finished` at 50.
    for event in events.iter().take_while(|event| event.seq < 50) {
        assert!(store.apply_event((**event).clone()));
    }
    let last_block = |store: &StateStore| {
        store.sessions[&session_id]
            .transcript
            .iter()
            .rev()
            .find(|item| matches!(item, TranscriptItem::Assistant { .. }))
            .map(TranscriptItem::id)
            .expect("block")
    };
    let item = last_block(&store);
    let blocks = |state: &SessionState| {
        state
            .transcript
            .iter()
            .filter(|item| matches!(item, TranscriptItem::Assistant { .. }))
            .map(TranscriptItem::id)
            .collect::<Vec<_>>()
    };
    assert_eq!(store.sessions[&session_id].reply_cut(item), None);
    assert_eq!(store.sessions[&session_id].reply_end(item), None);
    assert!(store.apply_event((*events[49]).clone()));
    let state = &store.sessions[&session_id];
    assert_eq!(state.reply_cut(item), Some(50));
    // Each of its blocks, the first too, is part of the reply ending there.
    for block in blocks(state) {
        assert_eq!(state.reply_end(block), Some(item));
    }
    // Its text is every text part of the run, whichever block holds it.
    let text = state.reply_text(item).expect("reply text");
    assert!(!text.is_empty() && !text.starts_with('\n'));
    assert_eq!(
        state.reply_point(item),
        Some(crate::cut_points::CutPoint::ReplyEnd {
            through_seq: 50,
            at_tip: true
        })
    );
    // A setting changed after the reply stays with it.
    let mut renamed = (*events[49]).clone();
    renamed.seq = 51;
    renamed.run_id = None;
    renamed.payload = EventPayload::SessionTitleCommitted {
        input_through_seq: 50,
        change: cookie_agent_protocol::SessionTitleChange::UserClear {
            client_rename_id: cookie_agent_protocol::ClientRenameId::new("rename-1")
                .expect("rename id"),
        },
    };
    assert!(store.apply_event(renamed));
    assert_eq!(store.sessions[&session_id].reply_cut(item), Some(51));
}

/// A composed prompt is the one the system prompt row shows, with the
/// fingerprint that keys its cache, and stays in force through a later run
/// that composes none (`docs/site/specs/session-setup.md` section 5.2).
#[test]
fn a_composed_prompt_stays_in_force_until_the_next() {
    let events = log(CODING);
    let end = events
        .iter()
        .rposition(|event| matches!(event.payload, EventPayload::RunFinished { .. }))
        .unwrap();
    let run = events[end].run_id;
    let mut running = events[..end].to_vec();
    let template = (*running[end - 1]).clone();
    running.push(Arc::new(StoredEvent {
        seq: running.last().unwrap().seq + 1,
        run_id: run,
        payload: EventPayload::SystemPromptComposed {
            composed_prompt: "composed afresh".into(),
            prompt_fingerprint: cookie_agent_protocol::Sha256Digest::of_bytes(b"composed afresh"),
            blocks: None,
        },
        ..template
    }));
    let after = reduce_session_events(running[0].session_id, 0, &running);
    let shown = after.system_prompt.as_ref().unwrap();
    assert_eq!(shown.composed_prompt, "composed afresh");
    assert_eq!(
        shown.prompt_fingerprint,
        cookie_agent_protocol::Sha256Digest::of_bytes(b"composed afresh")
    );
    assert_eq!(Some(&shown.agent), after.run_agent.as_ref());
    assert!(shown.from_run);
    // The run ends, and a later run starts with no snapshot and no prompt of
    // its own: the prompt stays.
    running.push(events[end].clone());
    let started = events
        .iter()
        .find(|event| matches!(event.payload, EventPayload::RunStarted { .. }))
        .unwrap();
    let mut next = (**started).clone();
    next.seq = running.last().unwrap().seq + 1;
    next.run_id = Some(cookie_agent_protocol::RunId::new_v7());
    let EventPayload::RunStarted { agent, .. } = &mut next.payload else {
        unreachable!()
    };
    *agent = None;
    running.push(Arc::new(next));
    let later = reduce_session_events(running[0].session_id, 0, &running);
    assert_eq!(later.system_prompt, after.system_prompt);
}

/// What a recorder keeps of a tail answer and what arrives after it, folded
/// into a new store as a tail answer, ends as the store that watched it all
/// happen does: a replay after the window, then live events.
#[test]
fn a_session_folded_from_its_kept_copy_ends_as_the_store_that_saw_it_arrive() {
    use crate::offline_cache::{CachedSession, Change, Recorder};

    let events = log(CODING);
    let split = events.len() - 10;
    let middle = split + 4;
    let budget = 1 << 20;
    let kept = display_view::tail_window(&events[..split], EventsView::Display, budget);
    let session_id = events[0].session_id;
    let live = |event: &Arc<StoredEvent>| ClientDelivery::Live {
        message: Box::new(cookie_agent_protocol::EventSubscriptionMessage::Event {
            event: Arc::clone(event),
        }),
        generation: 0,
    };
    let mut deliveries = window_deliveries(session_id, kept);
    deliveries.extend(catch_up_deliveries(session_id, &events[split..middle]));
    deliveries.extend(events[middle..].iter().map(live));

    let mut watching = StateStore::default();
    let mut recorder = Recorder::default();
    for delivery in deliveries {
        recorder.observe(&delivery);
        assert_eq!(watching.apply_delivery(delivery), DeliveryOutcome::Applied);
    }
    let changes = recorder.take_changes();
    let [Change::Write { json, last_seq, .. }] = changes.as_slice() else {
        panic!("one copy to write: {changes:?}");
    };
    assert_eq!(*last_seq, events.last().unwrap().seq);

    // The copy comes back from the device as it was written.
    let copy = CachedSession::from_json(json).expect("a copy");
    let mut resumed = StateStore::default();
    for delivery in copy.deliveries(session_id) {
        assert_eq!(resumed.apply_delivery(delivery), DeliveryOutcome::Applied);
    }
    let (state, expected) = (
        &resumed.sessions[&session_id],
        &watching.sessions[&session_id],
    );
    assert_eq!(rows(state), rows(expected));
    assert_eq!(settings(state), settings(expected));
    assert_eq!(
        (state.last_seq, state.last_event_at),
        (expected.last_seq, expected.last_event_at)
    );
    assert_eq!(
        resumed.next_history(session_id),
        watching.next_history(session_id)
    );
}

/// A tail answer replaces the copy; a revert, a whole replay, and a copy over
/// the limit drop it; a session the recorder was not given writes nothing.
#[test]
fn a_tail_replaces_a_copy_and_reverts_and_big_copies_drop_it() {
    use crate::offline_cache::{Change, Recorder, SESSION_LIMIT_BYTES};

    let events = log(CODING);
    let session_id = events[0].session_id;
    let window = |upto: usize| {
        window_deliveries(
            session_id,
            display_view::tail_window(&events[..upto], EventsView::Display, 1 << 20),
        )
    };
    let mut recorder = Recorder::default();
    // Live events of a session with no copy are not a copy.
    assert!(!recorder.observe(&ClientDelivery::Live {
        message: Box::new(cookie_agent_protocol::EventSubscriptionMessage::Event {
            event: Arc::clone(&events[0]),
        }),
        generation: 0,
    }));
    assert!(recorder.take_changes().is_empty());

    for delivery in window(20) {
        recorder.observe(&delivery);
    }
    let first = recorder.take_changes();
    assert!(matches!(
        first.as_slice(),
        [Change::Write { last_seq: 20, .. }]
    ));
    // A tail answer, as a read after a long time away is, replaces it.
    for delivery in window(events.len()) {
        recorder.observe(&delivery);
    }
    let second = recorder.take_changes();
    let last = events.last().unwrap().seq;
    assert!(matches!(second.as_slice(), [Change::Write { last_seq, .. }] if *last_seq == last));

    // A revert drops it, and so does being told to.
    assert!(recorder.observe(&ClientDelivery::Live {
        message: Box::new(cookie_agent_protocol::EventSubscriptionMessage::Rewound {
            session_id,
            through_seq: 5,
        }),
        generation: 0,
    }));
    assert_eq!(
        recorder.take_changes(),
        [Change::Drop {
            session: session_id
        }]
    );
    assert!(!recorder.holds(session_id));
    for delivery in window(events.len()) {
        recorder.observe(&delivery);
    }
    recorder.forget(session_id);
    assert_eq!(
        recorder.take_changes(),
        [Change::Drop {
            session: session_id
        }]
    );

    // A copy over its limit is dropped, not trimmed.
    let mut big = events.clone();
    let mut padded = (*big[0]).clone();
    padded.payload = cookie_agent_protocol::EventPayload::UserInputSubmitted {
        content: "x".repeat(SESSION_LIMIT_BYTES as usize).into(),
        client_input_id: None,
    };
    padded.seq = last + 1;
    big.push(Arc::new(padded));
    for delivery in window_deliveries(
        session_id,
        display_view::tail_window(&big, EventsView::Display, 4 << 20),
    ) {
        recorder.observe(&delivery);
    }
    assert_eq!(
        recorder.take_changes(),
        [Change::Drop {
            session: session_id
        }]
    );
}

/// A session a tail answer rebuilt in a later generation is continued by the
/// next connection, which counts its generations from the first again.
#[test]
fn a_new_connection_continues_a_session_a_tail_answer_rebuilt() {
    let events = log(CODING);
    let split = events.len() - 10;
    let mut store = StateStore::default();
    let tail = display_view::tail_window(&events[..split], EventsView::Display, 1 << 20);
    let session_id = events[0].session_id;
    for delivery in window_deliveries_in(session_id, 1, tail) {
        assert_eq!(store.apply_delivery(delivery), DeliveryOutcome::Applied);
    }
    let rest = catch_up_deliveries(session_id, &events[split..]);
    assert_eq!(
        store.clone().apply_delivery(rest[0].clone()),
        DeliveryOutcome::ReplayFailed { session_id },
        "the old generation does not continue on a new connection"
    );
    store.restart_generations();
    for delivery in rest {
        assert_eq!(store.apply_delivery(delivery), DeliveryOutcome::Applied);
    }
    assert_eq!(
        store.sessions[&session_id].last_seq,
        events.last().unwrap().seq
    );
}

/// What the service worker leaves in the inbox, and how the page folds it
/// into a session's kept copy (offline web app spec section 5.3).
mod inbox {
    use cookie_agent_protocol::{EventsSubscribeResult, HistoryWindow};

    use super::*;
    use crate::offline_cache::{CachedSession, InboxEntry, merge_inbox};

    fn tail_answer(events: &[Arc<StoredEvent>]) -> EventsSubscribeResult {
        let window = display_view::tail_window(events, EventsView::Display, 1 << 20);
        EventsSubscribeResult {
            window: Some(HistoryWindow {
                header: window.header,
                older_cursor: window.older_cursor,
                gap: window.gap,
            }),
            cut: window.cut,
            ..EventsSubscribeResult::page(window.events, false)
        }
    }

    fn resume_answer(after: &[Arc<StoredEvent>]) -> EventsSubscribeResult {
        let (events, cut) = display_view::display_events(after, true);
        EventsSubscribeResult {
            cut,
            ..EventsSubscribeResult::page(events, false)
        }
    }

    fn entry(answer: &EventsSubscribeResult, cursor: Option<&CachedSession>) -> InboxEntry {
        InboxEntry {
            cursor: cursor.map(|copy| copy.last_seq),
            cursor_timestamp: cursor.and_then(|copy| copy.last_event_at),
            answer: serde_json::to_string(answer).unwrap(),
        }
    }

    /// The copy a tail answer of `events` makes.
    fn copy_of(events: &[Arc<StoredEvent>]) -> CachedSession {
        let entry = entry(&tail_answer(events), None);
        merge_inbox(None, &entry).expect("a copy")
    }

    fn folded(copy: &CachedSession, session_id: SessionId) -> StateStore {
        let mut store = StateStore::default();
        for delivery in copy.deliveries(session_id) {
            assert_eq!(store.apply_delivery(delivery), DeliveryOutcome::Applied);
        }
        store
    }

    /// A copy and the events the worker fetched after it end as a copy of
    /// the whole log does.
    #[test]
    fn a_resume_answer_continues_the_copy_as_a_read_of_the_whole_log_does() {
        let events = log(CODING);
        let split = events.len() - 10;
        let session_id = events[0].session_id;
        let copy = copy_of(&events[..split]);
        let merged = merge_inbox(
            Some(&copy),
            &entry(&resume_answer(&events[split..]), Some(&copy)),
        )
        .expect("merged");
        let whole = copy_of(&events);
        assert_eq!(merged.last_seq, whole.last_seq);
        assert_eq!(merged.last_event_at, whole.last_event_at);
        let (resumed, expected) = (folded(&merged, session_id), folded(&whole, session_id));
        assert_eq!(
            rows(&resumed.sessions[&session_id]),
            rows(&expected.sessions[&session_id])
        );
    }

    /// An answer that is a tail replaces the copy, or makes one; an answer
    /// that reaches no further than the copy is discarded.
    #[test]
    fn a_tail_answer_replaces_the_copy_unless_the_copy_reaches_as_far() {
        let events = log(CODING);
        let split = events.len() - 10;
        let old = copy_of(&events[..split]);
        let newer = merge_inbox(Some(&old), &entry(&tail_answer(&events), None)).expect("replaced");
        assert_eq!(newer.last_seq, events.last().unwrap().seq);
        assert_eq!(newer, copy_of(&events));
        // Nothing kept: the answer makes the copy.
        assert_eq!(
            merge_inbox(None, &entry(&tail_answer(&events), None)),
            Some(newer.clone())
        );
        // The copy is as new as the answer, or newer: the entry is old news.
        assert_eq!(
            merge_inbox(Some(&newer), &entry(&tail_answer(&events), None)),
            None
        );
        assert_eq!(
            merge_inbox(Some(&newer), &entry(&tail_answer(&events[..split]), None)),
            None
        );
    }

    /// What cannot continue the copy changes nothing: events already in it,
    /// a cursor beyond it, a revert's different event at its end, a page of
    /// many, a `stale_cursor`, no copy to continue, and no answer at all.
    #[test]
    fn an_answer_that_cannot_continue_the_copy_is_discarded() {
        let events = log(CODING);
        let split = events.len() - 10;
        let copy = copy_of(&events[..split]);
        let resume = resume_answer(&events[split..]);

        let mut already = entry(&resume, Some(&copy));
        let whole = copy_of(&events);
        assert_eq!(merge_inbox(Some(&whole), &already), None);

        // The worker asked from beyond what the copy holds.
        already.cursor = Some(copy.last_seq + 5);
        assert_eq!(merge_inbox(Some(&copy), &already), None);

        // A revert replaced the event the worker's cursor named.
        let mut reverted = entry(&resume, Some(&copy));
        reverted.cursor_timestamp = Some(jiff::Timestamp::new(1, 0).unwrap());
        assert_eq!(merge_inbox(Some(&copy), &reverted), None);

        let mut paged = resume.clone();
        paged.has_more = true;
        assert_eq!(merge_inbox(Some(&copy), &entry(&paged, Some(&copy))), None);
        assert_eq!(
            merge_inbox(
                Some(&copy),
                &entry(&EventsSubscribeResult::stale(), Some(&copy))
            ),
            None
        );
        assert_eq!(merge_inbox(None, &entry(&resume, Some(&copy))), None);
        let nothing = InboxEntry {
            cursor: Some(copy.last_seq),
            cursor_timestamp: None,
            answer: "not json".into(),
        };
        assert_eq!(merge_inbox(Some(&copy), &nothing), None);
    }
}

/// `events` once, then all but its first `skip` events again and again,
/// `copies` times in all, as runs of their own: later sequences, and other
/// ids and times.
fn repeated(events: &[Arc<StoredEvent>], skip: usize, copies: usize) -> Vec<Arc<StoredEvent>> {
    fn renew(value: &mut serde_json::Value, session: &str, shift: u64, copy: usize) {
        match value {
            serde_json::Value::Object(members) => {
                for (key, value) in members {
                    match value.as_u64() {
                        Some(seq) if key.ends_with("seq") => *value = (seq + shift).into(),
                        _ => renew(value, session, shift, copy),
                    }
                }
            }
            serde_json::Value::Array(values) => {
                for value in values {
                    renew(value, session, shift, copy);
                }
            }
            serde_json::Value::String(text)
                if text.len() == 36 && text != session && text.matches('-').count() == 4 =>
            {
                text.replace_range(24.., &format!("{:06x}{}", copy, &text[30..]));
            }
            serde_json::Value::String(text) => {
                if let Ok(at) = text.parse::<jiff::Timestamp>() {
                    *text = (at + jiff::SignedDuration::from_hours(24 * copy as i64)).to_string();
                }
            }
            _ => {}
        }
    }
    let session = events[0].session_id.to_string();
    let mut all = events.to_vec();
    for copy in 1..copies {
        let shift = all.last().unwrap().seq - events[skip - 1].seq;
        all.extend(events[skip..].iter().map(|event| {
            let mut value = serde_json::to_value(&**event).unwrap();
            renew(&mut value, &session, shift, copy);
            Arc::new(serde_json::from_value(value).unwrap())
        }));
    }
    all
}

/// A store that opened `events`' session at its first event, for the rest
/// to arrive live.
fn watched(events: &[Arc<StoredEvent>]) -> (StateStore, SessionId) {
    let mut store = StateStore::default();
    let window = display_view::tail_window(&events[..1], EventsView::Display, 8 * 1024);
    let session_id = open(&mut store, events, window);
    (store, session_id)
}

fn is_run_end(event: &StoredEvent) -> bool {
    matches!(event.payload, EventPayload::RunFinished { .. })
}

/// Watches `events` arrive, trimming as a client that follows the tail
/// does; `trimmed` sees the store after each trim, with the events so far.
fn watch(
    events: &[Arc<StoredEvent>],
    mut trimmed: impl FnMut(&mut StateStore, SessionId, &[Arc<StoredEvent>]),
) -> (StateStore, SessionId) {
    let (mut store, session_id) = watched(events);
    for (index, event) in events.iter().enumerate().skip(1) {
        store.apply_event((**event).clone());
        if is_run_end(event) && store.trim_history(session_id) {
            trimmed(&mut store, session_id, &events[..=index]);
        }
    }
    (store, session_id)
}

/// The store a session opened from its tail at `cursor` is in.
fn opened_at(events: &[Arc<StoredEvent>], cursor: u64) -> StateStore {
    let start = events.partition_point(|event| event.seq < cursor);
    let (shown, cut) = display_view::display_events(&events[start..], true);
    let mut store = StateStore::default();
    open(
        &mut store,
        events,
        Window {
            events: shown,
            cut,
            header: display_view::state_events(&events[..start]),
            older_cursor: Some(cursor),
            gap: None,
        },
    );
    store
}

#[test]
fn a_trimmed_session_is_as_one_opened_there_and_reads_the_rest_back() {
    let goal = goal_history::golden_delegation_events();
    for events in [
        repeated(&log(CODING), 3, 60),
        repeated(&goal, 1, 9_000 / goal.len()),
    ] {
        let mut trims = 0;
        let (mut store, session_id) = watch(&events, |store, session_id, so_far| {
            trims += 1;
            let held = &store.histories[&session_id];
            assert!(held.events.len() < TRIM_KEEPS_EVENTS + TRIM_DROPS_EVENTS);
            let opened = opened_at(so_far, held.older_cursor.unwrap());
            assert_eq!(held.header, opened.histories[&session_id].header);
            let (state, opened) = (&store.sessions[&session_id], &opened.sessions[&session_id]);
            assert_eq!(rows(state), rows(opened));
            assert_eq!(settings(state), settings(opened));
            assert_eq!(state.history, opened.history);
            assert_eq!(state.last_seq, opened.last_seq);
            assert_eq!(state.context_tokens, opened.context_tokens);
        });
        assert!(trims >= 2, "{trims}");
        load_all(&mut store, &events, session_id, 64 * 1024);
        let (whole, _) = display_view::display_events(&events, true);
        let expected = reduce_session_events(session_id, 0, &whole);
        let state = &store.sessions[&session_id];
        // Live events come with replay rows a display view has not.
        let shown = |state: &SessionState| {
            let mut rows = rows(state);
            rows.retain(|row| !row.contains(" replay · "));
            rows
        };
        assert_eq!(shown(state), shown(&expected));
        assert_eq!(settings(state), settings(&expected));
    }
}

/// A store with enough to trim, its latest run over, and its log.
fn ready_to_trim() -> (StateStore, SessionId, Vec<Arc<StoredEvent>>) {
    let events = repeated(&log(CODING), 3, 40);
    let (mut store, session_id) = watched(&events);
    for event in &events[1..] {
        store.apply_event((**event).clone());
    }
    (store, session_id, events)
}

#[test]
fn nothing_is_trimmed_while_the_session_is_busy_or_reads_history() {
    let (mut store, session_id, events) = ready_to_trim();
    let refuses = |change: &dyn Fn(&mut StateStore), why: &str| {
        let mut store = store.clone();
        change(&mut store);
        let shown = rows(&store.sessions[&session_id]);
        assert!(!store.trim_history(session_id), "{why}");
        assert_eq!(rows(&store.sessions[&session_id]), shown, "{why}");
    };
    fn state(store: &mut StateStore) -> &mut SessionState {
        store.sessions.values_mut().next().unwrap()
    }
    // The next run, up to its approval waiting for an answer.
    let next = repeated(&log(CODING), 3, 41);
    let next = &next[events.len()..];
    let asked = next
        .iter()
        .position(|event| matches!(event.payload, EventPayload::ApprovalRequested { .. }))
        .unwrap();
    refuses(
        &|store| assert!(store.apply_event((*next[0]).clone())),
        "a run",
    );
    refuses(
        &|store| {
            for event in &next[..=asked] {
                store.apply_event((**event).clone());
            }
            state(store).active_run = None;
            assert!(!state(store).approvals.is_empty());
        },
        "an approval",
    );
    refuses(
        &|store| {
            let mut queued = serde_json::to_value(&*next[0]).unwrap();
            queued["run_id"] = serde_json::Value::Null;
            queued["payload"] = serde_json::json!({
                "type": "user_input_queued",
                "client_run_id": "queued",
                "content": [{"type": "text", "text": "next"}],
                "selection": queued["payload"]["selection"],
            });
            assert!(store.apply_event(serde_json::from_value(queued).unwrap()));
            assert!(!state(store).queued_inputs.is_empty());
        },
        "a queued input",
    );
    let resolved_model = next
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::ModelAttemptStarted { resolved_model, .. } => Some(resolved_model),
            _ => None,
        })
        .unwrap();
    refuses(
        &|store| {
            let after_seq = state(store).last_seq;
            store.apply_transient_for_generation(
                TransientEvent {
                    session_id,
                    run_id: None,
                    after_seq,
                    timestamp: jiff::Timestamp::now(),
                    payload: EventPayload::NativeCompactionStarted {
                        resolved_model: resolved_model.clone(),
                    },
                },
                0,
            );
        },
        "a compaction",
    );
    refuses(
        &|store| {
            let (seq, (call, bytes)) = store.histories[&session_id].cut.last_key_value().unwrap();
            let (seq, call, bytes) = (*seq, *call, *bytes);
            state(store).update_tool(call, |tool| {
                tool.cut = Some(CutResult {
                    seq,
                    bytes,
                    state: CutState::Cut,
                });
            });
            store.request_cut_result(session_id, call).unwrap();
        },
        "a whole result being read",
    );
    refuses(
        &|store| {
            store.apply_subscription(cookie_agent_protocol::EventSubscriptionMessage::Rewound {
                session_id,
                through_seq: 10,
            });
        },
        "a revert",
    );
    assert!(store.trim_history(session_id));
    assert!(!store.trim_history(session_id), "nothing more to drop");

    // Pages read back until there is enough to trim again.
    while store.histories[&session_id].events.len() < TRIM_KEEPS_EVENTS + TRIM_DROPS_EVENTS + 500 {
        let before = store.next_history(session_id).unwrap();
        load(&mut store, &events, session_id, before, 256 * 1024);
    }
    let before = store.next_history(session_id).unwrap();
    let (params, request) = store
        .request_history(session_id, before, TranscriptMode::Full)
        .unwrap();
    assert!(!store.trim_history(session_id), "a page being read");
    assert!(store.apply_history_page(request, Ok(page(&events, &params, 8 * 1024))));
    assert!(store.trim_history(session_id));
}

#[test]
fn a_long_run_is_never_cut() {
    // Forty copies as one run: only the first starts it, only the last ends.
    let events = repeated(&log(CODING), 3, 40);
    let start = 3;
    let last = events.len() - 1;
    let events = events
        .iter()
        .enumerate()
        .filter(|(index, event)| {
            *index == start
                || *index == last
                || !(is_run_end(event) || matches!(event.payload, EventPayload::RunStarted { .. }))
        })
        .map(|(_, event)| Arc::clone(event))
        .collect::<Vec<_>>();
    assert!(events.len() > TRIM_KEEPS_EVENTS + TRIM_DROPS_EVENTS);
    let (mut store, session_id) = watched(&events);
    for event in &events[1..] {
        store.apply_event((**event).clone());
        assert!(!store.trim_history(session_id));
    }
}

#[test]
fn a_trimmed_session_reads_on_and_follows_a_revert_to_before_what_it_kept() {
    let (mut store, session_id, events) = ready_to_trim();
    let more = repeated(&log(CODING), 3, 41);
    assert!(store.trim_history(session_id));
    let cursor = store.next_history(session_id).unwrap();
    for delivery in catch_up_deliveries(session_id, &more[events.len()..]) {
        assert_eq!(store.apply_delivery(delivery), DeliveryOutcome::Applied);
    }
    store.refold(session_id);
    assert_eq!(
        rows(&store.sessions[&session_id]),
        rows(&opened_at(&more, cursor).sessions[&session_id])
    );

    let kept = &events[..200];
    assert!(kept.last().unwrap().seq < cursor);
    store.apply_subscription(cookie_agent_protocol::EventSubscriptionMessage::Rewound {
        session_id,
        through_seq: kept.last().unwrap().seq,
    });
    let window = || display_view::tail_window(kept, EventsView::Display, 64 * 1024);
    open(&mut store, kept, window());
    let mut opened = StateStore::default();
    open(&mut opened, kept, window());
    assert_eq!(
        rows(&store.sessions[&session_id]),
        rows(&opened.sessions[&session_id])
    );
    load_all(&mut store, kept, session_id, 64 * 1024);
}

/// What only the client knows stays through a trim: the errors no event
/// holds, a call's complete content, a long result that arrived whole, and
/// the session's cost.
#[test]
fn a_trim_keeps_what_no_event_holds() {
    let (mut store, session_id, _) = ready_to_trim();
    let errors = |store: &StateStore| {
        store.sessions[&session_id]
            .transcript
            .iter()
            .enumerate()
            .filter_map(|(index, item)| match item {
                TranscriptItem::Event { text, .. } if text.contains("details: ") => {
                    Some((index, text.clone()))
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    store.push_error_details(session_id, "one", "of the client's");
    let state = store.sessions.get_mut(&session_id).unwrap();
    // Another between two rows of the runs dropped, and of those kept.
    for (name, at) in [("dropped", 10), ("kept", state.transcript.len() - 10)] {
        let time = state.item_time(state.transcript[at].id()).unwrap();
        crate::reduce::push_event(state, EventLevel::Error, format!("{name}\ndetails: "), time);
    }
    let call = *state
        .transcript
        .iter()
        .rev()
        .find_map(|item| match item {
            TranscriptItem::Assistant { children, .. } => {
                children.iter().rev().find_map(|child| match child {
                    crate::AssistantChild::Tool { call_id } => Some(call_id),
                    _ => None,
                })
            }
            _ => None,
        })
        .unwrap();
    let full = vec![crate::FullContent {
        block: 0,
        state: crate::FullContentState::Failed("gone".into()),
    }];
    state.update_tool(call, |tool| tool.full.clone_from(&full));
    state.estimated_cost_usd = Some(1.5);
    let revision = state.tools[&call].revision;
    assert!(store.trim_history(session_id));
    let state = &store.sessions[&session_id];
    assert_eq!(state.tools[&call].full, full);
    assert_eq!(state.tools[&call].revision, revision);
    assert!(!store.histories[&session_id].cut.is_empty());
    assert!(state.tools.values().all(|tool| tool.cut.is_none()));
    assert_eq!(state.estimated_cost_usd, Some(1.5));
    let shown = errors(&store);
    let texts = shown
        .iter()
        .map(|(_, text)| text.lines().next().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(texts, ["kept", "one"]);
    assert!(shown[0].0 + 5 < state.transcript.len(), "in its place");
    assert_eq!(shown[1].0, state.transcript.len() - 1);
}

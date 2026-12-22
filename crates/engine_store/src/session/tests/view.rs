//! The view cache (`view.json`) and newest-first answers that complete no
//! tree and open no session (`docs/site/specs/session-storage-v3.md`
//! sections 3.2 and 4.1).

use cookie_agent_protocol::{EventSubscriptionMessage, EventsView, display_view};

use super::super::{TailOwner, VIEW_FILE};
use super::*;

/// Budgets a client may ask for, the largest the cache covers.
const BUDGETS: [usize; 3] = [
    16 * 1024,
    cookie_agent_protocol::HISTORY_WINDOW_DEFAULT_BYTES as usize,
    cookie_agent_protocol::HISTORY_WINDOW_MAX_BYTES as usize,
];

fn append(store: &SessionStore, id: SessionId, run: RunId, payload: EventPayload) {
    store
        .append(id, Some(run), fuzz_origin(), payload)
        .expect("append");
}

fn filler(index: usize) -> EventPayload {
    EventPayload::Diagnostic {
        source: cookie_agent_protocol::DiagnosticSource::engine("test").expect("source"),
        kind: cookie_agent_protocol::DiagnosticKind::new("filler").expect("kind"),
        message: format!("{index} {}", "x".repeat(1_000)),
        count: None,
        detail: None,
    }
}

/// A session of `runs` finished runs of 1 KiB records, larger than the
/// largest window, and the run left open after them.
fn long_session(store: &SessionStore, runs: usize) -> (SessionId, RunId) {
    super::super::skip_reference_fold();
    let id = persist_test_session(store);
    let (mut run, _, _, _, run_started) = fuzz_scaffolding(store, id);
    for number in 0..runs {
        for index in 0..30 {
            append(store, id, run, filler(number * 100 + index));
        }
        append(
            store,
            id,
            run,
            EventPayload::run_finished(cookie_agent_protocol::RunOutcome::completed(None)),
        );
        run = RunId::new_v7();
        append(store, id, run, run_started.clone());
        append(
            store,
            id,
            run,
            EventPayload::UserInputSubmitted {
                content: format!("input {number}").into(),
                client_input_id: None,
            },
        );
    }
    (id, run)
}

/// What the newest-first answer of the whole log is, for each budget.
fn expected(
    store: &SessionStore,
    id: SessionId,
) -> Vec<cookie_agent_protocol::EventsSubscribeResult> {
    let events = store.get(id).expect("session").log.event_snapshot();
    BUDGETS
        .iter()
        .map(|&budget| {
            super::super::view::newest_first(display_view::tail_window(
                &events,
                EventsView::Display,
                budget,
            ))
        })
        .collect()
}

fn cold_answers(
    store: &SessionStore,
    id: SessionId,
) -> Vec<cookie_agent_protocol::EventsSubscribeResult> {
    BUDGETS
        .iter()
        .map(|&budget| {
            store
                .snapshot_tail(id, EventsView::Display, budget)
                .expect("cold answer")
        })
        .collect()
}

fn store_in(temporary: &tempfile::TempDir) -> Arc<SessionStore> {
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    SessionStore::open(&temporary.path().join("data"), &cwd).expect("store")
}

#[test]
fn a_cold_tail_reads_the_view_cache_a_run_end_wrote_and_answers_as_the_whole_log() {
    let temporary = private_tempdir();
    let store = store_in(&temporary);
    let (id, _) = long_session(&store, 40);
    let cache = store.session_dir(id).join(VIEW_FILE);
    assert!(cache.is_file(), "a run end writes the cache");
    let expected = expected(&store, id);
    assert!(store.evict(id).expect("evict"));

    let opens = store.log_open_count(id);
    assert_eq!(cold_answers(&store, id), expected);
    assert_eq!(
        store.log_open_count(id),
        opens,
        "the log is not parsed whole"
    );
    assert!(!store.is_resident(id), "a view opens nothing");
}

#[test]
fn a_cold_tail_goes_live_where_its_events_end() {
    let temporary = private_tempdir();
    let store = store_in(&temporary);
    let (id, run) = long_session(&store, 40);
    assert!(store.evict(id).expect("evict"));

    let (answer, mut tail) = store
        .subscribe_tail(id, EventsView::Display, BUDGETS[1], Some(TailOwner(1)))
        .expect("live answer");
    let tip = answer.events.last().expect("events").seq;
    assert!(!store.is_resident(id));
    // The next append reopens the session; the tail gets it, and only it.
    append(&store, id, run, filler(9_999));
    match tail.try_recv().expect("the appended event") {
        EventSubscriptionMessage::Event { event } => assert_eq!(event.seq, tip + 1),
        other => panic!("{other:?}"),
    }
    assert!(tail.try_recv().is_err());
}

#[test]
fn a_resident_session_answers_from_memory_and_goes_live() {
    let temporary = private_tempdir();
    let store = store_in(&temporary);
    let (id, run) = long_session(&store, 4);
    let expected = expected(&store, id);
    let (answer, mut tail) = store
        .subscribe_tail(id, EventsView::Display, BUDGETS[0], None)
        .expect("live answer");
    assert_eq!(answer, expected[0]);
    let tip = answer.events.last().expect("events").seq;
    append(&store, id, run, filler(9_999));
    match tail.try_recv().expect("the appended event") {
        EventSubscriptionMessage::Event { event } => assert_eq!(event.seq, tip + 1),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_view_cache_that_no_longer_matches_the_log_is_not_used() {
    let temporary = private_tempdir();
    let store = store_in(&temporary);
    let (id, _) = long_session(&store, 40);
    let cache = store.session_dir(id).join(VIEW_FILE);
    let written = fs::read(&cache).expect("cache");
    // A revert into the second run, and a different history after it.
    store.truncate(id, 40).expect("revert");
    let (_, run, _) = store
        .get(id)
        .expect("session")
        .log
        .last_run_started()
        .expect("a run");
    for index in 0..50 {
        append(&store, id, run, filler(index));
    }
    let expected = expected(&store, id);
    assert!(store.evict(id).expect("evict"));
    fs::write(&cache, &written).expect("stale cache");
    assert_eq!(cold_answers(&store, id), expected);

    fs::write(&cache, b"{not json").expect("corrupt cache");
    assert_eq!(cold_answers(&store, id), expected);
    fs::remove_file(&cache).expect("no cache");
    assert_eq!(cold_answers(&store, id), expected);
}

#[test]
fn a_cold_answer_of_a_log_without_a_cache_parses_it_and_writes_one() {
    let temporary = private_tempdir();
    let store = store_in(&temporary);
    let (id, _) = long_session(&store, 40);
    let cache = store.session_dir(id).join(VIEW_FILE);
    let expected = expected(&store, id);
    assert!(store.evict(id).expect("evict"));
    fs::remove_file(&cache).expect("no cache");
    // Another process: nothing is written into a tree it does not own.
    drop(store);
    let store = store_in(&temporary);
    assert_eq!(cold_answers(&store, id), expected);
    assert!(!cache.exists());
    // Owned here: the parse leaves a cache behind.
    store.open_for_write(id).expect("adopt");
    assert!(store.evict(id).expect("evict"));
    fs::remove_file(&cache).ok();
    let opens = store.log_open_count(id);
    assert_eq!(cold_answers(&store, id), expected);
    assert_eq!(store.log_open_count(id), opens + 1);
    assert!(cache.is_file());
    assert_eq!(cold_answers(&store, id), expected);
    assert_eq!(store.log_open_count(id), opens + 1);
}

/// The `coding` golden history as history format 1 wrote it: three runs,
/// tool calls, and a 66 KB tool result.
const CODING_V1: &str = include_str!(
    "../../../../engine/tests/fixtures/history/1/coding/01a152fa-2785-7822-b056-5a3ad818855f/events.jsonl"
);

/// The format-1 `coding` history with an ACP agent's live state among its
/// events (a presentation after each call starts, a context use after each
/// attempt starts), converted to history format 2 in `dir`, the folder of
/// its root: a log with values in `blobs/` and `record_omitted` records.
fn converted_coding(dir: &Path) -> (SessionId, std::path::PathBuf) {
    let events = CODING_V1
        .lines()
        .map(|line| serde_json::from_str::<cookie_agent_protocol::StoredEvent>(line).unwrap())
        .collect::<Vec<_>>();
    let id = events[0].session_id;
    let mut mixed = Vec::new();
    for event in events {
        let live = match &event.payload {
            EventPayload::ToolCallStarted { start } => {
                Some(cookie_agent_protocol::AcpSessionUpdate {
                    tool_presentation: Some(cookie_agent_protocol::AcpToolPresentation {
                        tool_call_id: start.tool_call_id,
                        presentation: cookie_agent_protocol::PreparedPresentation::new(
                            SafeDisplayText::new("a call, refined").unwrap(),
                            None,
                        ),
                    }),
                    ..Default::default()
                })
            }
            EventPayload::ModelAttemptStarted { .. } => {
                Some(cookie_agent_protocol::AcpSessionUpdate {
                    context: Some(cookie_agent_protocol::AcpContextUsage {
                        used: event.seq * 100,
                        size: Some(200_000),
                    }),
                    ..Default::default()
                })
            }
            _ => None,
        };
        let template = event.clone();
        mixed.push(event);
        if let Some(update) = live {
            mixed.push(cookie_agent_protocol::StoredEvent {
                payload: EventPayload::AcpSessionUpdated { update },
                ..template
            });
        }
    }
    let mut log = String::new();
    for (index, mut event) in mixed.into_iter().enumerate() {
        event.seq = index as u64 + 1;
        log.push_str(
            &cookie_agent_protocol::write_stored_history(|| serde_json::to_string(&event)).unwrap(),
        );
        log.push('\n');
    }
    create_private_test_dir_all(dir);
    write_private_test_file(&dir.join(EVENTS_FILE), &log);
    // A view cache of the old log goes with the conversion.
    write_private_test_file(&dir.join(VIEW_FILE), b"{}");
    let conversion = super::super::convert::convert_tree(id, dir).expect("conversion");
    assert_eq!(conversion.converted.len(), 1);
    assert!(
        !dir.join(VIEW_FILE).exists(),
        "the conversion drops the view cache"
    );
    (id, dir.join(EVENTS_FILE))
}

#[test]
fn a_format_2_log_read_from_any_line_is_the_loaders_and_answers_the_same_window() {
    let temporary = private_tempdir();
    let dir = temporary.path().join("root");
    let (id, path) = converted_coding(&dir);
    let text = fs::read_to_string(&path).expect("converted log");
    assert!(text.contains("\"record_omitted\""), "live state is omitted");
    assert!(text.contains("_blob\""), "values moved to blobs");

    // Read whole, so it knows where every line starts: a native window would
    // let go of those before its checkpoint's context.
    let log = crate::events::EventLog::parsed_read_only(path.clone(), id).expect("full load");
    assert!(log.diagnostics().is_empty(), "{:?}", log.diagnostics());
    let events = log.event_snapshot();
    let total: usize = events
        .iter()
        .map(|event| serde_json::to_string(&**event).unwrap().len())
        .sum();
    let mut moved_values_read = 0;
    for (index, event) in events.iter().enumerate() {
        let offset = log.line_start(event.seq).expect("line");
        let read = crate::events::read_records_from(&path, offset)
            .expect("read")
            .expect("every line reads as the loader reads it");
        assert_eq!(
            read.iter()
                .map(|event| Arc::new(event.clone()))
                .collect::<Vec<_>>(),
            events[index..].to_vec(),
            "from seq {}",
            event.seq
        );
        if text
            .lines()
            .nth(index)
            .is_some_and(|line| line.contains("_blob\""))
        {
            moved_values_read += 1;
        }
        if index == 0
            || !matches!(
                event.payload,
                EventPayload::RunStarted { .. } | EventPayload::UserInputSubmitted { .. }
            )
        {
            continue;
        }
        let header = display_view::state_events(&events[..index]);
        let suffix = read.into_iter().map(Arc::new).collect::<Vec<_>>();
        for budget in [total / 12, total / 5, total / 2] {
            if let Some(window) =
                display_view::tail_window_after(&header, &suffix, EventsView::Display, budget)
            {
                assert_eq!(
                    window,
                    display_view::tail_window(&events, EventsView::Display, budget),
                    "from seq {}, budget {budget}",
                    event.seq
                );
            }
        }
    }
    assert!(moved_values_read > 0);
    // A missing blob is the loader's to report: the partial read declines.
    for entry in fs::read_dir(dir.join("blobs")).expect("blobs") {
        fs::remove_file(entry.expect("blob").path()).expect("remove blob");
    }
    assert_eq!(
        crate::events::read_records_from(&path, 0).expect("read"),
        None
    );
}

#[test]
fn a_view_cache_of_another_history_format_is_not_used() {
    let temporary = private_tempdir();
    let store = store_in(&temporary);
    let (id, _) = long_session(&store, 40);
    let cache = store.session_dir(id).join(VIEW_FILE);
    let expected = expected(&store, id);
    assert!(store.evict(id).expect("evict"));
    let mut written: serde_json::Value =
        serde_json::from_slice(&fs::read(&cache).expect("cache")).expect("cache json");
    written["history_format"] =
        serde_json::json!(cookie_agent_protocol::OLDEST_CURRENT_HISTORY_FORMAT - 1);
    fs::write(&cache, serde_json::to_vec(&written).unwrap()).expect("older cache");
    let opens = store.log_open_count(id);
    assert_eq!(cold_answers(&store, id), expected);
    assert_eq!(
        store.log_open_count(id),
        opens + 1,
        "the log is parsed instead"
    );
}

const PAGE: EventsView = EventsView::Display;

fn tail_cursor(store: &SessionStore, id: SessionId) -> u64 {
    store
        .snapshot_tail(id, PAGE, BUDGETS[1])
        .unwrap()
        .window
        .unwrap()
        .older_cursor
        .unwrap()
}

fn compare_page(store: &SessionStore, id: SessionId, before: u64, hit: bool) -> Option<u64> {
    let path = store.session_dir(id).join(EVENTS_FILE);
    let full = crate::events::EventLog::parsed_read_only(path, id).unwrap();
    let expected = full.older_page(before, PAGE, BUDGETS[1], true).unwrap();
    let page = store.page_from_tail(id, before, PAGE, BUDGETS[1], true);
    assert_eq!(page.is_some(), hit);
    let page = page.unwrap_or_else(|| {
        let log = store.readable_log(id).unwrap();
        assert_eq!(log.diagnostics(), full.diagnostics());
        log.older_page(before, PAGE, BUDGETS[1], true).unwrap()
    });
    assert_eq!(page.window, expected.window);
    assert_eq!(page.header_at_end, expected.header_at_end);
    page.window.older_cursor
}

#[test]
fn single_events_match_the_loader_before_and_after_a_cold_tail() {
    let temporary = private_tempdir();
    let owner = store_in(&temporary);
    let (id, run) = long_session(&owner, 40);
    append(&owner, id, run, filler(9_999));
    let dir = owner.session_dir(id);
    let marks = dir.join(crate::events::page_file::FILE);
    let full = crate::events::EventLog::parsed_read_only(dir.join(EVENTS_FILE), id).unwrap();
    let events = full.event_snapshot();
    let tip = events.last().unwrap().seq;
    let store = store_in(&temporary);
    for tail in [false, true] {
        if tail {
            tail_cursor(&store, id);
        }
        let marked = fs::read_to_string(&marks).unwrap();
        let boundaries = marked.lines().map(|line| {
            serde_json::from_str::<serde_json::Value>(line).unwrap()["at"]["seq"]
                .as_u64()
                .unwrap()
        });
        for seq in (1..tip)
            .step_by(41)
            .chain(boundaries.flat_map(|s| [s - 1, s, s + 1]))
            .chain([tip])
        {
            assert_eq!(
                store.event_from_bookmark(id, seq).as_ref(),
                Some(&events[(seq - 1) as usize]),
                "seq {seq}, tail {tail}"
            );
        }
        for seq in [0, tip + 1, u64::MAX] {
            assert!(store.event_from_bookmark(id, seq).is_none());
        }
        assert_eq!(store.log_open_count(id), 0);
    }
    assert!(owner.event_from_bookmark(id, tip).is_none());
    fs::remove_file(marks).unwrap();
    assert_eq!(store.event_from_bookmark(id, tip).as_ref(), events.last());
    assert!(store.event_from_bookmark(id, 10).is_none());
    append(&owner, id, run, filler(10_000));
    assert!(store.event_from_bookmark(id, tip).is_none());
    tail_cursor(&store, id);
    assert!(store.event_from_bookmark(id, tip).is_some());
    owner.truncate(id, tip - 1).unwrap();
    append(&owner, id, run, filler(11_111));
    assert!(store.event_from_bookmark(id, tip).is_none());
    let replacement = store
        .readable_log(id)
        .unwrap()
        .history_range(tip..=tip)
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    assert_ne!(&replacement, events.last().unwrap());
    tail_cursor(&store, id);
    assert!(
        store.event_from_bookmark(id, tip).is_none(),
        "reuse an open log"
    );
}

#[test]
fn single_events_leave_bad_marks_and_broken_lines_to_the_loader() {
    let temporary = private_tempdir();
    let owner = store_in(&temporary);
    let (id, _) = long_session(&owner, 40);
    let dir = owner.session_dir(id);
    let file = dir.join(crate::events::page_file::FILE);
    let path = dir.join(EVENTS_FILE);
    drop(owner);
    let store = store_in(&temporary);
    let marks = fs::read_to_string(&file).unwrap();
    let first: serde_json::Value = serde_json::from_str(marks.lines().next().unwrap()).unwrap();
    let seq = first["at"]["seq"].as_u64().unwrap();
    let end = first["at"]["end"].as_u64().unwrap() as usize;
    for key in ["seq", "start", "end"] {
        let mut mark = first.clone();
        mark["at"][key] = serde_json::json!(mark["at"][key].as_u64().unwrap() + 1);
        fs::write(&file, format!("{mark}\n")).unwrap();
        assert!(store.event_from_bookmark(id, seq + 3).is_none());
    }
    let mut mark = first.clone();
    mark["at"]["timestamp"] = serde_json::json!("1970-01-01T00:00:00Z");
    fs::write(&file, format!("{mark}\n")).unwrap();
    assert!(store.event_from_bookmark(id, seq).is_none());
    fs::write(file, marks).unwrap();
    let mut bytes = fs::read(&path).unwrap();
    // A request across a long gap must not read beyond the page budget.
    let mut wide = bytes[..end].to_vec();
    wide.resize(end + 4 * 1024 * 1024, b' ');
    wide.extend_from_slice(&bytes[end..]);
    fs::write(&path, wide).unwrap();
    assert!(store.event_from_bookmark(id, seq + 1).is_none());
    assert!(store.event_from_bookmark(id, seq).is_some());
    bytes[end] = 0xff;
    fs::write(&path, &bytes).unwrap();
    assert!(
        store.event_from_bookmark(id, seq).is_some(),
        "stop at target"
    );
    assert!(store.event_from_bookmark(id, seq + 2).is_none());
    fs::write(&path, &bytes[..end - 1]).unwrap();
    assert!(store.event_from_bookmark(id, seq).is_none());
    let fallback = store.readable_log(id).unwrap();
    assert!(fallback.history_range(seq..=seq).unwrap().next().is_none());
    assert_eq!(fs::metadata(path).unwrap().len(), end as u64 - 1);
}

#[test]
fn cold_pages_cover_an_unfinished_run_then_fall_back_before_the_tail() {
    let temporary = private_tempdir();
    let owner = store_in(&temporary);
    let (id, run) = long_session(&owner, 40);
    for i in 0..12 {
        append(&owner, id, run, filler(i));
    }
    let store = store_in(&temporary);
    let tip = owner.get(id).unwrap().meta.last_event_seq;
    // A log written before page bookmarks existed.
    fs::remove_file(owner.session_dir(id).join(crate::events::page_file::FILE)).unwrap();
    assert!(
        store
            .page_from_tail(id, tip, PAGE, BUDGETS[0], true)
            .is_none()
    );
    let before = tail_cursor(&store, id);
    compare_page(&store, id, tip, true);
    let next = compare_page(&store, id, before, true).unwrap();
    assert_eq!(store.log_open_count(id), 0);
    assert!(
        store
            .page_from_tail(id, before, PAGE, usize::MAX, false)
            .is_none()
    );
    assert!(store.page_from_tail(id, u64::MAX, PAGE, 1, false).is_none());
    let mut cursor = Some(next);
    let mut fell_back = false;
    while let Some(before) = cursor {
        let hit = store
            .page_from_tail(id, before, PAGE, BUDGETS[1], true)
            .is_some();
        assert!(!fell_back || !hit);
        fell_back |= !hit;
        cursor = compare_page(&store, id, before, hit);
    }
    assert!(fell_back);
    assert_eq!(store.log_open_count(id), 1);
}

#[test]
fn cold_pages_reject_an_append_then_a_revert_and_reused_sequences() {
    let temporary = private_tempdir();
    let owner = store_in(&temporary);
    let (id, run) = long_session(&owner, 40);
    let store = store_in(&temporary);
    let before = tail_cursor(&store, id);
    let next = compare_page(&store, id, before, true).unwrap();
    append(&owner, id, run, filler(9_999));
    compare_page(&store, id, next, false);
    let store = store_in(&temporary);
    let before = tail_cursor(&store, id);
    compare_page(&store, id, before, true);
    owner.truncate(id, before - 10).unwrap();
    let (_, run, _) = owner.get(id).unwrap().log.last_run_started().unwrap();
    for i in 0..15 {
        append(&owner, id, run, filler(8000 + i));
    }
    compare_page(&store, id, before, false);
}

#[test]
fn cold_pages_reject_even_a_same_size_replacement_then_truncation() {
    let temporary = private_tempdir();
    let owner = store_in(&temporary);
    let (id, _) = long_session(&owner, 40);
    let path = owner.session_dir(id).join(EVENTS_FILE);
    drop(owner);
    let store = store_in(&temporary);
    let before = tail_cursor(&store, id);
    compare_page(&store, id, before, true);
    for (from, to) in [("x", "y"), ("y", "z")] {
        let old = fs::metadata(&path).unwrap();
        let replacement = path.with_extension("new");
        let text = fs::read_to_string(&path)
            .unwrap()
            .replace(&from.repeat(1000), &to.repeat(1000));
        write_private_test_file(&replacement, text);
        let file = fs::OpenOptions::new()
            .write(true)
            .open(&replacement)
            .unwrap();
        assert_eq!(file.metadata().unwrap().len(), old.len());
        file.set_modified(old.modified().unwrap()).unwrap();
        drop(file);
        fs::rename(&replacement, &path).unwrap();
        compare_page(&store, id, before, false);
    }
    let store = store_in(&temporary);
    let before = tail_cursor(&store, id);
    compare_page(&store, id, before, true);
    let bytes = fs::read(&path).unwrap();
    fs::write(&path, &bytes[..bytes.len() / 2]).unwrap();
    compare_page(&store, id, before, false);
}

#[test]
fn cold_pages_leave_skipped_records_and_torn_tails_to_the_loader() {
    let temporary = private_tempdir();
    let owner = store_in(&temporary);
    let (id, _) = long_session(&owner, 40);
    let path = owner.session_dir(id).join(EVENTS_FILE);
    drop(owner);
    let store = store_in(&temporary);
    let before = tail_cursor(&store, id);
    compare_page(&store, id, before, true);
    let cache = path.with_file_name(VIEW_FILE);
    let good = fs::read(&cache).unwrap();
    let mut missing_header: serde_json::Value = serde_json::from_slice(&good).unwrap();
    missing_header["header"] = serde_json::json!([]);
    fs::write(&cache, serde_json::to_vec(&missing_header).unwrap()).unwrap();
    let reader = store_in(&temporary);
    tail_cursor(&reader, id);
    compare_page(&reader, id, before, false);
    fs::write(cache, good).unwrap();

    let mut bytes = fs::read(&path).unwrap();
    bytes.extend_from_slice(b"{\"seq\":");
    fs::write(&path, &bytes).unwrap();
    let store = store_in(&temporary);
    tail_cursor(&store, id);
    compare_page(&store, id, before, false);
    // Corrupt a complete record *inside* the requested older page.
    let at = bytes
        .split_inclusive(|&b| b == b'\n')
        .take((before - 5) as usize)
        .map(<[u8]>::len)
        .sum::<usize>();
    let at = bytes[..at]
        .windows(1000)
        .rposition(|part| part == [b'x'; 1000])
        .unwrap();
    bytes[at] = 0xff;
    fs::write(&path, &bytes).unwrap();
    let store = store_in(&temporary);
    tail_cursor(&store, id);
    compare_page(&store, id, before, false);
    assert!(
        store
            .readable_log(id)
            .unwrap()
            .diagnostics()
            .iter()
            .any(|d| d.skipped)
    );
    assert_eq!(fs::read(&path).unwrap(), bytes);
}

#[test]
fn cold_pages_with_a_concurrent_writer_process() {
    use std::process::Command;
    const ROOT: &str = "COOKIE_TEST_PAGE_WRITER";
    if let Some(root) = std::env::var_os(ROOT) {
        let root = Path::new(&root);
        let owner = SessionStore::open(&root.join("data"), &root.join("workspace")).unwrap();
        let id = std::env::var("COOKIE_TEST_PAGE_ID")
            .unwrap()
            .parse()
            .unwrap();
        owner.open_for_write(id).unwrap();
        let (_, run, _) = owner.get(id).unwrap().log.last_run_started().unwrap();
        for i in 0..20 {
            append(&owner, id, run, filler(8000 + i));
            thread::sleep(std::time::Duration::from_millis(2));
        }
        return;
    }
    let temporary = private_tempdir();
    let owner = store_in(&temporary);
    let (id, _) = long_session(&owner, 40);
    drop(owner);
    let store = store_in(&temporary);
    let before = tail_cursor(&store, id);
    compare_page(&store, id, before, true);
    let path = store.session_dir(id).join(EVENTS_FILE);
    let expected = crate::events::EventLog::parsed_read_only(path, id)
        .unwrap()
        .older_page(before, PAGE, BUDGETS[1], true)
        .unwrap();
    let mut writer = Command::new(std::env::current_exe().unwrap())
        .arg("cold_pages_with_a_concurrent_writer_process")
        .env(ROOT, temporary.path())
        .env("COOKIE_TEST_PAGE_ID", id.to_string())
        .spawn()
        .unwrap();
    while writer.try_wait().unwrap().is_none() {
        if let Some(page) = store.page_from_tail(id, before, PAGE, BUDGETS[1], true) {
            assert_eq!(page.window, expected.window);
            assert_eq!(page.header_at_end, expected.header_at_end);
        } else {
            break;
        }
    }
    assert!(writer.wait().unwrap().success());
    compare_page(&store, id, before, false);
}

/// Frozen logs are much shorter than a production view. Reproduce the
/// bookmark at a smaller budget in memory, never writing into the fixtures.
#[test]
fn cold_pages_match_a_full_parse_on_every_golden_tree() {
    use super::super::view::TailIndex;
    use crate::events::EventLog;

    fn visit(dir: &Path, hits: &mut usize) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(&path, hits);
            } else if path.file_name().unwrap() == EVENTS_FILE {
                *hits += compare(&path);
            }
        }
    }
    fn compare(path: &Path) -> usize {
        let lines = fs::read_to_string(path).unwrap();
        let first: serde_json::Value = serde_json::from_str(lines.lines().next().unwrap()).unwrap();
        let id = first["session_id"].as_str().unwrap().parse().unwrap();
        let full = EventLog::parsed_read_only(path.to_owned(), id).unwrap();
        let fallback = EventLog::open_read_only(path.to_owned(), id).unwrap();
        let events = full.event_snapshot();
        let index = TailIndex::for_test(path, &full);
        if first["payload"]["history_format"].as_u64()
            < Some(cookie_agent_protocol::LEAN_HISTORY_FORMAT.into())
        {
            assert!(index.is_none(), "legacy log {}", path.display());
        }
        if index.is_some() {
            let log = EventLog::open(path.to_owned(), id).unwrap();
            note_runs(&log, &full);
        }
        let mut hits = 0;
        for view in [EventsView::Display, EventsView::Full] {
            let mut cursor = Some(events.last().unwrap().seq + 1);
            while let Some(before) = cursor {
                let budget = if index.is_some() {
                    16 * 1024
                } else {
                    256 * 1024
                };
                let expected = display_view::older_page(&events, before, view, budget);
                let end = events.partition_point(|event| event.seq < before);
                let page = match index
                    .as_ref()
                    .and_then(|i| i.page(path, before, view, budget, true))
                {
                    Some(page) => {
                        hits += 1;
                        page
                    }
                    None => fallback.older_page(before, view, budget, true).unwrap(),
                };
                assert_eq!(page.window, expected, "{} {before}", path.display());
                assert_eq!(
                    page.header_at_end,
                    Some(display_view::state_events(&events[..end]))
                );
                cursor = page.window.older_cursor;
            }
        }
        hits
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let temporary = private_tempdir();
    let short = temporary.path().join(EVENTS_FILE);
    fs::copy(
        root.join("tests/fixtures/events-current-delegation.jsonl"),
        &short,
    )
    .unwrap();
    let mut hits = compare(&short);
    let copy = temporary.path().join("history");
    super::state_file::copy_directory(&root.join("../engine/tests/fixtures/history"), &copy);
    visit(&copy, &mut hits);
    assert!(hits > 0);
}

#[test]
fn cold_pages_persist_only_changes_and_cover_the_oldest_cursor() {
    use cookie_agent_protocol::{HeldReason, Open, RunOutcome};
    super::super::skip_reference_fold();
    let temporary = private_tempdir();
    let owner = store_in(&temporary);
    let id = persist_test_session(&owner);
    let dir = owner.session_dir(id);
    let file = dir.join(crate::events::page_file::FILE);
    let (mut run, model, _, fingerprint, started) = fuzz_scaffolding(&owner, id);
    let selection = crate::test_support::run_selection("test");
    let queued = ClientRunId::new("later").unwrap();
    let runless = |payload| owner.append(id, None, fuzz_origin(), payload).unwrap();
    runless(EventPayload::UserInputQueued {
        content: "wait".into(),
        selection: selection.clone(),
        client_run_id: queued.clone(),
    });
    let mut initial = vec![];
    for i in 0..32 {
        let attempt_id = AttemptId::new_v7();
        append(
            &owner,
            id,
            run,
            EventPayload::ModelAttemptStarted {
                attempt_id,
                attempt_ordinal: 1,
                fallback_index: 0,
                retry_ordinal: 0,
                resolved_model: model.clone(),
                prompt_fingerprint: fingerprint.clone(),
            },
        );
        append(
            &owner,
            id,
            run,
            EventPayload::ModelToolsPublished {
                attempt_id,
                tool_names: vec![format!("t{i}")],
                deferred_tool_names: vec![],
            },
        );
        for _ in 0..8 {
            let mut payload = filler(i);
            if let EventPayload::Diagnostic { message, .. } = &mut payload {
                *message = message.repeat(12);
            }
            append(&owner, id, run, payload);
        }
        append(
            &owner,
            id,
            run,
            EventPayload::run_finished(RunOutcome::completed(None)),
        );
        if i == 17 {
            initial = fs::read(&file).unwrap();
            let mut torn = initial.clone();
            torn.extend_from_slice(b"{\"previous\":");
            fs::write(&file, torn).unwrap();
        }
        runless(EventPayload::AutomaticRunsHeld {
            reason: Open::Known(HeldReason::Stopped {}),
        });
        runless(EventPayload::SessionModelSelected {
            selection: selection.clone(),
        });
        let mut next = started.clone();
        if i == 15
            && let EventPayload::RunStarted { client_run_id, .. } = &mut next
        {
            client_run_id.clone_from(&queued);
        }
        run = RunId::new_v7();
        append(&owner, id, run, next);
        append(
            &owner,
            id,
            run,
            EventPayload::UserInputSubmitted {
                content: "go".into(),
                client_input_id: None,
            },
        );
    }
    let marks = fs::read_to_string(&file).unwrap();
    assert!(marks.as_bytes().starts_with(&initial));
    assert!(!marks.contains("composed_prompt"));
    assert!(marks.lines().count() > 6);
    let reader = store_in(&temporary);
    let before = tail_cursor(&reader, id);
    let full = crate::events::EventLog::parsed_read_only(dir.join(EVENTS_FILE), id).unwrap();
    for view in [EventsView::Display, EventsView::Full] {
        let mut cursor = Some(before);
        while let Some(next) = cursor {
            let page = reader
                .page_from_tail(id, next, view, BUDGETS[1], true)
                .unwrap();
            let expected = full.older_page(next, view, BUDGETS[1], true).unwrap();
            assert_eq!(page.window, expected.window);
            assert_eq!(page.header_at_end, expected.header_at_end);
            cursor = page.window.older_cursor;
        }
    }
    assert_eq!(reader.log_open_count(id), 0);
    // A bad position cannot serve the page whose header depends on it.
    let mut lines = marks
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    let probe = lines[1]["at"]["seq"].as_u64().unwrap() + 6;
    assert!(reader.page_from_tail(id, probe, PAGE, 1, false).is_some());
    lines[1]["at"]["timestamp"] = serde_json::json!("1970-01-01T00:00:00Z");
    let broken = lines.iter().map(|l| format!("{l}\n")).collect::<String>();
    fs::write(&file, broken).unwrap();
    assert!(reader.page_from_tail(id, probe, PAGE, 1, true).is_none());
    owner.truncate(id, before - 10).unwrap();
    assert!(!file.exists());
    compare_page(&reader, id, before, false);
}

#[test]
fn cold_pages_across_native_checkpoints_match_the_whole_log() {
    use super::super::view::TailIndex;
    use crate::events::{EventLog, synthetic};
    let temporary = private_tempdir();
    let path = temporary.path().join(synthetic::SESSION).join(EVENTS_FILE);
    let mut mix = synthetic::Mix::largest_times(0.25).native();
    mix.delegations = 0.;
    synthetic::write_file(&mix, &path).unwrap();
    let id = synthetic::SESSION.parse().unwrap();
    let log = EventLog::open(path.clone(), id).unwrap();
    assert!(log.window_for_test().is_some());
    let full = EventLog::parsed_read_only(path.clone(), id).unwrap();
    let events = full.event_snapshot();
    note_runs(&log, &full);
    let index = TailIndex::for_test(&path, &full).unwrap();
    let mut cursor = Some(events.last().unwrap().seq);
    let mut pages = 0;
    while let Some(before) = cursor {
        let page = index.page(&path, before, PAGE, BUDGETS[1], true).unwrap();
        let expected = display_view::older_page(&events, before, PAGE, BUDGETS[1]);
        assert_eq!(page.window, expected);
        let end = events.partition_point(|e| e.seq < before);
        assert_eq!(
            page.header_at_end,
            Some(display_view::state_events(&events[..end]))
        );
        pages += 1;
        cursor = page.window.older_cursor;
    }
    assert!(pages > 5);
}

// Simulate view advances on an already-written log, including a windowed one.
fn note_runs(log: &crate::events::EventLog, full: &crate::events::EventLog) {
    let events = full.event_snapshot();
    let mut fold = display_view::StateEventsFold::default();
    for event in events.iter() {
        if matches!(event.payload, EventPayload::RunStarted { .. })
            && let Some(offset) = full.line_start(event.seq)
        {
            let _ = log.note_page(
                event.seq,
                event.timestamp,
                offset,
                &fold.checkpoint(),
                log.cut_count(),
            );
        }
        fold.observe(event);
    }
}

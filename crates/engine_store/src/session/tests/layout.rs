//! Session storage layout v3: month folders and the activity journals
//! (`docs/site/specs/session-storage-v3.md` sections 4 and 5).

use std::collections::HashSet;

use jiff::Timestamp;

use super::super::{
    ACTIVITY_DIR, LAYOUT_MARKER_FILE, LAYOUT_VERSION, ListWindow, Month, read_layout, root_dir_in,
};
use super::*;

fn at(text: &str) -> Timestamp {
    text.parse().expect("test timestamp")
}

/// A UUIDv7 session id whose timestamp is `time`.
fn id_at(time: Timestamp) -> SessionId {
    let seconds = u64::try_from(time.as_second()).expect("a time after 1970");
    SessionId(uuid::Uuid::new_v7(uuid::Timestamp::from_unix(
        uuid::NoContext,
        seconds,
        0,
    )))
}

fn month(text: &str) -> Month {
    Month::parse(text).expect("test month")
}

fn open_store(data: &Path) -> Arc<SessionStore> {
    SessionStore::open(data, &data.join("workspace")).expect("session store")
}

fn sessions(data: &Path) -> std::path::PathBuf {
    data.join(SESSIONS_ROOT_DIR)
}

fn listed_ids(list: &[cookie_agent_protocol::SessionMeta]) -> Vec<SessionId> {
    let mut ids = list.iter().map(|meta| meta.session_id).collect::<Vec<_>>();
    ids.sort();
    ids
}

fn sorted(mut ids: Vec<SessionId>) -> Vec<SessionId> {
    ids.sort();
    ids
}

#[test]
fn a_months_boundaries_are_utc() {
    assert_eq!(Month::of(at("2026-10-31T23:59:59Z")), month("2026-10"));
    assert_eq!(Month::of(at("2026-11-01T00:00:00Z")), month("2026-11"));
    // Still October in UTC, though November in UTC+1.
    assert_eq!(Month::of(at("2026-10-31T23:30:00Z")), month("2026-10"));
    assert_eq!(month("2026-01").previous(), month("2025-12"));
    assert_eq!(month("2026-03").start(), at("2026-03-01T00:00:00Z"));
    assert_eq!(month("2026-03").to_string(), "2026-03");
    for name in [
        "2026-13", "2026-00", "2026-1", "26-01", "2026-01x", "abcd-ef",
    ] {
        assert_eq!(Month::parse(name), None, "{name}");
    }
}

#[test]
fn a_roots_month_comes_from_its_uuid_v7_timestamp() {
    assert_eq!(
        Month::of_id(id_at(at("2026-08-31T23:59:59Z"))),
        Some(month("2026-08"))
    );
    assert_eq!(
        Month::of_id(id_at(at("2026-09-01T00:00:00Z"))),
        Some(month("2026-09"))
    );
    assert_eq!(
        Month::of_id(SessionId(uuid::Uuid::from_u128(0x1234))),
        None,
        "an id that is not a UUIDv7 names no month"
    );
}

#[test]
fn roots_are_filed_by_month_and_children_under_their_root() {
    let temporary = private_tempdir();
    let data = temporary.path().join("data");
    let store = open_store(&data);
    let root = persist_test_session_with_id(
        &store,
        id_at(at("2026-08-15T12:00:00Z")),
        SessionOrigin::Root,
    );
    let child = persist_test_session_with_id(
        &store,
        id_at(at("2026-10-02T08:00:00Z")),
        delegated_origin(root, root, 1),
    );
    // Roots in later months, which a child's lookup passes over.
    for time in ["2026-09-03T00:00:00Z", "2026-10-01T00:00:00Z"] {
        persist_test_session_with_id(&store, id_at(at(time)), SessionOrigin::Root);
    }
    let root_dir = sessions(&data).join("2026-08").join(root.to_string());
    assert_eq!(store.session_dir(root), root_dir);
    assert_eq!(
        store.session_dir(child),
        root_dir.join(SUBAGENTS_DIR).join(child.to_string()),
        "a child stays under its root, whatever its own month"
    );
    drop(store);

    let cold = open_store(&data);
    assert_eq!(
        cold.resolve_dir(child).expect("the child is found"),
        root_dir.join(SUBAGENTS_DIR).join(child.to_string())
    );
    assert_eq!(cold.root_of(child).expect("its root"), root);
}

#[test]
fn a_newer_store_is_refused_naming_the_build_it_needs() {
    for (layout, named) in [
        (
            serde_json::json!({"version": LAYOUT_VERSION + 1, "history_format": 1, "build": "9.1.0"}),
            "cookie 9.1.0 or newer",
        ),
        (
            serde_json::json!({
                "version": LAYOUT_VERSION,
                "history_format": cookie_agent_protocol::HISTORY_FORMAT + 1,
            }),
            "a newer cookie build",
        ),
    ] {
        let temporary = private_tempdir();
        let data = temporary.path().join("data");
        create_private_test_dir_all(&sessions(&data));
        write_private_test_file(
            &sessions(&data).join(LAYOUT_MARKER_FILE),
            serde_json::to_vec(&layout).expect("layout"),
        );
        let error = SessionStore::open(&data, temporary.path()).expect_err("a newer store");
        assert!(
            matches!(error, SessionError::NewerStore { .. }),
            "{error:?}"
        );
        assert!(error.to_string().contains(named), "{error}");
        assert_eq!(
            fs::read(sessions(&data).join(LAYOUT_MARKER_FILE)).expect("layout"),
            serde_json::to_vec(&layout).expect("layout"),
            "the refused store is left as it was"
        );
    }
}

/// Writes `lines` as the journal of `month` under `data`.
fn write_journal(data: &Path, month: &str, lines: &[serde_json::Value]) {
    let dir = sessions(data).join(ACTIVITY_DIR);
    create_private_test_dir_all(&dir);
    let text = lines
        .iter()
        .map(|line| format!("{line}\n"))
        .collect::<String>();
    fs::write(dir.join(format!("{month}.jsonl")), text).expect("journal");
}

/// The list entry of a fresh root, `title`d and last active at `time`.
fn entry(
    template: &cookie_agent_protocol::SessionMeta,
    title: &str,
    time: &str,
) -> serde_json::Value {
    let mut meta = template.clone();
    meta.session_id = SessionId::new_v7();
    meta.title = Some(SessionTitle::new(title).expect("title"));
    meta.last_activity = at(time);
    serde_json::to_value(meta).expect("entry")
}

fn retitled(entry: &serde_json::Value, title: &str, time: &str) -> serde_json::Value {
    let mut entry = entry.clone();
    entry["title"] = serde_json::json!(title);
    entry["last_activity"] = serde_json::json!(time);
    entry
}

fn tombstone(entry: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({"session_id": entry["session_id"], "deleted": true})
}

fn id_of(entry: &serde_json::Value) -> SessionId {
    entry["session_id"]
        .as_str()
        .expect("id")
        .parse()
        .expect("session id")
}

/// A current store with no sessions and no journal, and a list entry to
/// copy.
fn empty_store_and_template() -> (
    tempfile::TempDir,
    std::path::PathBuf,
    cookie_agent_protocol::SessionMeta,
) {
    let temporary = private_tempdir();
    let data = temporary.path().join("data");
    let store = open_store(&data);
    let template = store
        .get(persist_test_session(&store))
        .expect("template")
        .meta
        .clone();
    drop(store);
    for entry in fs::read_dir(sessions(&data)).expect("sessions").flatten() {
        if entry.path().is_dir() {
            fs::remove_dir_all(entry.path()).expect("empty the store");
        }
    }
    (temporary, data, template)
}

#[test]
fn the_newest_entry_wins_and_tombstones_hide() {
    let (_temporary, data, template) = empty_store_and_template();
    let kept = entry(&template, "old title", "2025-01-10T00:00:00Z");
    let deleted = entry(&template, "deleted", "2025-01-11T00:00:00Z");
    let retitled_twice = retitled(&kept, "newer title", "2025-02-01T00:00:00Z");
    write_journal(&data, "2025-01", &[kept.clone(), deleted.clone()]);
    write_journal(
        &data,
        "2025-02",
        &[
            retitled_twice,
            retitled(&kept, "newest title", "2025-02-02T00:00:00Z"),
        ],
    );
    write_journal(&data, "2025-03", &[tombstone(&deleted)]);

    let store = open_store(&data);
    let list = store.list_roots();
    assert_eq!(listed_ids(&list), vec![id_of(&kept)]);
    assert_eq!(
        list[0]
            .title
            .as_ref()
            .map(|title| title.as_str().to_owned()),
        Some("newest title".to_owned())
    );
}

#[test]
fn a_window_lists_recent_roots_and_pages_older_by_month() {
    let (_temporary, data, template) = empty_store_and_template();
    let january = entry(&template, "january", "2025-01-15T00:00:00Z");
    let march = entry(&template, "march", "2025-03-10T00:00:00Z");
    let april = entry(&template, "april", "2025-04-20T00:00:00Z");
    // Active in April again, though first journaled in January: it pages
    // with April.
    let revived = entry(&template, "revived", "2025-01-02T00:00:00Z");
    write_journal(&data, "2025-01", &[january.clone(), revived.clone()]);
    write_journal(&data, "2025-03", std::slice::from_ref(&march));
    write_journal(
        &data,
        "2025-04",
        &[
            april.clone(),
            retitled(&revived, "revived", "2025-04-02T00:00:00Z"),
        ],
    );
    let store = open_store(&data);
    let none = HashSet::new();

    let recent = store.list_roots_in(
        ListWindow {
            active_since: Some(at("2025-04-01T00:00:00Z")),
            before: None,
            archived: false,
        },
        &none,
    );
    // A window that starts mid-month pages the rest of that month, and
    // passes over a part of a month that holds nothing.
    let mid_april = store.list_roots_in(
        ListWindow {
            active_since: Some(at("2025-04-10T00:00:00Z")),
            before: None,
            archived: false,
        },
        &none,
    );
    assert_eq!(listed_ids(&mid_april.sessions), vec![id_of(&april)]);
    let rest_of_april = store.list_roots_in(
        ListWindow {
            active_since: None,
            before: mid_april.older,
            archived: false,
        },
        &none,
    );
    assert_eq!(listed_ids(&rest_of_april.sessions), vec![id_of(&revived)]);
    let past_an_empty_part = store.list_roots_in(
        ListWindow {
            active_since: None,
            before: Some(at("2025-03-02T00:00:00Z")),
            archived: false,
        },
        &none,
    );
    assert_eq!(
        listed_ids(&past_an_empty_part.sessions),
        vec![id_of(&january)],
        "March before the 2nd holds nothing, nor does February"
    );
    assert_eq!(
        listed_ids(&recent.sessions),
        sorted(vec![id_of(&april), id_of(&revived)])
    );
    assert_eq!(recent.older, Some(at("2025-04-01T00:00:00Z")));

    let page = store.list_roots_in(
        ListWindow {
            active_since: None,
            before: recent.older,
            archived: false,
        },
        &none,
    );
    assert_eq!(listed_ids(&page.sessions), vec![id_of(&march)]);
    assert_eq!(page.older, Some(at("2025-03-01T00:00:00Z")));

    // February has no journal: the next page is January's.
    let last = store.list_roots_in(
        ListWindow {
            active_since: None,
            before: page.older,
            archived: false,
        },
        &none,
    );
    assert_eq!(listed_ids(&last.sessions), vec![id_of(&january)]);
    assert_eq!(last.older, None, "nothing is older");

    let everything = store.list_roots_in(ListWindow::default(), &none);
    assert_eq!(everything.sessions.len(), 4);
    assert_eq!(everything.older, None);
}

#[test]
fn unread_and_busy_roots_are_listed_outside_the_window() {
    let temporary = private_tempdir();
    let data = temporary.path().join("data");
    let store = open_store(&data);
    let unread = persist_test_session(&store);
    let busy = persist_test_session(&store);
    let neither = persist_test_session(&store);
    assert_eq!(store.set_unread(&[unread], true), vec![unread]);
    drop(store);

    let cold = open_store(&data);
    // A window that starts next month reads no journal at all.
    let next_month = Timestamp::now()
        .checked_add(jiff::SignedDuration::from_hours(24 * 40))
        .expect("forty days on");
    let list = cold.list_roots_in(
        ListWindow {
            active_since: Some(next_month),
            before: None,
            archived: false,
        },
        &HashSet::from([busy]),
    );
    assert_eq!(listed_ids(&list.sessions), sorted(vec![unread, busy]));
    assert!(!listed_ids(&list.sessions).contains(&neither));
    for id in [unread, busy] {
        assert_eq!(cold.log_open_count(id), 0, "read from its metadata alone");
    }
}

#[test]
fn compaction_keeps_each_sessions_last_line_once_a_new_month_starts() {
    let (_temporary, data, template) = empty_store_and_template();
    let previous = Month::of(Timestamp::now()).previous().to_string();
    let renamed = entry(&template, "first", "2025-01-01T00:00:00Z");
    let deleted = entry(&template, "deleted", "2025-01-01T00:00:00Z");
    let lines = [
        renamed.clone(),
        deleted.clone(),
        retitled(&renamed, "second", "2025-01-02T00:00:00Z"),
        tombstone(&deleted),
        retitled(&renamed, "third", "2025-01-03T00:00:00Z"),
    ];
    write_journal(&data, &previous, &lines);

    // The first entry of this month compacts the previous month's journal.
    let store = open_store(&data);
    persist_test_session(&store);
    let compacted = fs::read_to_string(
        sessions(&data)
            .join(ACTIVITY_DIR)
            .join(format!("{previous}.jsonl")),
    )
    .expect("compacted journal")
    .lines()
    .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("line"))
    .collect::<Vec<_>>();
    assert_eq!(compacted, vec![tombstone(&deleted), lines[4].clone()]);

    // Later entries of this month leave it alone.
    let before = fs::read(
        sessions(&data)
            .join(ACTIVITY_DIR)
            .join(format!("{previous}.jsonl")),
    )
    .expect("journal");
    persist_test_session(&store);
    assert_eq!(
        fs::read(
            sessions(&data)
                .join(ACTIVITY_DIR)
                .join(format!("{previous}.jsonl"))
        )
        .expect("journal"),
        before
    );
}

#[test]
fn this_months_journal_is_compacted_once_it_far_outgrows_its_sessions() {
    let (_temporary, data, template) = empty_store_and_template();
    let month = Month::of(Timestamp::now()).to_string();
    let busy = entry(&template, "busy", "2025-01-01T00:00:00Z");
    let quiet = entry(&template, "quiet", "2025-01-01T00:00:00Z");
    let mut lines = vec![quiet.clone()];
    let mut bytes = 0;
    while bytes <= 4 * 1024 * 1024 {
        let line = retitled(
            &busy,
            &format!("turn {}", lines.len()),
            "2025-01-02T00:00:00Z",
        );
        bytes += line.to_string().len() + 1;
        lines.push(line);
    }
    write_journal(&data, &month, &lines);
    let path = sessions(&data)
        .join(ACTIVITY_DIR)
        .join(format!("{month}.jsonl"));
    let read = |path: &Path| {
        fs::read_to_string(path)
            .expect("journal")
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("line"))
            .collect::<Vec<_>>()
    };

    // A listing holds the month; the next entry compacts the journal.
    let store = open_store(&data);
    assert_eq!(listed_ids(&store.list_roots()).len(), 2);
    let added = persist_test_session(&store);
    let compacted = read(&path);
    let busy_lines = compacted
        .iter()
        .filter(|line| id_of(line) == id_of(&busy))
        .count();
    assert_eq!(busy_lines, 1);
    assert!(compacted.iter().any(|line| id_of(line) == added));
    assert!(compacted.contains(&quiet));
    assert!(compacted.contains(lines.last().expect("busy's last line")));
    assert_eq!(
        listed_ids(&store.list_roots()),
        sorted(vec![id_of(&busy), id_of(&quiet), added])
    );
    drop(store);
    assert_eq!(
        listed_ids(&open_store(&data).list_roots()),
        sorted(vec![id_of(&busy), id_of(&quiet), added])
    );
}

#[test]
fn a_deleted_root_leaves_the_listing_through_its_tombstone() {
    let temporary = private_tempdir();
    let data = temporary.path().join("data");
    let store = open_store(&data);
    let kept = persist_test_session(&store);
    let deleted = persist_test_session(&store);
    store
        .begin_tree_deletion(deleted)
        .expect("begin")
        .commit()
        .expect("delete");
    assert_eq!(listed_ids(&store.list_roots()), vec![kept]);
    drop(store);
    assert_eq!(listed_ids(&open_store(&data).list_roots()), vec![kept]);
}

#[test]
fn a_root_leaving_memory_journals_the_sequence_a_delete_checks() {
    let temporary = private_tempdir();
    let data = temporary.path().join("data");
    let store = open_store(&data);
    let root = persist_test_session(&store);
    // An event outside a run that changes nothing listed is not journaled
    // when it is appended.
    store
        .append(
            root,
            None,
            test_origin(),
            EventPayload::Diagnostic {
                source: cookie_agent_protocol::DiagnosticSource::engine("test").unwrap(),
                kind: cookie_agent_protocol::DiagnosticKind::new("note").unwrap(),
                message: "a note".into(),
                count: None,
                detail: None,
            },
        )
        .expect("diagnostic");
    let last_seq = store.get(root).expect("root").meta.last_event_seq;
    assert!(store.evict(root).expect("evict"));

    let cold = open_store(&data);
    let listed = cold
        .list_roots()
        .into_iter()
        .find(|meta| meta.session_id == root)
        .expect("listed");
    assert_eq!(listed.last_event_seq, last_seq);
}

#[test]
fn a_store_without_journals_or_a_readable_marker_is_checked_again() {
    let temporary = private_tempdir();
    let data = temporary.path().join("data");
    let store = open_store(&data);
    let root = persist_test_session(&store);
    drop(store);

    fs::remove_dir_all(sessions(&data).join(ACTIVITY_DIR)).expect("drop the journals");
    assert_eq!(listed_ids(&open_store(&data).list_roots()), vec![root]);

    fs::write(sessions(&data).join(LAYOUT_MARKER_FILE), b"{not json").expect("garble");
    fs::remove_dir_all(sessions(&data).join(ACTIVITY_DIR)).expect("drop the journals");
    assert_eq!(listed_ids(&open_store(&data).list_roots()), vec![root]);
    assert!(
        read_layout(&sessions(&data))
            .expect("a readable marker again")
            .is_some_and(|layout| layout.version == LAYOUT_VERSION)
    );
}

/// The first record of the log in `dir` declaring `format`, or no format.
fn declare_format(dir: &Path, format: Option<u32>) {
    let path = dir.join(EVENTS_FILE);
    let log = fs::read_to_string(&path).expect("log");
    let (first, rest) = log.split_once('\n').expect("a first line");
    let mut first = serde_json::from_str::<serde_json::Value>(first).expect("first line");
    match format {
        Some(format) => first["payload"]["history_format"] = format.into(),
        None => {
            first["payload"]
                .as_object_mut()
                .expect("payload")
                .remove("history_format");
        }
    }
    fs::write(&path, format!("{first}\n{rest}")).expect("write the older log");
}

/// Every file under `dir` with its bytes.
fn files(dir: &Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    let mut files = std::collections::BTreeMap::new();
    let mut dirs = vec![dir.to_owned()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).expect("a folder") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                files.insert(path.clone(), fs::read(&path).expect("a file"));
            }
        }
    }
    files
}

/// Trees of history formats this build does not read (a root's, a child's,
/// or none at all) refuse to open, saying why, and stay on disk as they
/// were. They keep neither the store from opening nor the others from being
/// listed, read, and written.
#[test]
fn trees_of_older_history_formats_are_refused_and_left_as_they_are() {
    let temporary = private_tempdir();
    let data = temporary.path().join("data");
    let store = open_store(&data);
    let current = persist_test_session(&store);
    let sealed = persist_test_session(&store);
    let (parent, child, _) = persist_test_tree(&store);
    let unsealed = persist_test_session(&store);
    let dir = |root| root_dir_in(&sessions(&data), root);
    drop(store);
    let child_dir = dir(parent).join(SUBAGENTS_DIR).join(child.to_string());
    declare_format(&dir(sealed), Some(6));
    declare_format(&child_dir, Some(6));
    declare_format(&dir(unsealed), None);
    super::super::strip_artifact_ownership_for_test(&dir(unsealed)).expect("strip the seal");
    let old = [(sealed, sealed), (parent, child), (unsealed, unsealed)];
    let before = old.map(|(root, _)| files(&dir(root)));

    // The second start finds no journal and no metadata, so it reads the logs.
    for rebuild in [false, true] {
        if rebuild {
            fs::remove_dir_all(sessions(&data).join(ACTIVITY_DIR)).expect("drop the journals");
        }
        let store = open_store(&data);
        assert!(listed_ids(&store.list_roots()).contains(&current));
        store.get(current).expect("the current session reads");
        store
            .open_for_write(current)
            .expect("the current session opens for writing");
        for (root, member) in old {
            for (what, error) in [
                ("read", store.get(member).err()),
                ("write", store.open_for_write(root).err()),
            ] {
                let error = error
                    .unwrap_or_else(|| panic!("{what} of an older tree"))
                    .to_string();
                assert!(
                    error.contains("older cookie") && error.contains("cannot read"),
                    "{what}: {error}"
                );
            }
        }
        drop(store);
        for ((root, _), before) in old.iter().zip(&before) {
            assert_eq!(
                files(&dir(*root)).keys().collect::<Vec<_>>(),
                before.keys().collect::<Vec<_>>()
            );
            assert_eq!(&files(&dir(*root)), before);
        }
    }
}

/// Folders of layout 2, one per work dir, are neither read nor removed.
#[test]
fn work_dir_folders_of_layout_2_are_left_alone() {
    let temporary = private_tempdir();
    let data = temporary.path().join("data");
    let store = open_store(&data);
    let current = persist_test_session(&store);
    let old = persist_test_session(&store);
    drop(store);
    let work_dir = sessions(&data).join("0000000000000001-home");
    create_private_test_dir_all(&work_dir);
    fs::rename(
        root_dir_in(&sessions(&data), old),
        work_dir.join(old.to_string()),
    )
    .expect("file it as layout 2 did");
    fs::remove_file(sessions(&data).join(LAYOUT_MARKER_FILE)).expect("no layout 3 marker");
    fs::remove_dir_all(sessions(&data).join(ACTIVITY_DIR)).expect("no journals");
    let before = files(&work_dir);

    assert_eq!(listed_ids(&open_store(&data).list_roots()), vec![current]);
    assert_eq!(files(&work_dir), before);
}

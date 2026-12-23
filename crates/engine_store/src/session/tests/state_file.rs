//! `state.json` as the tree load and a viewer read it
//! (`docs/site/specs/forever-sessions.md` section 4.5).

use std::path::Path;

use cookie_agent_protocol::EventsView;

use super::super::{STATE_FILE, SessionLocation};
use super::*;

pub(super) fn copy_directory(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("a directory");
    for entry in fs::read_dir(from).expect("a directory") {
        let entry = entry.expect("a directory entry");
        let target = to.join(entry.file_name());
        // Start without any derived state; the tests exercise who writes it.
        if entry.file_name() == STATE_FILE {
            continue;
        }
        if entry.path().is_dir() {
            copy_directory(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("a copy");
        }
    }
}

fn store_in(temporary: &tempfile::TempDir) -> Arc<SessionStore> {
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    SessionStore::open(&temporary.path().join("data"), &cwd).expect("store")
}

/// A store holding a copy of the golden ACP tree, with its root and child.
fn golden_acp_tree(temporary: &tempfile::TempDir) -> (SessionId, SessionId) {
    let store = store_in(temporary);
    let scenario = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../engine/tests/fixtures/history")
        // Format 8's, which an owned open raises: the revert race below
        // cuts the raise and checks it comes back.
        .join(cookie_agent_protocol::CONVERTED_HISTORY_FORMAT.to_string())
        .join("acp");
    let golden = fs::read_dir(scenario)
        .expect("the golden ACP scenario")
        .map(|entry| entry.expect("a directory entry").path())
        .find(|path| path.join(crate::session::SUBAGENTS_DIR).is_dir())
        .expect("the golden ACP tree with a child");
    let root = golden
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    let target = store.path_for(SessionLocation::Root, root);
    copy_directory(&golden, &target);
    let child = fs::read_dir(target.join(crate::session::SUBAGENTS_DIR))
        .expect("the tree's subagents")
        .map(|entry| entry.expect("a directory entry").file_name())
        .find_map(|name| name.to_str()?.parse().ok())
        .expect("the golden ACP scenario's child");
    (root, child)
}

fn parses() -> usize {
    crate::events::EVENT_LOG_PARSES.with(std::cell::Cell::get)
}

/// Adopts `ids`, which raises the golden logs to the current history format,
/// and removes the state files leaving memory wrote.
fn raise_without_state_files(temporary: &tempfile::TempDir, ids: &[SessionId]) {
    let store = store_in(temporary);
    for id in ids {
        store.open_for_write(*id).expect("an adoption");
    }
    for id in ids {
        assert!(store.evict(*id).expect("an eviction"));
        let dir = store.resolve_dir(*id).expect("a session");
        let _ = fs::remove_file(dir.join(STATE_FILE));
    }
}

/// Adopts `ids` and sends them out of memory, which writes their state files.
fn leave_memory(store: &SessionStore, ids: &[SessionId]) {
    for id in ids {
        store.open_for_write(*id).expect("an adoption");
    }
    for id in ids {
        assert!(store.evict(*id).expect("an eviction"));
        let dir = store.resolve_dir(*id).expect("a session");
        assert!(dir.join(STATE_FILE).is_file(), "leaving memory writes it");
    }
}

/// With a file for the root and each child, a tree load parses none of them, and
/// a viewer of the root parses nothing on top.
#[test]
fn a_tree_load_and_a_viewer_parse_no_log_that_has_a_state_file() {
    let temporary = private_tempdir();
    let (root, child) = golden_acp_tree(&temporary);
    leave_memory(&store_in(&temporary), &[root, child]);

    let store = store_in(&temporary);
    let before = parses();
    store.load_tree(root).expect("a tree load");
    assert_eq!(parses(), before, "the tree load parsed no log");
    assert!(store.is_tree_loaded(root));
    assert!(
        store
            .snapshot_tail(root, EventsView::Display, 64 * 1024)
            .is_ok()
    );
    assert!(store.get(root).is_ok());
    assert_eq!(parses(), before, "the view parsed no log");
}

/// What a tree load hands over is the same from the files as from the logs.
#[test]
fn a_tree_load_harvests_the_same_from_state_files_as_from_the_logs() {
    let temporary = private_tempdir();
    let (root, child) = golden_acp_tree(&temporary);
    raise_without_state_files(&temporary, &[root, child]);
    let parsed = store_in(&temporary).fold_tree(root).expect("a tree load");
    leave_memory(&store_in(&temporary), &[root, child]);
    let store = store_in(&temporary);
    let before = parses();
    let read = store.fold_tree(root).expect("a tree load");
    assert_eq!(parses(), before, "the tree load parsed no log");
    assert_eq!(read.grants, parsed.grants);
    assert_eq!(read.delegations, parsed.delegations);
    assert_eq!(read.producer_sessions, parsed.producer_sessions);
    assert_eq!(read.producer_projections, parsed.producer_projections);
    let by_session = |summaries: &[SessionSummary]| {
        summaries
            .iter()
            .map(|summary| {
                (
                    summary.meta.session_id,
                    serde_json::to_value(summary).expect("a summary serializes"),
                )
            })
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    assert_eq!(by_session(&read.summaries), by_session(&parsed.summaries));
}

/// A child with neither kind of cache is parsed; the root checkpoint still hits.
#[test]
fn a_tree_load_parses_only_the_logs_without_a_state_file() {
    let temporary = private_tempdir();
    let (root, child) = golden_acp_tree(&temporary);
    leave_memory(&store_in(&temporary), &[root]);
    let store = store_in(&temporary);
    // Adopting the root may have backfilled its settled child. Exercise the
    // checkpoint-only path, as on a tree with no recovery summary yet.
    let child_dir = store.resolve_dir(child).expect("child placement");
    let recovery_cache = child_dir.join(super::super::child_recovery::FILE);
    if recovery_cache.exists() {
        fs::remove_file(recovery_cache).expect("remove disposable child cache");
    }
    // Finding the child read it, and no process holds the tree, so it has a state file.
    fs::remove_file(child_dir.join(STATE_FILE)).expect("remove the child's state file");
    let store = store_in(&temporary);
    let before = parses();
    store.load_tree(root).expect("a tree load");
    assert_eq!(parses(), before + 1, "the child only");
    assert!(store.get_log_only(child).is_ok());
}

/// A tree no process holds gets its files from the first read of it, so the next
/// process that reads it, as after a daemon restart, parses none of its logs.
/// The tree stays free for whoever takes it over.
#[test]
fn reading_a_tree_nobody_holds_writes_its_state_files() {
    let temporary = private_tempdir();
    let (root, child) = golden_acp_tree(&temporary);
    raise_without_state_files(&temporary, &[root, child]);
    let store = store_in(&temporary);
    let whole = store.fold_tree(root).expect("a tree load");
    for id in [root, child] {
        let dir = store.resolve_dir(id).expect("a session");
        assert!(dir.join(STATE_FILE).is_file());
    }
    drop(store);

    let store = store_in(&temporary);
    let before = parses();
    let read = store.fold_tree(root).expect("a tree load");
    store.readable_log(child).expect("a read");
    assert_eq!(parses(), before, "no log was read whole again");
    assert_eq!(read.grants, whole.grants);
    assert_eq!(read.delegations, whole.delegations);
    assert!(!store.holds_tree(root));
    store_in(&temporary)
        .open_for_write(root)
        .expect("another process takes the tree over");
}

/// What another process holds, that process writes the files of.
#[test]
fn reading_a_tree_another_process_holds_writes_no_state_file() {
    let temporary = private_tempdir();
    let (root, child) = golden_acp_tree(&temporary);
    raise_without_state_files(&temporary, &[root, child]);
    let owner = store_in(&temporary);
    owner.open_for_write(root).expect("an adoption");
    let dirs = [root, child].map(|id| owner.resolve_dir(id).expect("a session"));
    for dir in &dirs {
        let _ = fs::remove_file(dir.join(STATE_FILE));
    }
    let store = store_in(&temporary);
    store.load_tree(root).expect("a tree load");
    store.readable_log(root).expect("a read");
    store.readable_log(child).expect("a read");
    for dir in &dirs {
        assert!(!dir.join(STATE_FILE).exists());
    }
}

/// A session in a tree this process holds that it only reads gets its file
/// from that read, so its next cold open does not fold the log again.
#[test]
fn an_owner_writes_the_state_file_of_a_session_it_only_reads() {
    let temporary = private_tempdir();
    let (root, child) = golden_acp_tree(&temporary);
    raise_without_state_files(&temporary, &[root, child]);
    let store = store_in(&temporary);
    store.open_for_write(root).expect("an adoption");
    assert!(store.holds_tree(root) && !store.is_resident(child));
    let dir = store.resolve_dir(child).expect("a session");
    let _ = fs::remove_file(dir.join(STATE_FILE));
    store.readable_log(child).expect("a read");
    assert!(dir.join(STATE_FILE).is_file(), "the read wrote it");
    let log = crate::events::EventLog::open_read_only(dir.join(crate::session::EVENTS_FILE), child)
        .expect("the log opens");
    assert!(log.opened_from_state_for_test());
    // One whose fold could not keep the projection is folded whole for it.
    fs::remove_file(dir.join(STATE_FILE)).expect("the file");
    let parsed = crate::events::EventLog::open_read_only(log.path().to_owned(), child)
        .expect("the log opens");
    parsed.forget_opened_folds_for_test();
    store.save_read_only_state(child, &parsed);
    let log = crate::events::EventLog::open_read_only(log.path().to_owned(), child)
        .expect("the log opens");
    assert!(log.opened_from_state_for_test());
    // An adoption taking that parse over keeps the file.
    store.open_for_write(child).expect("an adoption");
    assert!(dir.join(STATE_FILE).is_file());
}

/// A log shorter than the least that has a state file leaves memory without
/// writing one, and opens by folding; one as long writes it.
#[test]
fn a_log_shorter_than_the_least_has_no_state_file() {
    let temporary = private_tempdir();
    let (root, _) = golden_acp_tree(&temporary);
    raise_without_state_files(&temporary, &[root]);
    let store = store_in(&temporary);
    let dir = store.resolve_dir(root).expect("a session");
    let length = fs::metadata(dir.join(crate::session::EVENTS_FILE))
        .expect("the log")
        .len();

    crate::events::state_file::set_state_min_log_bytes_for_test(length + 1);
    store.open_for_write(root).expect("an adoption");
    assert!(store.evict(root).expect("an eviction"));
    assert!(
        !dir.join(STATE_FILE).exists(),
        "a log one byte short has none"
    );
    let log = crate::events::EventLog::open_read_only(dir.join(crate::session::EVENTS_FILE), root)
        .expect("the log opens");
    assert!(!log.opened_from_state_for_test());

    crate::events::state_file::set_state_min_log_bytes_for_test(length);
    store.open_for_write(root).expect("an adoption");
    assert!(store.evict(root).expect("an eviction"));
    crate::events::state_file::set_state_min_log_bytes_for_test(0);
    assert!(
        dir.join(STATE_FILE).is_file(),
        "a log as long as the least has one"
    );
}

/// A revert between taking a state file from the log and writing it wins: the
/// write is left out, so the file from before the cut does not come back and the
/// log is not noted as written as far as it then was, which held writes off until
/// the log grew past that again (review, 2026-11-08).
#[test]
fn a_state_write_racing_a_revert_leaves_neither_its_file_nor_its_note() {
    let temporary = private_tempdir();
    let (root, _) = golden_acp_tree(&temporary);
    let store = store_in(&temporary);
    store.open_for_write(root).expect("an adoption");
    let log = Arc::clone(&store.get_resident(root).expect("resident").log);
    let through = log.physical_tip_seq() / 2;
    let reverting = Arc::downgrade(&store);
    store.install_state_write_hook_for_test(move |id| {
        reverting
            .upgrade()
            .expect("the store")
            .truncate(id, through)
            .expect("a revert");
    });
    store.refresh_state(root, |_| true);
    // The revert cut the golden log's `history_format_raised`, and raised
    // the log again.
    assert_eq!(log.physical_tip_seq(), through + 1, "the revert");
    let dir = store.resolve_dir(root).expect("a session");
    assert!(
        !dir.join(STATE_FILE).exists(),
        "no file from before the cut"
    );
    let length = fs::metadata(dir.join(crate::session::EVENTS_FILE))
        .expect("the log")
        .len();
    assert_eq!(
        log.state_behind(),
        Some(length),
        "nothing of the log noted as written"
    );
}

/// An owned open removes a `state.json` that does not match its log, and one beside
/// a log shorter than the least that has one, though it matches: nothing else
/// would, and every open read it and threw it away (review, 2026-11-08). One that
/// matches a log long enough stays.
#[test]
fn an_owned_open_removes_a_state_file_that_does_not_match_or_is_not_wanted() {
    let temporary = private_tempdir();
    let (root, _) = golden_acp_tree(&temporary);
    let store = store_in(&temporary);
    leave_memory(&store, &[root]);
    let dir = store.resolve_dir(root).expect("a session");
    let state = dir.join(STATE_FILE);

    store.open_for_write(root).expect("an adoption");
    assert!(
        store
            .get_resident(root)
            .expect("resident")
            .log
            .opened_from_state_for_test()
    );
    assert!(state.is_file(), "a file that matches stays");
    assert!(store.evict(root).expect("an eviction"));

    fs::write(&state, b"not json").expect("a damaged file");
    store.open_for_write(root).expect("an adoption");
    assert!(!state.exists(), "a file that does not match goes");
    assert!(store.evict(root).expect("an eviction"));
    assert!(state.is_file(), "leaving memory writes it again");

    let length = fs::metadata(dir.join(crate::session::EVENTS_FILE))
        .expect("the log")
        .len();
    crate::events::state_file::set_state_min_log_bytes_for_test(length + 1);
    store.open_for_write(root).expect("an adoption");
    crate::events::state_file::set_state_min_log_bytes_for_test(0);
    assert!(!state.exists(), "a log shorter than the least has none");
}

/// An owned open removes what a crash left of writing a cache in the session's
/// folder, and in its reviewer log's, between staging the temporary and renaming
/// it: nothing else did (review, 2026-11-08). A temporary young enough to be a
/// write in flight stays, and so does what no cache write names so.
#[test]
fn an_owned_open_sweeps_the_temporaries_a_crash_left() {
    let temporary = private_tempdir();
    let (root, _) = golden_acp_tree(&temporary);
    let store = store_in(&temporary);
    store.open_for_write(root).expect("an adoption");
    store
        .create_reviewer_log(root, Vec::new())
        .expect("a reviewer log");
    assert!(store.evict(root).expect("an eviction"));
    let dir = store.resolve_dir(root).expect("a session");
    let reviewer = dir.join(crate::session::REVIEWER_DIR);
    let temporary_in = |directory: &Path, name: &str| {
        let path = directory.join(format!(".{name}.{}.tmp", uuid::Uuid::now_v7()));
        fs::write(&path, b"{").expect("a temporary");
        path
    };
    let age = |path: &Path| {
        fs::File::options()
            .write(true)
            .open(path)
            .and_then(|file| {
                file.set_modified(
                    std::time::SystemTime::now() - std::time::Duration::from_secs(60 * 60),
                )
            })
            .expect("an older time");
    };
    let stale = [
        temporary_in(&dir, STATE_FILE),
        temporary_in(&dir, crate::session::view::VIEW_FILE),
        temporary_in(&dir, crate::session::SESSION_META_FILE),
        temporary_in(&reviewer, STATE_FILE),
    ];
    for path in &stale {
        age(path);
    }
    let in_flight = temporary_in(&dir, STATE_FILE);
    let other = dir.join(".notes.tmp");
    fs::write(&other, b"notes").expect("a file");
    age(&other);

    store.open_for_write(root).expect("an adoption");
    store
        .reviewer_log(root)
        .expect("the reviewer log")
        .expect("it opens");
    for path in &stale {
        assert!(!path.exists(), "{} stays", path.display());
    }
    assert!(in_flight.exists(), "a write in flight");
    assert!(other.exists(), "what no cache write names so");
}

/// The artifact owner journal is compacted as the state file is written. What it
/// owned stays through cleanups, until a revert takes the first record naming it.
#[test]
fn a_state_write_compacts_the_artifact_owners_and_cleanup_keeps_what_they_own() {
    use crate::events::{artifact_owners, blobs};
    let temporary = private_tempdir();
    let (root, _) = golden_acp_tree(&temporary);
    let store = store_in(&temporary);
    store.open_for_write(root).expect("an adoption");
    let log = store.session_dir(root).join(EVENTS_FILE);
    let blob_dir = blobs::tree_blob_dir(&log);
    let digest = |name: &str| blobs::digest(name.as_bytes());
    let entries = (0..1000)
        .map(|index| cookie_agent_protocol::FolderEntry {
            path: format!("{index}.txt"),
            sha256: digest(&format!("file {index}")),
            byte_length: 1,
            media_type: "text/plain".into(),
        })
        .collect();
    let folder = cookie_agent_protocol::FolderManifest::new("0.txt".into(), entries)
        .expect("a folder")
        .to_canonical_json();
    let folder_digest = blobs::digest(&folder);
    blobs::write_synced(
        &blob_dir,
        &blobs::Blobs::from([
            (folder_digest.clone(), folder),
            (digest("file 7"), b"file 7".to_vec()),
            (digest("abandoned"), b"abandoned".to_vec()),
        ]),
    )
    .expect("the blobs");
    for name in ["file 7", "abandoned"] {
        store
            .queue_artifact_candidate(root, &digest(name))
            .expect("a candidate");
    }
    let mentions = (0..8)
        .map(|index| {
            let mention = EventPayload::UserInputQueued {
                content: format!("artifact://sha256/{folder_digest}").into(),
                selection: crate::test_support::run_selection("test"),
                client_run_id: ClientRunId::new(format!("mention-{index}")).unwrap(),
            };
            let event = store.append(root, None, test_origin(), mention);
            event.expect("a record naming the folder").seq
        })
        .collect::<Vec<_>>();
    let journal = artifact_owners::path(&log);
    let length = || fs::metadata(&journal).expect("the journal").len();
    let owned = || artifact_owners::committed_digests(&log).expect("the owners");
    let (long, whole) = (length(), owned());
    assert!(
        store
            .artifact_is_reachable(root, &digest("file 7"))
            .unwrap()
    );

    assert!(store.evict(root).expect("an eviction"));
    assert!(length() * 4 < long, "{} of {long} bytes", length());
    assert_eq!(owned(), whole);
    assert_eq!(
        store.reap_artifact_candidates(root, 16, |_| false).unwrap(),
        1,
        "the abandoned one"
    );
    assert!(blob_dir.join(digest("file 7")).is_file());

    // The first record that names the folder is left: it still owns the file.
    store.open_for_write(root).expect("an adoption");
    store.truncate(root, mentions[0]).expect("a revert");
    assert_eq!(owned(), whole);
    assert_eq!(
        store.reap_artifact_candidates(root, 16, |_| false).unwrap(),
        0
    );
    store.truncate(root, mentions[0] - 1).expect("a revert");
    assert_eq!(
        store.reap_artifact_candidates(root, 16, |_| false).unwrap(),
        1
    );
    assert!(!blob_dir.join(digest("file 7")).exists());
}

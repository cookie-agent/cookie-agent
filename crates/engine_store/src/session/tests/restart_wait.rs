use std::{path::PathBuf, time::SystemTime};

use jiff::Timestamp;

use super::*;
use crate::session::{WriteOpen, delete::TOMBSTONE_PREFIX, restart_wait::RESTART_WAIT_DIR};

fn open(data: &Path) -> Arc<SessionStore> {
    SessionStore::open(data, data).expect("open session store")
}

fn persist_idle(store: &SessionStore) -> SessionId {
    let id = create_buffered_test_session(store);
    store.persist_buffered_session(id).expect("publish root");
    assert_ne!(store.meta(id).unwrap().status, SessionStatus::Running);
    id
}

fn marker(store: &SessionStore, root: SessionId) -> PathBuf {
    store
        .sessions_dir_path()
        .join(RESTART_WAIT_DIR)
        .join(root.to_string())
}

fn set_marker_time(store: &SessionStore, root: SessionId, time: Timestamp) {
    fs::OpenOptions::new()
        .write(true)
        .open(marker(store, root))
        .unwrap()
        .set_modified(SystemTime::from(time))
        .expect("set marker mtime");
}

#[test]
fn markers_survive_reopening_but_do_not_become_live_waits() {
    let temporary = private_tempdir();
    let data = temporary.path().join("data");
    let owner = open(&data);
    let root = persist_idle(&owner);
    assert_eq!(owner.restart_wait(root).unwrap(), None);
    owner.set_restart_wait(root, false).unwrap();
    assert!(!owner.sessions_dir_path().join(RESTART_WAIT_DIR).exists());

    owner.set_restart_wait(root, true).unwrap();
    assert!(owner.restart_wait(root).unwrap().is_some());
    let marked_at = Timestamp::from_second(1_700_000_000).unwrap();
    set_marker_time(&owner, root, marked_at);
    owner.set_restart_wait(root, true).unwrap();
    assert_eq!(owner.restart_wait(root).unwrap(), Some(marked_at));
    #[cfg(unix)]
    {
        let path = marker(&owner, root);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }

    assert!(owner.record_live_waiting(root, vec![WaitingOn::BackgroundCall, WaitingOn::Subagent]));
    assert_eq!(
        owner.for_clients(owner.meta(root).unwrap()).waiting_on,
        [WaitingOn::BackgroundCall, WaitingOn::Subagent]
    );
    assert!(read_test_meta_cache(&owner, root).waiting_on.is_empty());

    let cold = open(&data);
    assert!(
        matches!(cold.set_restart_wait(root, false), Err(SessionError::SessionLocked(id)) if id == root)
    );
    assert_eq!(cold.restart_wait(root).unwrap(), Some(marked_at));
    let listed = cold.list_roots();
    assert_eq!(listed.len(), 1);
    assert!(listed[0].waiting_on.is_empty());

    drop(owner);
    assert_eq!(cold.begin_write(root).unwrap(), WriteOpen::Adopting);
    assert_eq!(cold.restart_wait(root).unwrap(), Some(marked_at));
    cold.set_restart_wait(root, false).unwrap();
    cold.set_restart_wait(root, false).unwrap();
    assert_eq!(cold.restart_wait(root).unwrap(), None);
    drop(cold);
    assert_eq!(open(&data).restart_wait(root).unwrap(), None);
}

#[test]
fn restart_candidates_use_marker_time_or_list_activity_without_opening_logs() {
    let temporary = private_tempdir();
    let data = temporary.path().join("data");
    let owner = open(&data);
    let since = Timestamp::from_second(Timestamp::now().as_second()).unwrap();
    let old = Timestamp::from_second(since.as_second() - 60).unwrap();
    let recent_marker = persist_idle(&owner);
    let recent_activity = persist_idle(&owner);
    let stale = persist_idle(&owner);
    let unmarked = persist_idle(&owner);
    let running = persist_test_session(&owner);
    let running_unmarked = persist_test_session(&owner);
    let child =
        persist_test_session_with_origin(&owner, delegated_origin(recent_marker, recent_marker, 1));

    for id in [recent_marker, stale] {
        let mut meta = owner.meta(id).unwrap();
        meta.last_activity = old;
        owner.activity.record(&meta);
    }
    for (id, time) in [
        (recent_marker, since),
        (recent_activity, old),
        (stale, old),
        (running, since),
    ] {
        owner.set_restart_wait(id, true).unwrap();
        set_marker_time(&owner, id, time);
    }
    assert!(owner.set_restart_wait(child, true).is_err());
    assert_eq!(owner.restart_wait(child).unwrap(), None);
    drop(owner);

    let cold = open(&data);
    let candidates = cold.restart_candidates(since);
    let mut expected = vec![recent_marker, recent_activity, running, running_unmarked];
    expected.sort();
    assert_eq!(
        candidates
            .into_iter()
            .map(|meta| meta.session_id)
            .collect::<Vec<_>>(),
        expected
    );
    for id in [
        recent_marker,
        recent_activity,
        stale,
        unmarked,
        running,
        running_unmarked,
        child,
    ] {
        assert_eq!(cold.log_open_count(id), 0, "scan opened {id}");
    }
}

#[test]
fn deletion_and_interrupted_deletion_both_remove_markers() {
    let temporary = private_tempdir();
    let data = temporary.path().join("data");
    let owner = open(&data);
    let deleted = persist_idle(&owner);
    let interrupted = persist_idle(&owner);
    owner.set_restart_wait(deleted, true).unwrap();
    owner.set_restart_wait(interrupted, true).unwrap();
    owner
        .begin_tree_deletion(deleted)
        .unwrap()
        .commit()
        .unwrap();
    assert!(!marker(&owner, deleted).exists());

    let root_dir = owner.root_dir(interrupted);
    let tombstone = owner
        .sessions_dir_path()
        .join(format!("{TOMBSTONE_PREFIX}{interrupted}-test"));
    let interrupted_marker = marker(&owner, interrupted);
    drop(owner);
    // Simulate a restart just after the deletion's rename commit point.
    fs::rename(root_dir, &tombstone).unwrap();
    assert!(interrupted_marker.is_file());
    let cold = open(&data);
    assert!(!tombstone.exists());
    assert!(!interrupted_marker.exists());
    assert!(cold.restart_candidates(Timestamp::MIN).is_empty());
}

use super::*;
use crate::events::blobs;
use crate::session::{EVENTS_FILE, REVIEWER_DIR, SUBAGENTS_DIR};

fn setup() -> (tempfile::TempDir, std::sync::Arc<SessionStore>) {
    let temp = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700)).unwrap();
    }
    #[cfg(windows)]
    {
        fs::remove_dir(temp.path()).unwrap();
        private_dir(temp.path()).unwrap();
    }
    let store = SessionStore::open(temp.path(), temp.path()).unwrap();
    (temp, store)
}

fn fake_member(dir: &Path, digests: &[&str]) -> PathBuf {
    // A deliberately invalid history body. Ownership may read/stat the
    // metadata required to verify a journal, but must not parse the log.
    let path = dir.join(EVENTS_FILE);
    let garbage = b"not history JSON and not readable by any event parser\n";
    fs::write(&path, garbage).unwrap();
    let owners = if digests.is_empty() {
        Default::default()
    } else {
        [(1, digests.iter().map(|d| (*d).to_owned()).collect())]
            .into_iter()
            .collect()
    };
    artifact_owners::initialize(&path, garbage.len() as u64, owners).unwrap();
    path
}

fn fake_root(store: &SessionStore) -> (SessionId, PathBuf) {
    let root = SessionId::new_v7();
    let dir = store.tree_root_dir(root);
    let month = dir.parent().unwrap();
    private_dir(month).unwrap();
    private_dir(&dir).unwrap();
    (root, dir)
}

fn put_blob(dir: &Path, bytes: &[u8]) -> String {
    let blobs_dir = dir.join(BLOBS_DIR);
    private_dir(&blobs_dir).unwrap();
    let digest = blobs::digest(bytes);
    queue_candidate(dir, &digest).unwrap();
    fs::write(blobs_dir.join(&digest), bytes).unwrap();
    digest
}

#[test]
fn queued_before_publication_survives_the_scaffold_merge() {
    let (temp, store) = setup();
    let root = SessionId::new_v7();
    let dir = store.tree_root_dir(root);
    let buffered = blobs::digest(b"queued against the final root");
    let staged = blobs::digest(b"queued with a staged log");
    assert!(matches!(
        store.queue_artifact_candidate(root, &buffered),
        Err(SessionError::SessionLocked(_))
    ));
    store.ownership.lock().unwrap().trees.insert(
        root,
        TreeOwnership::PendingPublish {
            authority: crate::ownership::WriteAuthority::new(),
        },
    );
    assert!(matches!(
        store.queue_artifact_candidate(root, &buffered),
        Err(SessionError::TreeBusy(id)) if id == root
    ));
    assert!(!dir.exists());
    // Internal staged first-persistence can already have placed a queue in
    // the scaffold. This is distinct from an engine producer's public API.
    private_dir(dir.parent().unwrap()).unwrap();
    private_dir(&dir).unwrap();
    queue_candidate(&dir, &buffered).unwrap();

    // A second store must not claim that scaffold (on Unix installing an
    // owner.lock itself would stop the real publisher's merge).
    let cold = SessionStore::open(temp.path(), temp.path()).unwrap();
    assert!(
        cold.reap_artifact_candidates(root, 1, |_| panic!("unpublished root"))
            .is_err()
    );
    assert!(!owner_lock_path(&dir).exists());
    let stage = dir.with_file_name(".stage");
    private_dir(&stage).unwrap();
    fake_member(&stage, &[&staged]);
    queue_candidate(&stage, &staged).unwrap();
    super::super::convert::seal_artifact_ownership(&stage).unwrap();
    store.publish_prepared_dir(&stage, &dir, root).unwrap();
    assert!(dir.join(CANDIDATES_DIR).join(&staged).is_file());
    assert!(dir.join(CANDIDATES_DIR).join(&buffered).is_file());

    let SessionOwnership::Owned(lock) = try_acquire(&dir).unwrap() else {
        panic!("could not acquire the published root");
    };
    store.ownership.lock().unwrap().trees.insert(
        root,
        TreeOwnership::Owned {
            _lock: lock,
            authority: crate::ownership::WriteAuthority::new(),
        },
    );
    let published = blobs::digest(b"new publication");
    store.queue_artifact_candidate(root, &published).unwrap();
    store.queue_artifact_candidate(root, &published).unwrap();
    assert!(dir.join(CANDIDATES_DIR).join(published).is_file());
}

#[test]
fn discovers_after_restart_and_reaps_only_unowned_unheld_bytes() {
    let (temp, store) = setup();
    let (root, dir) = fake_root(&store);
    let dangling = put_blob(&dir, b"dangling");
    let shared = put_blob(&dir, b"owned by child and reviewer");
    let held = put_blob(&dir, b"temporary");
    let thumbnail_dir = dir.join(THUMBNAILS_DIR);
    private_dir(&thumbnail_dir).unwrap();
    let dangling_thumbnail = thumbnail_dir.join(format!("{dangling}.png"));
    fs::write(&dangling_thumbnail, b"thumbnail").unwrap();
    fake_member(&dir, &[]);
    let children = dir.join(SUBAGENTS_DIR);
    private_dir(&children).unwrap();
    let child = children.join(SessionId::new_v7().to_string());
    private_dir(&child).unwrap();
    fake_member(&child, &[&shared]);
    let reviewer = child.join(REVIEWER_DIR);
    private_dir(&reviewer).unwrap();
    fake_member(&reviewer, &[&shared]);
    super::super::convert::seal_artifact_ownership(&dir).unwrap();
    drop(store);

    let store = SessionStore::open(temp.path(), temp.path()).unwrap();
    let mut discovered = false;
    for _ in 0..64 {
        let page = store.discover_artifact_candidate_roots(1).unwrap();
        assert!(page.len() <= 1);
        if page == [root] {
            discovered = true;
            break;
        }
    }
    assert!(discovered);
    let mut reaped = 0;
    let mut considered = HashSet::new();
    for _ in 0..8 {
        reaped += store
            .reap_artifact_candidates(root, 1, |digest| {
                assert_ne!(digest, shared);
                considered.insert(digest.to_owned());
                digest == held
            })
            .unwrap();
    }
    assert_eq!(reaped, 1);
    assert_eq!(
        considered,
        [held.clone(), dangling.clone()].into_iter().collect()
    );
    assert!(!dangling_thumbnail.exists());
    assert!(!dir.join(CANDIDATES_DIR).join(&dangling).exists());
    assert!(dir.join(BLOBS_DIR).join(&held).exists());
    assert!(dir.join(BLOBS_DIR).join(&shared).exists());
    assert!(store.artifact_is_reachable(root, &shared).unwrap());
    assert_eq!(store.log_open_count(root), 0);

    // A restart drops temporary owners but keeps the queue; the same bytes
    // shared between child and reviewer must survive removal of either one.
    drop(store);
    let store = SessionStore::open(temp.path(), temp.path()).unwrap();
    assert_eq!(
        store.reap_artifact_candidates(root, 8, |_| false).unwrap(),
        1
    );
    fake_member(&reviewer, &[]);
    assert!(store.artifact_is_reachable(root, &shared).unwrap());
    fake_member(&child, &[]);
    assert!(!store.artifact_is_reachable(root, &shared).unwrap());
    assert_eq!(
        store.reap_artifact_candidates(root, 8, |_| false).unwrap(),
        1
    );
    assert_eq!(store.log_open_count(root), 0);
}

#[test]
fn corrupt_unsealed_missing_and_foreign_trees_never_invoke_unlink_callback() {
    let (_temp, store) = setup();
    let (root, dir) = fake_root(&store);
    let digest = put_blob(&dir, b"protect the unverified blob");
    let log = fake_member(&dir, &[]);
    let assert_paused = || {
        assert!(
            store
                .reap_artifact_candidates(root, 4, |_| panic!("unsafe unlink"))
                .is_err()
        );
        assert!(dir.join(BLOBS_DIR).join(&digest).exists());
        assert!(dir.join(CANDIDATES_DIR).join(&digest).exists());
    };
    assert_paused();
    super::super::convert::seal_artifact_ownership(&dir).unwrap();
    // Warm the cache, then damage a journal, and check that a stale unowned
    // conclusion never survives a changed/missing ownership source.
    assert!(!store.artifact_is_reachable(root, &digest).unwrap());
    let index = artifact_owners::path(&log);
    fs::write(&index, b"corrupt").unwrap();
    assert_paused();
    fs::remove_file(&index).unwrap();
    assert_paused();
    fake_member(&dir, &[]);
    let pending = dir.join(".artifact-owners.pending");
    fs::write(&pending, b"torn intent").unwrap();
    assert_paused();
    fs::remove_file(&pending).unwrap();
    let retired = dir.join(format!(".retired-{}.tmp", SessionId::new_v7()));
    fs::create_dir(&retired).unwrap();
    assert_paused();
    fs::remove_dir(&retired).unwrap();
    let SessionOwnership::Owned(_foreign) = try_acquire(&dir).unwrap() else {
        panic!("could not take test lock");
    };
    assert!(
        matches!(store.reap_artifact_candidates(root, 4, |_| panic!("unsafe unlink")), Err(SessionError::SessionLocked(id)) if id == root)
    );
}

#[test]
fn protects_the_dependents_of_a_late_published_manifest() {
    let (_temp, store) = setup();
    let (root, dir) = fake_root(&store);
    let child = put_blob(&dir, b"named output bytes");
    let bytes = serde_json::to_vec(&serde_json::json!({
        "stdout": format!("artifact://sha256/{child}")
    }))
    .unwrap();
    let manifest = blobs::digest(&bytes);
    fake_member(&dir, &[&manifest]);
    super::super::convert::seal_artifact_ownership(&dir).unwrap();
    crate::events::artifact_refs::record_unresolved(
        &dir,
        &[manifest.clone()].into_iter().collect(),
    )
    .unwrap();
    assert!(!store.artifact_is_reachable(root, &child).unwrap());
    assert_eq!(put_blob(&dir, &bytes), manifest);
    assert!(store.artifact_is_reachable(root, &child).unwrap());
    assert_eq!(
        store
            .reap_artifact_candidates(root, 5, |_| panic!("manifest or its child was discarded"))
            .unwrap(),
        0
    );
}

#[test]
fn optimistic_owner_snapshot_is_invalid_after_a_concurrent_replacement() {
    let (_temp, store) = setup();
    let (_root, dir) = fake_root(&store);
    let digest = put_blob(&dir, b"a candidate kept by the new journal");
    let log = fake_member(&dir, &[]);
    super::super::convert::seal_artifact_ownership(&dir).unwrap();
    let mut snapshot = Reachability::default();
    snapshot.refresh(&dir).unwrap();
    assert!(!snapshot.contains(&digest));
    // A successful uncontended metadata probe trusts unchanged sidecars, not
    // the opaque bytes of owner-free appends to the event log.
    if snapshot
        .members
        .values()
        .all(|member| member.stamp.is_some())
    {
        use std::io::Write as _;
        fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .unwrap()
            .write_all(b"another unreadable record\n")
            .unwrap();
        assert!(snapshot.is_current(&dir).unwrap());
    }
    fake_member(&dir, &[&digest]);
    assert!(!snapshot.is_current(&dir).unwrap());
    snapshot.refresh(&dir).unwrap();
    assert!(snapshot.contains(&digest));
}

#[test]
fn candidate_cursor_cap_advances_existing_pages_before_starting_others() {
    let (temp, store) = setup();
    let first = blobs::digest(b"retained candidate");
    let second = blobs::digest(b"a later candidate");
    let mut state = ArtifactCleanup::default();
    let queues: Vec<_> = (0..OPEN_QUEUE_LIMIT + 1)
        .map(|i| {
            let queue = temp.path().join(i.to_string());
            fs::create_dir(&queue).unwrap();
            fs::write(queue.join(&first), []).unwrap();
            fs::write(queue.join(&second), []).unwrap();
            (SessionId::new_v7(), queue)
        })
        .collect();
    drop(store);
    let (late_root, late_queue) = queues.last().unwrap();
    let mut held = Vec::new();
    for (root, queue) in &queues[..OPEN_QUEUE_LIMIT] {
        held.push(candidate_page(&mut state, *root, queue, 1).unwrap()[0].clone());
    }
    assert_eq!(state.pages.len(), OPEN_QUEUE_LIMIT);
    assert!(
        candidate_page(&mut state, *late_root, late_queue, 1)
            .unwrap()
            .is_empty()
    );
    for ((root, queue), initial) in queues.iter().zip(held) {
        let next = candidate_page(&mut state, *root, queue, 1).unwrap();
        assert_eq!(next.len(), 1);
        assert_ne!(next[0], initial);
        assert!(
            candidate_page(&mut state, *root, queue, 1)
                .unwrap()
                .is_empty()
        );
    }
    assert_eq!(
        candidate_page(&mut state, *late_root, late_queue, 1)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn no_cross_tree_collection_and_no_path_escape() {
    let (_temp, store) = setup();
    let (left, left_dir) = fake_root(&store);
    let (right, right_dir) = fake_root(&store);
    let left_digest = put_blob(&left_dir, b"same digest, different tree owner");
    let right_digest = put_blob(&right_dir, b"same digest, different tree owner");
    assert_eq!(left_digest, right_digest);
    fake_member(&left_dir, &[&left_digest]);
    fake_member(&right_dir, &[]);
    super::super::convert::seal_artifact_ownership(&left_dir).unwrap();
    super::super::convert::seal_artifact_ownership(&right_dir).unwrap();
    assert!(queue_candidate(&right_dir, "../outside").is_err());
    assert_eq!(
        store
            .reap_artifact_candidates(right, 10, |_| false)
            .unwrap(),
        1
    );
    assert_eq!(
        store.reap_artifact_candidates(left, 10, |_| false).unwrap(),
        0
    );
    assert!(left_dir.join(BLOBS_DIR).join(left_digest).exists());
}

//! Archiving sessions (`docs/site/specs/large-sessions.md` section 3).

use std::collections::BTreeMap;

use super::super::{ARCHIVE_INDEX_SUFFIX, ARCHIVE_SUFFIX, ArchivedAt, ArchivedMember, ListWindow};
use super::*;

fn open_store(temporary: &tempfile::TempDir) -> Arc<SessionStore> {
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    SessionStore::open(&temporary.path().join("data"), &cwd).expect("store")
}

fn member(store: &SessionStore, id: SessionId, result: &str) -> ArchivedMember {
    ArchivedMember {
        summary: store.summary(id).expect("summary"),
        result: Some(result.to_owned()),
        terminal_runs: BTreeMap::new(),
    }
}

fn log_bytes(store: &SessionStore, id: SessionId) -> Vec<u8> {
    fs::read(store.resolve_dir(id).expect("folder").join(EVENTS_FILE)).expect("log")
}

fn page_out(store: &SessionStore, ids: &[SessionId]) {
    for id in ids {
        store.evict(*id).expect("evict");
    }
}

fn tree_ids(tree: &cookie_agent_protocol::SessionTree) -> Vec<(SessionId, bool)> {
    let mut ids = vec![(tree.session.session_id, tree.session.archived_at.is_some())];
    for child in &tree.children {
        ids.extend(tree_ids(child));
    }
    ids
}

#[test]
fn a_subagent_archive_packs_its_subtree_and_unpacks_it_unchanged() {
    let temporary = private_tempdir();
    let store = open_store(&temporary);
    let (root, child, grandchild) = persist_test_tree(&store);
    let sibling = persist_test_session_with_origin(&store, delegated_origin(root, root, 1));
    let logs = [child, grandchild].map(|id| log_bytes(&store, id));
    page_out(&store, &[child, grandchild]);
    let members = vec![
        member(&store, child, "child result"),
        member(&store, grandchild, "grandchild result"),
    ];
    let index = store.archive_subagent(root, members).expect("archive");
    assert_eq!(index.session_id, child);

    let subagents = store.root_dir(root).join(SUBAGENTS_DIR);
    assert!(subagents.join(format!("{child}{ARCHIVE_SUFFIX}")).is_file());
    assert!(
        subagents
            .join(format!("{child}{ARCHIVE_INDEX_SUFFIX}"))
            .is_file()
    );
    assert!(!subagents.join(child.to_string()).exists());
    assert!(!subagents.join(grandchild.to_string()).exists());
    assert!(subagents.join(sibling.to_string()).is_dir());

    for id in [child, grandchild] {
        assert!(matches!(store.get(id), Err(SessionError::Archived(_))));
        assert_eq!(
            store.archived_location(id),
            Some(ArchivedAt { root, head: child })
        );
        assert_eq!(store.root_of(id).expect("root"), root);
    }
    assert_eq!(
        store
            .archived_member(grandchild)
            .and_then(|member| member.result)
            .as_deref(),
        Some("grandchild result")
    );
    // The tree shows the archived subtree from the index.
    let shown = tree_ids(&store.tree(root).expect("tree"));
    assert!(shown.contains(&(child, true)));
    assert!(shown.contains(&(grandchild, true)));
    assert!(shown.contains(&(sibling, false)));
    let archived_root_of_subtree = store.tree(child).expect("archived subtree");
    assert_eq!(
        tree_ids(&archived_root_of_subtree),
        vec![(child, true), (grandchild, true)]
    );

    // A cold store reads the same from disk.
    drop(store);
    let store = open_store(&temporary);
    assert!(matches!(store.get(child), Err(SessionError::Archived(_))));
    let shown = tree_ids(&store.tree(root).expect("cold tree"));
    assert!(shown.contains(&(grandchild, true)));

    // Unarchiving the grandchild brings its whole archive back.
    let restored = store.unarchive(grandchild).expect("unarchive");
    assert_eq!(restored, vec![child, grandchild]);
    assert!(!subagents.join(format!("{child}{ARCHIVE_SUFFIX}")).exists());
    assert!(
        !subagents
            .join(format!("{child}{ARCHIVE_INDEX_SUFFIX}"))
            .exists()
    );
    assert_eq!([child, grandchild].map(|id| log_bytes(&store, id)), logs);
    assert_eq!(store.get(child).expect("child").meta.archived_at, None);
    let shown = tree_ids(&store.tree(root).expect("tree"));
    assert!(shown.contains(&(child, false)));
    assert!(shown.contains(&(grandchild, false)));
    assert!(store.archived_location(child).is_none());
}

#[test]
fn an_archive_of_a_parent_holds_the_archives_below_it() {
    let temporary = private_tempdir();
    let store = open_store(&temporary);
    let (root, child, grandchild) = persist_test_tree(&store);
    page_out(&store, &[child, grandchild]);
    store
        .archive_subagent(root, vec![member(&store, grandchild, "inner")])
        .expect("inner archive");
    store
        .archive_subagent(root, vec![member(&store, child, "outer")])
        .expect("outer archive");
    let subagents = store.root_dir(root).join(SUBAGENTS_DIR);
    assert!(
        !subagents
            .join(format!("{grandchild}{ARCHIVE_SUFFIX}"))
            .exists()
    );
    assert_eq!(
        store.archived_location(grandchild),
        Some(ArchivedAt { root, head: child })
    );

    // The outer archive comes back with the inner one still archived.
    assert_eq!(store.unarchive(child).expect("unarchive"), vec![child]);
    assert!(store.get(child).is_ok());
    assert_eq!(
        store.archived_location(grandchild),
        Some(ArchivedAt {
            root,
            head: grandchild
        })
    );
    assert_eq!(
        store.unarchive(grandchild).expect("inner"),
        vec![grandchild]
    );
    assert!(store.get(grandchild).is_ok());
}

fn archive_heads(store: &SessionStore, root: SessionId) -> Vec<(SessionId, Vec<SessionId>)> {
    store
        .child_archives(root)
        .indexes
        .iter()
        .map(|index| {
            let members = index.members.iter().map(ArchivedMember::session_id);
            (index.session_id, members.collect())
        })
        .collect()
}

#[test]
fn the_archives_a_store_keeps_after_archiving_are_those_it_would_read() {
    let temporary = private_tempdir();
    let store = open_store(&temporary);
    let (root, child, grandchild) = persist_test_tree(&store);
    let sibling = persist_test_session_with_origin(&store, delegated_origin(root, root, 1));
    page_out(&store, &[child, grandchild, sibling]);
    store
        .archive_subagent(root, vec![member(&store, sibling, "sibling")])
        .expect("sibling archive");
    store
        .archive_subagent(root, vec![member(&store, grandchild, "inner")])
        .expect("inner archive");
    store
        .archive_subagent(root, vec![member(&store, child, "outer")])
        .expect("outer archive");
    let kept = archive_heads(&store, root);
    assert_eq!(
        kept,
        vec![(child, vec![child, grandchild]), (sibling, vec![sibling])]
    );
    store.archives.lock().expect("archives").remove(&root);
    assert_eq!(archive_heads(&store, root), kept);
}

/// Readers that find a root's archives unread wait for one read of them
/// instead of each parsing every index.
#[test]
fn readers_at_once_read_a_roots_archives_once() {
    let temporary = private_tempdir();
    let store = open_store(&temporary);
    let (root, child, grandchild) = persist_test_tree(&store);
    page_out(&store, &[child, grandchild]);
    store
        .archive_subagent(root, vec![member(&store, grandchild, "inner")])
        .expect("archive");
    store.archives.lock().expect("archives").remove(&root);
    let reads = || {
        store
            .archive_index_reads
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    let before = reads();
    let readers = 8;
    let start = std::sync::Barrier::new(readers);
    std::thread::scope(|scope| {
        for _ in 0..readers {
            scope.spawn(|| {
                start.wait();
                assert_eq!(store.archived_members(root).len(), 1);
            });
        }
    });
    assert_eq!(reads() - before, 1);
    assert!(store.archive_reads.lock().expect("gates").is_empty());
}

#[test]
fn an_archived_root_leaves_the_list_and_comes_back() {
    let temporary = private_tempdir();
    let store = open_store(&temporary);
    let (root, child, grandchild) = persist_test_tree(&store);
    let other = persist_test_session(&store);
    let logs = [root, child, grandchild].map(|id| log_bytes(&store, id));
    page_out(&store, &[grandchild, child, root]);
    let members = [root, child, grandchild]
        .into_iter()
        .map(|id| member(&store, id, "result"))
        .collect();
    let meta = store.archive_root(root, members).expect("archive root");
    assert!(meta.archived_at.is_some());
    assert!(!store.root_dir(root).exists());
    let listed = |archived| {
        store
            .list_roots_in(
                ListWindow {
                    archived,
                    ..ListWindow::default()
                },
                &HashSet::new(),
            )
            .sessions
            .into_iter()
            .map(|meta| meta.session_id)
            .collect::<Vec<_>>()
    };
    assert_eq!(listed(false), vec![other]);
    assert_eq!(listed(true), vec![root]);
    assert!(matches!(store.get(root), Err(SessionError::Archived(_))));
    assert!(matches!(store.get(child), Err(SessionError::Archived(_))));
    let shown = tree_ids(&store.tree(root).expect("archived tree"));
    assert_eq!(shown.len(), 3);
    assert!(shown.iter().all(|(_, archived)| *archived));

    drop(store);
    let store = open_store(&temporary);
    assert!(matches!(store.get(root), Err(SessionError::Archived(_))));
    store.unarchive(child).expect("unarchive through a member");
    assert_eq!(
        [root, child, grandchild].map(|id| log_bytes(&store, id)),
        logs
    );
    assert_eq!(store.get(root).expect("root").meta.archived_at, None);
    let mut main = store
        .list_roots()
        .into_iter()
        .map(|meta| meta.session_id)
        .collect::<Vec<_>>();
    main.sort();
    let mut expected = vec![root, other];
    expected.sort();
    assert_eq!(main, expected);
}

/// Unpacks an archive file into `dir`, as a crash would have left its
/// folders.
fn unpack_beside(archive: &Path, dir: &Path) {
    let file = fs::File::open(archive).expect("archive");
    let decoder = zstd::Decoder::new(file).expect("decoder");
    tar::Archive::new(decoder).unpack(dir).expect("unpack");
}

#[test]
fn a_crash_after_either_commit_point_is_finished_at_the_next_look() {
    let temporary = private_tempdir();
    let store = open_store(&temporary);
    let (root, child, grandchild) = persist_test_tree(&store);
    let logs = [child, grandchild].map(|id| log_bytes(&store, id));
    page_out(&store, &[child, grandchild]);
    store
        .archive_subagent(
            root,
            vec![member(&store, child, "a"), member(&store, grandchild, "b")],
        )
        .expect("archive");
    drop(store);
    let subagents = temporary
        .path()
        .join("data")
        .join(SESSIONS_ROOT_DIR)
        .join(super::super::Month::of_id(root).unwrap().to_string())
        .join(root.to_string())
        .join(SUBAGENTS_DIR);
    let archive = subagents.join(format!("{child}{ARCHIVE_SUFFIX}"));

    // Packing committed but its folders stayed, and a temporary is left.
    unpack_beside(&archive, &subagents);
    write_private_test_file(&subagents.join(format!(".packing-{child}-x")), b"partial");
    let store = open_store(&temporary);
    assert!(matches!(store.get(child), Err(SessionError::Archived(_))));
    assert!(!subagents.join(child.to_string()).exists());
    assert!(!subagents.join(format!(".packing-{child}-x")).exists());
    drop(store);

    // Unpacking committed (the archive renamed) but nothing moved back yet.
    fs::rename(
        &archive,
        subagents.join(format!("{child}.restoring.tar.zst")),
    )
    .expect("commit an unpacking");
    let store = open_store(&temporary);
    assert!(store.archived_location(child).is_none());
    assert_eq!([child, grandchild].map(|id| log_bytes(&store, id)), logs);
    assert!(store.get(grandchild).is_ok());
    assert!(
        fs::read_dir(&subagents)
            .expect("subagents")
            .flatten()
            .all(|entry| !entry.file_name().to_string_lossy().contains(".tar.zst"))
    );
}

#[test]
fn an_archived_subagent_counts_its_archive_in_the_tree_storage() {
    let temporary = private_tempdir();
    let store = open_store(&temporary);
    let (root, child, grandchild) = persist_test_tree(&store);
    page_out(&store, &[child, grandchild]);
    store
        .archive_subagent(
            root,
            vec![member(&store, child, "a"), member(&store, grandchild, "b")],
        )
        .expect("archive");
    let subagents = store.root_dir(root).join(SUBAGENTS_DIR);
    let on_disk = fs::metadata(subagents.join(format!("{child}{ARCHIVE_SUFFIX}")))
        .unwrap()
        .len()
        + fs::metadata(subagents.join(format!("{child}{ARCHIVE_INDEX_SUFFIX}")))
            .unwrap()
            .len();
    assert_eq!(store.storage_bytes(child).expect("head"), on_disk);
    assert_eq!(store.storage_bytes(grandchild).expect("inside"), 0);
    // The tree's summaries count the archived sessions from the index.
    let summaries = store.tree_summaries(root).expect("summaries");
    for id in [child, grandchild] {
        assert!(
            summaries
                .iter()
                .any(|summary| summary.meta.session_id == id && summary.meta.archived_at.is_some())
        );
    }
}

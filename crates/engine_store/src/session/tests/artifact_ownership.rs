use std::collections::BTreeSet;

use cookie_agent_protocol::{FolderEntry, FolderManifest};

use super::*;
use crate::events::{artifact_owners::committed_digests, blobs};

fn queued(content: String, id: &str) -> EventPayload {
    EventPayload::UserInputQueued {
        content: content.into(),
        selection: crate::test_support::run_selection("test"),
        client_run_id: ClientRunId::new(id).unwrap(),
    }
}

#[test]
fn buffered_owners_publish_and_fork_and_revert_keep_their_own_folder_edges() {
    let dir = private_tempdir();
    let cwd = dir.path().join("project");
    create_private_test_dir_all(&cwd);
    let data = dir.path().join("data");
    let store = SessionStore::open(&data, &cwd).unwrap();
    let root = create_buffered_test_session(&store);
    let root_dir = store.session_dir(root);
    let root_log = root_dir.join(EVENTS_FILE);
    let blob_dir = blobs::tree_blob_dir(&root_log);
    create_private_test_dir_all(&blob_dir);
    let file_bytes = b"in both folders";
    let shared = blobs::digest(file_bytes);
    let manifest = |name: &str| {
        FolderManifest::new(
            name.to_owned(),
            vec![FolderEntry {
                path: name.to_owned(),
                sha256: shared.clone(),
                byte_length: file_bytes.len() as u64,
                media_type: "text/plain".into(),
            }],
        )
        .unwrap()
        .to_canonical_json()
    };
    let first_folder = manifest("first.txt");
    let second_folder = manifest("second.txt");
    let first = blobs::digest(&first_folder);
    let second = blobs::digest(&second_folder);
    blobs::write_synced(
        &blob_dir,
        &blobs::Blobs::from([
            (first.clone(), first_folder),
            (second.clone(), second_folder),
            (shared.clone(), file_bytes.to_vec()),
        ]),
    )
    .unwrap();

    assert!(!store.is_persisted(root).unwrap());
    let older = store
        .append(
            root,
            None,
            test_origin(),
            queued(format!("artifact://sha256/{first}"), "first-folder"),
        )
        .unwrap();
    assert!(
        store.is_persisted(root).unwrap(),
        "an acknowledged buffered owner is durable"
    );
    let newer = store
        .append(
            root,
            None,
            test_origin(),
            queued(format!("artifact://sha256/{second}"), "second-folder"),
        )
        .unwrap();
    assert_eq!(
        committed_digests(&root_log).unwrap(),
        BTreeSet::from([first.clone(), second.clone(), shared.clone()])
    );

    let fork = store
        .fork_with(
            root,
            newer.seq,
            test_origin(),
            super::super::ForkHooks {
                prepare_tree: &|staged, referenced| {
                    assert_eq!(
                        *referenced,
                        BTreeSet::from([first.clone(), second.clone(), shared.clone()])
                    );
                    let copied = referenced
                        .iter()
                        .map(|digest| Ok((digest.clone(), blobs::read(&blob_dir, digest)?)))
                        .collect::<std::io::Result<blobs::Blobs>>()?;
                    blobs::write_synced(&staged.join(blobs::BLOBS_DIR), &copied)
                },
                acp_detached: &|_, _| Ok(Vec::new()),
            },
        )
        .unwrap();
    let fork_log = store.session_dir(fork).join(EVENTS_FILE);
    store.truncate(root, older.seq).unwrap();
    assert_eq!(
        committed_digests(&root_log).unwrap(),
        BTreeSet::from([first, shared.clone()])
    );
    store.truncate(root, 1).unwrap();
    assert!(committed_digests(&root_log).unwrap().is_empty());
    assert!(committed_digests(&fork_log).unwrap().contains(&shared));
    assert_eq!(
        blobs::read(&blobs::tree_blob_dir(&fork_log), &shared).unwrap(),
        file_bytes
    );

    drop(store);
    let reopened = SessionStore::open(&data, &cwd).unwrap();
    reopened.open_for_write(fork).unwrap();
    assert!(committed_digests(&fork_log).unwrap().contains(&shared));
}

#[test]
fn a_storage_only_spill_stays_buffered_then_gets_an_owner_on_publication() {
    let dir = private_tempdir();
    let cwd = dir.path().join("project");
    create_private_test_dir_all(&cwd);
    let store = SessionStore::open(&dir.path().join("data"), &cwd).unwrap();
    let root = create_buffered_test_session(&store);
    let commands = (0..16)
        .map(|index| cookie_agent_protocol::AcpCommand {
            name: format!("command-{index}"),
            description: "a command with a description that contains no artifact URI".into(),
            input_hint: None,
        })
        .collect::<Vec<_>>();
    let bytes = serde_json::to_vec(&serde_json::to_value(&commands).unwrap()).unwrap();
    assert!(bytes.len() > blobs::VALUE_BLOB_MIN_BYTES);
    store
        .append(
            root,
            None,
            test_origin(),
            EventPayload::AcpSessionUpdated {
                update: cookie_agent_protocol::AcpSessionUpdate {
                    commands: Some(commands),
                    ..Default::default()
                },
            },
        )
        .unwrap();
    assert!(!store.is_persisted(root).unwrap());
    store.persist_buffered_session(root).unwrap();
    let log = store.session_dir(root).join(EVENTS_FILE);
    let digest = blobs::digest(&bytes);
    assert!(committed_digests(&log).unwrap().contains(&digest));
    assert_eq!(
        blobs::read(&blobs::tree_blob_dir(&log), &digest).unwrap(),
        bytes
    );
}

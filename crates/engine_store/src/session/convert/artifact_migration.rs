//! Ownership bootstrap and history conversion under the existing tree owner lock.
//!
//! The durable intent precedes any log conversion or ownership index writes.
//! Once every log has been converted and indexed and its recovery has been
//! checked, atomically rename the intent to the seal. Only an intent permits
//! retrying partially installed indices. A sealed tree is only reindexed
//! on a history-format upgrade.

use std::{
    fs,
    io::{self, BufRead as _, BufReader},
    path::{Path, PathBuf},
};

use super::{
    BLOBS_DIR, EVENTS_FILE, REVIEWER_DIR, SUBAGENTS_DIR, SessionError, SessionId, fsync_directory,
    is_log_backup, log_format, replace, write_staged,
};
use crate::events::{
    artifact_owners,
    artifact_refs::{self, SEAL},
    blobs,
};

const FIRST_OWNERSHIP_FORMAT: u32 = 6;
const INTENT: &str = "artifact-ownership.converting";
const ARCHIVING: &str = "artifact-ownership.archiving";
const MARKER: &[u8] = b"cookie-artifact-ownership 1\n";

#[derive(PartialEq, Eq)]
pub(super) enum State {
    Legacy,
    Converting,
    Sealed,
}

fn at(path: &Path, source: io::Error) -> SessionError {
    SessionError::Io {
        path: path.to_owned(),
        source,
    }
}

fn invalid(path: &Path, message: &str) -> SessionError {
    at(path, io::Error::new(io::ErrorKind::InvalidData, message))
}

fn kind(path: &Path) -> Result<Option<fs::FileType>, SessionError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta.file_type())),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(at(path, source)),
    }
}

fn marker_exists(path: &Path) -> Result<bool, SessionError> {
    match kind(path)? {
        None => Ok(false),
        Some(kind) if kind.is_file() => {
            if fs::read(path).map_err(|source| at(path, source))? == MARKER {
                return Ok(true);
            }
            Err(invalid(path, "invalid artifact ownership marker"))
        }
        _ => Err(invalid(path, "invalid artifact ownership marker type")),
    }
}

fn owned_index(log: &Path) -> Result<bool, SessionError> {
    let index = artifact_owners::path(log);
    match kind(&index)? {
        None => Ok(false),
        Some(kind) if kind.is_file() => Ok(true),
        _ => Err(invalid(&index, "invalid artifact ownership index type")),
    }
}

/// The physical member directories protected by the tree lock are the
/// inventory: a staged member or reviewer publishes its log and journal
/// together. A directory/listing error must not mean an empty subtree.
pub(super) fn logs(root_dir: &Path) -> Result<Vec<PathBuf>, SessionError> {
    let mut members = vec![root_dir.to_owned()];
    let children = root_dir.join(SUBAGENTS_DIR);
    match kind(&children)? {
        None => {}
        Some(kind) if kind.is_dir() => {
            for entry in fs::read_dir(&children).map_err(|source| at(&children, source))? {
                let entry = entry.map_err(|source| at(&children, source))?;
                if entry
                    .file_name()
                    .to_str()
                    .is_none_or(|name| name.parse::<SessionId>().is_err())
                {
                    continue;
                }
                let path = entry.path();
                if !entry
                    .file_type()
                    .map_err(|source| at(&path, source))?
                    .is_dir()
                {
                    return Err(invalid(&path, "invalid child session directory"));
                }
                members.push(path);
            }
        }
        _ => return Err(invalid(&children, "invalid child session directory")),
    }
    let mut inventory = Vec::new();
    for member in members {
        log_if_present(&member, true, &mut inventory)?;
        let reviewer = member.join(REVIEWER_DIR);
        match kind(&reviewer)? {
            None => {}
            Some(kind) if kind.is_dir() => log_if_present(&reviewer, false, &mut inventory)?,
            _ => return Err(invalid(&reviewer, "invalid reviewer directory")),
        }
    }
    Ok(inventory)
}

fn log_if_present(
    dir: &Path,
    required: bool,
    inventory: &mut Vec<PathBuf>,
) -> Result<(), SessionError> {
    let log = dir.join(EVENTS_FILE);
    match kind(&log)? {
        Some(kind) if kind.is_file() => inventory.push(log),
        None if !required && !owned_index(&log)? => {}
        _ => return Err(invalid(&log, "missing or invalid session log")),
    }
    Ok(())
}

pub(super) fn state(root_dir: &Path) -> Result<State, SessionError> {
    let seal = root_dir.join(SEAL);
    let sealed = marker_exists(&seal)?;
    let intent = marker_exists(&root_dir.join(INTENT))?;
    match (sealed, intent) {
        (true, true) => Err(invalid(&seal, "contradictory artifact ownership markers")),
        (true, false) => Ok(State::Sealed),
        (false, true) => Ok(State::Converting),
        (false, false) => {
            for log in logs(root_dir)? {
                if owned_index(&log)? {
                    return Err(invalid(
                        &seal,
                        "artifact ownership index without a tree marker",
                    ));
                }
            }
            // The creation envelope is the downgrade fence. In particular a
            // v6+ tree with *both* its marker and journal lost is not legacy.
            if log_format(&root_dir.join(EVENTS_FILE))?
                .flatten()
                .is_some_and(|v| v >= FIRST_OWNERSHIP_FORMAT)
            {
                return Err(invalid(&seal, "missing artifact ownership marker"));
            }
            Ok(State::Legacy)
        }
    }
}

pub(super) fn begin(root_dir: &Path) -> Result<(), SessionError> {
    write_marker(root_dir, INTENT)
}

/// A sealed tree can only upgrade from a complete, uniform, supported
/// format. Mixed formats are allowed only under the durable conversion intent.
pub(super) fn needs_history_conversion(root_dir: &Path) -> Result<bool, SessionError> {
    let formats = logs(root_dir)?
        .iter()
        .map(|log| log_format(log).map(Option::flatten))
        .collect::<Result<Vec<_>, _>>()?;
    let Some(format) = formats
        .iter()
        .copied()
        .flatten()
        .find(|format| super::history::convertible(*format))
    else {
        return Ok(false);
    };
    if format < FIRST_OWNERSHIP_FORMAT || formats.iter().any(|observed| *observed != Some(format)) {
        return Err(invalid(
            root_dir,
            "sealed tree cannot convert mixed or pre-ownership history formats",
        ));
    }
    Ok(true)
}

/// Start conversion of an already indexed tree without a markerless window.
pub(super) fn begin_history_conversion(root_dir: &Path) -> Result<(), SessionError> {
    replace(&root_dir.join(SEAL), &root_dir.join(INTENT))?;
    fsync_directory(root_dir)?;
    Ok(())
}

fn write_marker(root_dir: &Path, marker: &str) -> Result<(), SessionError> {
    let stage = root_dir.join("artifact-ownership.marker.tmp");
    write_staged(&stage, MARKER)?;
    replace(&stage, &root_dir.join(marker))?;
    fsync_directory(root_dir)?;
    Ok(())
}

pub(super) fn recover(root_dir: &Path) -> Result<(), SessionError> {
    artifact_refs::validate_unresolved(root_dir).map_err(|source| at(root_dir, source))?;
    for log in index_inventory(root_dir)? {
        artifact_owners::recover_existing(&log)?;
    }
    Ok(())
}

fn index_inventory(root_dir: &Path) -> Result<Vec<PathBuf>, SessionError> {
    let logs = logs(root_dir)?;
    for log in &logs {
        if !owned_index(log)? {
            return Err(invalid(
                &artifact_owners::path(log),
                "missing artifact ownership index",
            ));
        }
    }
    Ok(logs)
}

pub(super) fn finish(root_dir: &Path) -> Result<(), SessionError> {
    artifact_refs::initialize_unresolved(root_dir).map_err(|source| at(root_dir, source))?;
    recover(root_dir)?;
    queue_inventory(root_dir)?;
    replace(&root_dir.join(INTENT), &root_dir.join(SEAL))?;
    fsync_directory(root_dir)?;
    Ok(())
}

/// The validated sealed inventory, refusing a partial or backup-holding tree.
/// The caller still checks journal integrity and live ownership before unlink.
pub(in crate::session) fn artifact_owner_logs(
    root_dir: &Path,
) -> Result<Vec<PathBuf>, SessionError> {
    let logs = sealed_inventory(root_dir)?;
    if marker_exists(&root_dir.join(ARCHIVING))? || backups_present(root_dir, &logs)? {
        return Err(invalid(
            &root_dir.join(SEAL),
            "history conversion or member retirement still holds backup blobs",
        ));
    }
    Ok(logs)
}

pub(super) fn sealed_inventory(root_dir: &Path) -> Result<Vec<PathBuf>, SessionError> {
    let seal = root_dir.join(SEAL);
    if !marker_exists(&seal)? || marker_exists(&root_dir.join(INTENT))? {
        return Err(invalid(
            &seal,
            "artifact ownership conversion is not sealed",
        ));
    }
    index_inventory(root_dir)
}

fn archive_parent(root_dir: &Path) -> Option<PathBuf> {
    // A pending v2 tree may be in a work directory, rather than a month.
    // Never clear its handoff marker until after it reaches the month layout.
    let month = root_dir.parent()?;
    crate::session::Month::parse(month.file_name()?.to_str()?)?;
    Some(month.parent()?.join(crate::session::layout::BACKUP_DIR))
}

pub(super) fn mark_archiving(root_dir: &Path) -> Result<(), SessionError> {
    if marker_exists(&root_dir.join(ARCHIVING))? {
        return Ok(());
    }
    write_marker(root_dir, ARCHIVING)
}

pub(super) fn finish_archiving(root_dir: &Path) -> Result<(), SessionError> {
    let marker = root_dir.join(ARCHIVING);
    if !marker_exists(&marker)? {
        return Ok(());
    }
    let Some(archive) = archive_parent(root_dir) else {
        return Ok(());
    };
    if backups_present(root_dir, &logs(root_dir)?)? {
        return Ok(());
    }
    // The rmtree may have become visible just before a process crashed.
    // Ensure that absence survives power loss before allowing unlink.
    if kind(&archive)?.is_some() {
        fsync_directory(&archive)?;
    } else if let Some(sessions) = archive.parent() {
        fsync_directory(sessions)?;
    }
    fs::remove_file(&marker).map_err(|source| at(&marker, source))?;
    fsync_directory(root_dir)?;
    Ok(())
}

pub(super) fn backups_present(root_dir: &Path, logs: &[PathBuf]) -> Result<bool, SessionError> {
    if let Some((archive, root)) = archive_parent(root_dir).zip(root_dir.file_name()) {
        match kind(&archive)? {
            None => {}
            Some(kind_) if kind_.is_dir() => {
                if kind(&archive.join(root))?.is_some() {
                    return Ok(true);
                }
            }
            _ => {
                return Err(invalid(
                    &archive,
                    "invalid converted history backup directory",
                ));
            }
        }
    }
    let retired = |name: &str| name.starts_with(".retired-") && name.ends_with(".tmp");
    let children = root_dir.join(SUBAGENTS_DIR);
    let mut dirs = logs
        .iter()
        .filter_map(|log| log.parent())
        .collect::<Vec<_>>();
    if kind(&children)?.is_some() {
        dirs.push(&children);
    }
    for dir in dirs {
        for entry in fs::read_dir(dir).map_err(|source| at(dir, source))? {
            let entry = entry.map_err(|source| at(dir, source))?;
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| is_log_backup(name) || retired(name))
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn queue_inventory(root_dir: &Path) -> Result<(), SessionError> {
    let blobs_dir = root_dir.join(BLOBS_DIR);
    let entries = match kind(&blobs_dir)? {
        None => return Ok(()),
        Some(kind) if kind.is_dir() => {
            fs::read_dir(&blobs_dir).map_err(|source| at(&blobs_dir, source))?
        }
        _ => return Err(invalid(&blobs_dir, "invalid artifact blob directory")),
    };
    let mut digests = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| at(&blobs_dir, source))?;
        if let Ok(name) = entry.file_name().into_string()
            && blobs::is_digest(&name)
        {
            digests.push(name);
        }
    }
    crate::session::artifact_cleanup::queue_candidates(root_dir, digests)
        .map_err(|source| at(&blobs_dir, source))
}

/// Reads each complete legacy record before allowing a seal. The snapshot
/// uses exactly the complete byte prefix and the sequence of each owner.
pub(super) fn index_history(root_dir: &Path) -> Result<(), SessionError> {
    let dir = root_dir.join(BLOBS_DIR);
    let mut graph = artifact_refs::ManifestGraph::new(&dir);
    for log in logs(root_dir)? {
        let file = fs::File::open(&log).map_err(|source| at(&log, source))?;
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        let mut snapshot = artifact_owners::Snapshot::new();
        let mut length = 0;
        let mut previous = 0;
        let values = blobs::tree_blob_dir(&log);
        loop {
            line.clear();
            if reader
                .read_until(b'\n', &mut line)
                .map_err(|source| at(&log, source))?
                == 0
            {
                break;
            }
            if !line.ends_with(b"\n") {
                // Matches the event loader's treatment of a crash-torn last
                // line. It cannot have committed a durable event owner.
                drop(reader);
                let file = fs::OpenOptions::new()
                    .write(true)
                    .open(&log)
                    .map_err(|source| at(&log, source))?;
                file.set_len(length)
                    .and_then(|()| file.sync_all())
                    .map_err(|source| at(&log, source))?;
                break;
            }
            length += line.len() as u64;
            if line == b"\n" {
                continue;
            }
            let value: serde_json::Value =
                serde_json::from_slice(&line).map_err(|source| SessionError::Json {
                    path: log.clone(),
                    source,
                })?;
            let seq = value
                .get("seq")
                .and_then(serde_json::Value::as_u64)
                .filter(|&seq| seq > previous)
                .ok_or_else(|| {
                    invalid(
                        &log,
                        "invalid event sequence for artifact ownership migration",
                    )
                })?;
            previous = seq;
            let mut edges = artifact_refs::references_in_value(value, &mut |digest| {
                blobs::read(&values, digest)
            })
            .map_err(|source| at(&log, source))?;
            graph
                .expand(&mut edges)
                .map_err(|source| at(&log, source))?;
            if !edges.is_empty() {
                snapshot.insert(seq, edges);
            }
        }
        if previous == 0 {
            return Err(invalid(
                &log,
                "empty log during artifact ownership migration",
            ));
        }
        artifact_owners::rebuild_after_history_conversion(&log, length, snapshot)?;
    }
    artifact_refs::record_unresolved(root_dir, graph.missing())
        .map_err(|source| at(root_dir, source))
}

/// Indexes and seals a tree whose current-format logs were written outside a
/// store, such as synthetic ones, as the store does for a tree it creates.
#[cfg(any(test, feature = "test-support"))]
pub fn seal_artifact_ownership_for_test(root_dir: &Path) -> Result<(), SessionError> {
    begin(root_dir)?;
    index_history(root_dir)?;
    finish(root_dir)
}

#[cfg(any(test, feature = "test-support"))]
pub fn strip_artifact_ownership_for_test(root_dir: &Path) -> Result<(), SessionError> {
    let mut paths = vec![root_dir.join(SEAL), root_dir.join(INTENT)];
    for log in logs(root_dir)? {
        paths.push(artifact_owners::path(&log));
        paths.push(log.with_file_name(".artifact-owners.pending"));
    }
    for entry in fs::read_dir(root_dir).map_err(|source| at(root_dir, source))? {
        let entry = entry.map_err(|source| at(root_dir, source))?;
        let path = entry.path();
        if artifact_refs::is_unresolved_scaffold_entry(
            &entry.file_name(),
            entry
                .file_type()
                .map_err(|source| at(&path, source))?
                .is_file(),
        ) {
            paths.push(path);
        }
    }
    for path in paths {
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(source) if source.kind() == io::ErrorKind::NotFound => {}
            Err(source) => return Err(at(&path, source)),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeSet;

    fn write_log(dir: &Path, digest: &str, format: u32) -> PathBuf {
        #[cfg(unix)]
        super::super::create_unix_session_directory_all(dir).unwrap();
        #[cfg(windows)]
        super::super::create_windows_session_directory(dir).unwrap();
        let log = dir.join(EVENTS_FILE);
        let record = json!({"seq": 1, "payload": {
            "type": "session_created", "history_format": format, "extra": format!("artifact://sha256/{digest}")
        }});
        fs::write(&log, format!("{record}\n")).unwrap();
        log
    }

    #[test]
    fn artifact_ownership_resumes_partial_migration_of_child_and_reviewer_logs() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let child = root
            .join(SUBAGENTS_DIR)
            .join(SessionId::new_v7().to_string());
        let reviewer = child.join(REVIEWER_DIR);
        let expected_root = "a".repeat(64);
        let expected_child = "b".repeat(64);
        let expected_reviewer = "c".repeat(64);
        let root_log = write_log(&root, &expected_root, cookie_agent_protocol::HISTORY_FORMAT);
        let child_log = write_log(
            &child,
            &expected_child,
            cookie_agent_protocol::HISTORY_FORMAT,
        );
        let reviewer_log = write_log(
            &reviewer,
            &expected_reviewer,
            cookie_agent_protocol::HISTORY_FORMAT,
        );
        let hidden = "d".repeat(64);
        let output = format!(
            "{} artifact://sha256/{hidden}",
            "x".repeat(blobs::OUTPUT_BLOB_MIN_BYTES)
        );
        let externalized = blobs::digest(output.as_bytes());
        let mut payload = json!({"type":"tool_call_terminated", "result":{"output":output}});
        let mut values = blobs::Blobs::new();
        blobs::externalize(&mut payload, &mut |digest, bytes| {
            values.insert(digest.to_owned(), bytes);
        });
        blobs::write_synced(&reviewer.join(BLOBS_DIR), &values).unwrap();
        let mut written = fs::read_to_string(&reviewer_log).unwrap();
        let record = json!({"seq":2, "payload":payload});
        written.push_str(&format!("{record}\n"));
        fs::write(&reviewer_log, written).unwrap();
        let _lock = match super::super::try_acquire(&root).unwrap() {
            super::super::SessionOwnership::Owned(lock) => lock,
            _ => panic!("temporary tree is foreign"),
        };
        begin(&root).unwrap();
        // Crash after publishing just one (now stale) snapshot.
        artifact_owners::initialize(
            &root_log,
            fs::metadata(&root_log).unwrap().len(),
            Default::default(),
        )
        .unwrap();
        assert!(artifact_owner_logs(&root).is_err());
        assert!(state(&root).unwrap() == State::Converting);
        index_history(&root).unwrap();
        finish(&root).unwrap();
        assert_eq!(artifact_owner_logs(&root).unwrap().len(), 3);
        for (log, expected) in [
            (root_log, BTreeSet::from([expected_root])),
            (child_log, BTreeSet::from([expected_child])),
            (
                reviewer_log,
                BTreeSet::from([expected_reviewer, hidden, externalized]),
            ),
        ] {
            assert_eq!(artifact_owners::committed_digests(&log).unwrap(), expected);
        }
    }

    #[test]
    fn artifact_ownership_waits_for_backup_handoff_and_retired_members() {
        let temp = tempfile::tempdir().unwrap();
        let id = SessionId::new_v7();
        let root = temp.path().join("2026-02").join(id.to_string());
        let reviewer = root.join(REVIEWER_DIR);
        write_log(
            &root,
            &"a".repeat(64),
            cookie_agent_protocol::HISTORY_FORMAT,
        );
        write_log(
            &reviewer,
            &"b".repeat(64),
            cookie_agent_protocol::HISTORY_FORMAT,
        );
        let _lock = match super::super::try_acquire(&root).unwrap() {
            super::super::SessionOwnership::Owned(lock) => lock,
            _ => panic!("temporary tree is foreign"),
        };
        begin(&root).unwrap();
        index_history(&root).unwrap();
        finish(&root).unwrap();
        let backup_name = "events.jsonl.v5.bak";
        let local = reviewer.join(backup_name);
        fs::write(&local, b"old reviewer history").unwrap();
        assert!(artifact_owner_logs(&root).is_err());
        mark_archiving(&root).unwrap();
        let archive = temp
            .path()
            .join(crate::session::layout::BACKUP_DIR)
            .join(id.to_string());
        fs::create_dir_all(archive.join(REVIEWER_DIR)).unwrap();
        fs::rename(&local, archive.join(REVIEWER_DIR).join(backup_name)).unwrap();
        finish_archiving(&root).unwrap();
        assert!(artifact_owner_logs(&root).is_err());
        fs::remove_dir_all(archive).unwrap();
        // A process crash here, before syncing archive removal, must not
        // convert visible absence into permission to unlink referenced bytes.
        assert!(artifact_owner_logs(&root).is_err());
        super::super::convert_tree(id, &root).unwrap();
        assert_eq!(artifact_owner_logs(&root).unwrap().len(), 2);
        let child_retirement = root.join(SUBAGENTS_DIR).join(".retired-child.tmp");
        fs::create_dir_all(&child_retirement).unwrap();
        assert!(artifact_owner_logs(&root).is_err());
        fs::remove_dir(child_retirement).unwrap();
        assert_eq!(artifact_owner_logs(&root).unwrap().len(), 2);
    }

    #[test]
    fn goal_history_upgrade_converts_and_reseals_ownership() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let golden = include_str!(
            "../../../../engine/tests/fixtures/history/6/delegation/01a263ac-49d6-7f11-8859-3d16c698bcf4/events.jsonl"
        );
        let creation = golden.lines().next().unwrap();
        let creation_json: serde_json::Value = serde_json::from_str(creation).unwrap();
        let id: SessionId = creation_json["session_id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        let digest = "a".repeat(64);
        let goal = json!({
            "session_id": id, "run_id": null, "seq": 2,
            "timestamp": creation_json["timestamp"],
            "payload": {"type":"goal_activated", "goal_id":cookie_agent_protocol::GoalId::new_v7(),
                "objective":format!("Verify artifact://sha256/{digest}"), "revision":0},
        });
        let log = write_log(&root, &digest, 6);
        let original = format!("{creation}\n{goal}\n");
        fs::write(&log, original.as_bytes()).unwrap();
        let _lock = match super::super::try_acquire(&root).unwrap() {
            super::super::SessionOwnership::Owned(lock) => lock,
            _ => panic!("temporary tree is foreign"),
        };
        begin(&root).unwrap();
        index_history(&root).unwrap();
        finish(&root).unwrap();

        let conversion = super::super::convert_tree(id, &root).unwrap();
        assert_eq!(conversion.converted, [(id, 6)]);
        assert!(state(&root).unwrap() == State::Sealed);
        recover(&root).unwrap();
        assert_eq!(
            log_format(&log).unwrap().flatten(),
            Some(cookie_agent_protocol::HISTORY_FORMAT)
        );
        assert_eq!(
            fs::read_to_string(root.join("events.jsonl.v6.bak")).unwrap(),
            original
        );
        assert_eq!(
            artifact_owners::committed_digests(&log).unwrap(),
            BTreeSet::from([digest])
        );
        // An old backup is still a conservative dependency of the collector.
        assert!(artifact_owner_logs(&root).is_err());
        assert_eq!(
            super::super::convert_tree(id, &root).unwrap(),
            super::super::TreeConversion::default()
        );
    }

    #[test]
    fn goal_history_upgrade_retires_pending_ownership_from_the_frozen_acp_tree() {
        fn copy_tree(source: &Path, target: &Path) {
            fs::create_dir_all(target).unwrap();
            for entry in fs::read_dir(source).unwrap() {
                let entry = entry.unwrap();
                let destination = target.join(entry.file_name());
                if entry.file_type().unwrap().is_dir() {
                    copy_tree(&entry.path(), &destination);
                } else {
                    fs::copy(entry.path(), destination).unwrap();
                }
            }
        }

        let temp = tempfile::tempdir().unwrap();
        let name = "01a263ac-b1db-7070-a6fa-5ab55bc08541";
        let id = name.parse().unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../engine/tests/fixtures/history/6/acp")
            .join(name);
        let root = temp.path().join(name);
        copy_tree(&source, &root);
        let _lock = match super::super::try_acquire(&root).unwrap() {
            super::super::SessionOwnership::Owned(lock) => lock,
            _ => panic!("temporary tree is foreign"),
        };
        let original = fs::read(root.join(EVENTS_FILE)).unwrap();
        let owners = artifact_owners::committed_digests(&root.join(EVENTS_FILE)).unwrap();
        assert!(root.join(".artifact-owners.pending").is_file());
        let conversion = super::super::convert_tree(id, &root).unwrap();
        assert!(conversion.converted.contains(&(id, 6)));
        assert!(state(&root).unwrap() == State::Sealed);
        recover(&root).unwrap();
        assert!(!root.join(".artifact-owners.pending").exists());
        assert_eq!(
            artifact_owners::committed_digests(&root.join(EVENTS_FILE)).unwrap(),
            owners
        );
        assert_eq!(
            fs::read(root.join("events.jsonl.v6.bak")).unwrap(),
            original
        );
    }

    #[test]
    fn goal_history_upgrade_refuses_mixed_sealed_formats_before_rewriting() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let digest = "a".repeat(64);
        let log = write_log(&root, &digest, 6);
        let reviewer = write_log(
            &root.join(REVIEWER_DIR),
            &digest,
            cookie_agent_protocol::HISTORY_FORMAT + 1,
        );
        let original = fs::read(&log).unwrap();
        let reviewer_original = fs::read(&reviewer).unwrap();
        let _lock = match super::super::try_acquire(&root).unwrap() {
            super::super::SessionOwnership::Owned(lock) => lock,
            _ => panic!("temporary tree is foreign"),
        };
        begin(&root).unwrap();
        index_history(&root).unwrap();
        finish(&root).unwrap();
        assert!(super::super::convert_tree(SessionId::new_v7(), &root).is_err());
        assert!(state(&root).unwrap() == State::Sealed);
        assert_eq!(fs::read(&log).unwrap(), original);
        assert_eq!(fs::read(&reviewer).unwrap(), reviewer_original);
    }

    #[test]
    fn sealed_ownership_validation_never_recounts_history() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let id = SessionId::new_v7();
        let log = write_log(
            &root,
            &"a".repeat(64),
            cookie_agent_protocol::HISTORY_FORMAT,
        );
        let _lock = match super::super::try_acquire(&root).unwrap() {
            super::super::SessionOwnership::Owned(lock) => lock,
            _ => panic!("temporary tree is foreign"),
        };
        begin(&root).unwrap();
        index_history(&root).unwrap();
        finish(&root).unwrap();
        let original = fs::read(&log).unwrap();
        // A history read would fail JSON decoding; owner-only validation must
        // not attempt it or silently replace the journal from history.
        fs::write(&log, vec![b'?'; original.len()]).unwrap();
        eprintln!("RC_BEGIN recovery");
        let recovered = super::super::convert_tree(id, &root);
        eprintln!("RC_END recovery");
        assert_eq!(recovered.unwrap(), super::super::TreeConversion::default());
        let index = artifact_owners::path(&log);
        fs::write(&index, b"invalid\n").unwrap();
        assert!(super::super::convert_tree(id, &root).is_err());
        assert_eq!(fs::read(&index).unwrap(), b"invalid\n");
        fs::remove_file(&index).unwrap();
        assert!(super::super::convert_tree(id, &root).is_err());
        assert!(!index.exists());
        // Even the loss of *both* the seal and journal is distinguishable
        // from pre-ownership history by the creation format.
        fs::write(&log, original).unwrap();
        fs::remove_file(root.join(SEAL)).unwrap();
        assert!(super::super::convert_tree(id, &root).is_err());
        assert!(!index.exists());
    }
}

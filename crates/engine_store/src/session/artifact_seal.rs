//! The seal on a session tree's artifact ownership
//! (`docs/site/specs/artifact-ownership.md`), and what taking a tree for
//! writing checks before anything in it changes.
//!
//! A tree is sealed while it is still staged for publication, once every log
//! in it has its owner journal, so a published tree always has the seal. One
//! without it is damaged, or older than history format 6.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use super::{
    BLOBS_DIR, CacheSync, EVENTS_FILE, REVIEWER_DIR, SUBAGENTS_DIR, SessionError, SessionId,
    replace_cache_file,
};
use crate::events::{
    artifact_owners,
    artifact_refs::{self, SEAL},
    blobs,
};

const MARKER: &[u8] = b"cookie-artifact-ownership 1\n";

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

/// The history format the log at `path` declares on its first line, if it
/// declares one.
fn log_format(path: &Path) -> Result<Option<u32>, SessionError> {
    use io::BufRead as _;
    let mut first = Vec::new();
    fs::File::open(path)
        .and_then(|file| io::BufReader::new(file).read_until(b'\n', &mut first))
        .map_err(|source| at(path, source))?;
    Ok(serde_json::from_slice::<serde_json::Value>(&first)
        .ok()
        .and_then(|creation| crate::events::declared_history_format(creation.get("payload")?)))
}

/// Checks the tree at `root_dir`, whose lock the caller holds, before
/// anything in it is written, and finishes the owner commits a crash cut
/// short. A log of a history format this build does not read refuses the
/// whole tree and leaves every file as it is.
pub(super) fn prepare_tree(root_dir: &Path) -> Result<(), SessionError> {
    let logs = logs(root_dir)?;
    for log in &logs {
        if let Some(format) = log_format(log)? {
            crate::events::check_history_format(log, Some(format))?;
        }
    }
    let seal = root_dir.join(SEAL);
    if !marker_exists(&seal)? {
        // A log that predates history formats predates the seal too.
        crate::events::check_history_format(&logs[0], log_format(&logs[0])?)?;
        return Err(invalid(&seal, "missing artifact ownership marker"));
    }
    recover(root_dir)
}

fn recover(root_dir: &Path) -> Result<(), SessionError> {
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

/// Seals a new tree while it is still staged for publication. Writers have
/// already installed its owner journals from the records they serialized.
pub(super) fn seal(root_dir: &Path) -> Result<(), SessionError> {
    artifact_refs::initialize_unresolved(root_dir).map_err(|source| at(root_dir, source))?;
    recover(root_dir)?;
    queue_inventory(root_dir)?;
    replace_cache_file(&root_dir.join(SEAL), MARKER, CacheSync::Durable)
}

/// The logs whose owner journals say what the sealed tree's blobs are for,
/// refused while a retired member's folder is still being removed. The caller
/// still checks journal integrity and live ownership before unlink.
pub(super) fn artifact_owner_logs(root_dir: &Path) -> Result<Vec<PathBuf>, SessionError> {
    let seal = root_dir.join(SEAL);
    if !marker_exists(&seal)? {
        return Err(invalid(&seal, "artifact ownership is not sealed"));
    }
    let logs = index_inventory(root_dir)?;
    if retired_member_present(root_dir, &logs)? {
        return Err(invalid(&seal, "a retired member still holds blobs"));
    }
    Ok(logs)
}

fn retired_member_present(root_dir: &Path, logs: &[PathBuf]) -> Result<bool, SessionError> {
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
                .is_some_and(|name| name.starts_with(".retired-") && name.ends_with(".tmp"))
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

/// Indexes and seals a tree whose logs were written outside a store, such as
/// synthetic ones, as the store does for a tree it creates.
#[cfg(any(test, feature = "test-support"))]
pub fn seal_artifact_ownership_for_test(root_dir: &Path) -> Result<(), SessionError> {
    let dir = root_dir.join(BLOBS_DIR);
    let mut graph = artifact_refs::ManifestGraph::new(&dir);
    for log in logs(root_dir)? {
        let values = blobs::tree_blob_dir(&log);
        let bytes = fs::read(&log).map_err(|source| at(&log, source))?;
        let mut snapshot = artifact_owners::Snapshot::new();
        for line in bytes
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
        {
            let value: serde_json::Value =
                serde_json::from_slice(line).map_err(|source| SessionError::Json {
                    path: log.clone(),
                    source,
                })?;
            let seq = value["seq"]
                .as_u64()
                .ok_or_else(|| invalid(&log, "a record without a sequence"))?;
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
        artifact_owners::initialize(&log, bytes.len() as u64, snapshot)?;
    }
    artifact_refs::record_unresolved(root_dir, graph.missing())
        .map_err(|source| at(root_dir, source))?;
    seal(root_dir)
}

#[cfg(any(test, feature = "test-support"))]
pub fn strip_artifact_ownership_for_test(root_dir: &Path) -> Result<(), SessionError> {
    let mut paths = vec![root_dir.join(SEAL)];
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
    use serde_json::json;

    use super::*;
    use crate::events::EventLogError;

    /// A sealed tree in `root` of the root's log and its reviewer's, each
    /// naming an artifact. Returns the root's log.
    fn sealed_tree(root: &Path) -> PathBuf {
        for (dir, digest) in [(root.to_owned(), "a"), (root.join(REVIEWER_DIR), "b")] {
            #[cfg(unix)]
            crate::session::create_unix_session_directory_all(&dir).expect("a session folder");
            #[cfg(windows)]
            crate::session::create_windows_session_directory(&dir).expect("a session folder");
            let record = json!({"seq": 1, "payload": {
                "type": "session_created",
                "history_format": cookie_agent_protocol::HISTORY_FORMAT,
                "extra": format!("artifact://sha256/{}", digest.repeat(64)),
            }});
            fs::write(dir.join(EVENTS_FILE), format!("{record}\n")).expect("a log");
        }
        seal_artifact_ownership_for_test(root).expect("seal");
        root.join(EVENTS_FILE)
    }

    #[test]
    fn a_retired_member_holds_back_the_owner_logs() {
        let temporary = tempfile::tempdir().expect("temporary directory");
        let root = temporary.path().join("root");
        sealed_tree(&root);
        assert_eq!(artifact_owner_logs(&root).expect("sealed").len(), 2);
        let retired = root.join(SUBAGENTS_DIR).join(".retired-child.tmp");
        fs::create_dir_all(&retired).expect("a retired member");
        assert!(artifact_owner_logs(&root).is_err());
        fs::remove_dir(retired).expect("remove it");
        assert_eq!(artifact_owner_logs(&root).expect("sealed").len(), 2);
    }

    #[test]
    fn preparing_a_sealed_tree_never_recounts_history() {
        let temporary = tempfile::tempdir().expect("temporary directory");
        let root = temporary.path().join("root");
        let log = sealed_tree(&root);
        // A read past the first record would fail to decode: only the
        // journals are checked, and never replaced from history.
        let original = fs::read(&log).expect("the log");
        fs::write(&log, [&original[..], b"????\n"].concat()).expect("damage the log");
        prepare_tree(&root).expect("the journals are whole");
        fs::write(&log, &original).expect("restore the log");

        let index = artifact_owners::path(&log);
        let journal = fs::read(&index).expect("the journal");
        fs::write(&index, b"invalid\n").expect("damage the journal");
        assert!(prepare_tree(&root).is_err());
        assert_eq!(fs::read(&index).expect("the journal"), b"invalid\n");
        fs::remove_file(&index).expect("lose the journal");
        assert!(prepare_tree(&root).is_err());
        assert!(!index.exists());
        fs::write(&index, journal).expect("restore the journal");
        fs::remove_file(root.join(SEAL)).expect("lose the seal");
        assert!(prepare_tree(&root).is_err());
        assert!(!root.join(SEAL).exists());
    }

    /// One log of a format this build does not read refuses the whole tree
    /// before anything in it changes.
    #[test]
    fn a_member_of_another_history_format_refuses_the_tree() {
        for format in [6, cookie_agent_protocol::HISTORY_FORMAT + 1] {
            let temporary = tempfile::tempdir().expect("temporary directory");
            let root = temporary.path().join("root");
            sealed_tree(&root);
            let reviewer = root.join(REVIEWER_DIR).join(EVENTS_FILE);
            let record = json!({"seq": 1, "payload": {
                "type": "session_created", "history_format": format,
            }});
            fs::write(&reviewer, format!("{record}\n")).expect("a log");
            let error = prepare_tree(&root).expect_err("another format");
            assert!(
                matches!(
                    &error,
                    SessionError::Event(
                        EventLogError::UnsupportedHistoryFormat { path, .. }
                        | EventLogError::RequiresNewerEngine { path, .. }
                    ) if *path == reviewer
                ),
                "{error:?}"
            );
        }
    }
}

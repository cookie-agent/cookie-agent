//! Converting a session tree's history to this build's format on disk
//! (`docs/site/specs/compatibility-v1.md` section 8.7).

use std::collections::BTreeSet;

use super::*;
use crate::events::blobs::{self, BLOBS_DIR, LEGACY_ARTIFACTS_DIR};
use crate::events::convert::{self as history, ConvertError};
use crate::ownership::{SessionOwnership, try_acquire};

mod artifact_migration;
pub(super) use artifact_migration::artifact_owner_logs;
#[cfg(any(test, feature = "test-support"))]
pub use artifact_migration::{seal_artifact_ownership_for_test, strip_artifact_ownership_for_test};

/// Seals a new tree while it is still staged for publication. Writers have
/// already installed its owner journals from the records they serialized.
pub(super) fn seal_artifact_ownership(root_dir: &Path) -> Result<(), SessionError> {
    artifact_migration::begin(root_dir)?;
    artifact_migration::finish(root_dir)
}

/// What converting one session tree did.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TreeConversion {
    /// Each log converted, with the history format it had.
    pub converted: Vec<(SessionId, u32)>,
    /// Each log left as it is because no conversion from its format exists:
    /// `None` for one written before history formats, else its format.
    pub left: Vec<(SessionId, Option<u32>)>,
    /// The tree's artifacts moved from `artifacts/` to `blobs/`.
    pub artifacts_moved: bool,
}

/// What one member's log needs.
enum Stage {
    Current,
    Staged(Staged),
    Left(Option<u32>),
}

/// One log converted and written beside its original, not yet in place.
struct Staged {
    dir: PathBuf,
    format: u32,
    log: PathBuf,
    /// The `metadata` cache folded from it; none for a reviewer log, which
    /// keeps none.
    metadata: Option<PathBuf>,
    /// The blobs the log stopped naming.
    obsolete: BTreeSet<String>,
}

/// The blobs a conversion stopped naming, as a JSON list beside the tree's
/// root log. Backups of the old logs need them, so they stay until the backups
/// go ([`queue_obsolete_blobs`]).
pub(super) const OBSOLETE_BLOBS_FILE: &str = "artifact-ownership.obsolete";
const LEGACY_OBSOLETE_BLOBS_FILE: &str = "blobs.obsolete";

const STAGED_SUFFIX: &str = "convert.tmp";

/// Converts every log of the tree rooted at `root_dir` (the root's, each
/// child's under `subagents/`, and the approval reviewer's log of each under
/// `reviewer/`) whose history format is older than this build's, together
/// with each session's `metadata` cache. The caller holds the tree's lock.
///
/// The tree's artifacts move from `artifacts/`, where trees kept them
/// before history format 2, to `blobs/` first. Then the blobs the
/// conversion moves values to, each converted log, and its `metadata`,
/// folded from it, are written beside the originals and synced. Only once
/// every log converted does each original become `events.jsonl.v<N>.bak`
/// and the new file take its place; `subagents/index.json`, a cache of the
/// old summaries, is removed and rebuilt by the next tree load. A failure
/// before that leaves every original log untouched. The blobs the logs stopped
/// naming are recorded before the first original goes, and stay. A log already
/// current or of an older format no conversion exists from is left for
/// its open to judge. A newer format blocks conversion of the whole tree.
/// Each step can be repeated, so a conversion a crash cut short goes on at
/// the next.
pub fn convert_tree(root: SessionId, root_dir: &Path) -> Result<TreeConversion, SessionError> {
    use artifact_migration::State;

    // Check the whole tree before even recovering an ownership journal:
    // a newer writer's sidecars must be left to a build that understands it.
    let logs = artifact_migration::logs(root_dir)?;
    let mut formats = Vec::with_capacity(logs.len());
    for log in &logs {
        let format = log_format(log)?.flatten();
        if format.is_some_and(|version| version > cookie_agent_protocol::HISTORY_FORMAT) {
            return Err(EventLogError::RequiresNewerEngine {
                path: log.clone(),
                event: None,
                history_format: format,
            }
            .into());
        }
        formats.push(format);
    }
    match artifact_migration::state(root_dir)? {
        State::Sealed => {
            artifact_migration::recover(root_dir)?;
            artifact_migration::finish_archiving(root_dir)?;
            queue_obsolete_blobs(root_dir)?;
            // A later history conversion changes the indexed log bytes. Move
            // the seal back to an intent before replacing any member's log.
            if !artifact_migration::needs_history_conversion(root_dir, &formats)? {
                return Ok(TreeConversion::default());
            }
            artifact_migration::begin_history_conversion(root_dir)?;
        }
        State::Legacy => artifact_migration::begin(root_dir)?,
        State::Converting => {}
    }
    quarantine_legacy_obsolete_blobs(root_dir)?;
    let artifacts_moved = move_legacy_artifacts(root_dir)?;
    let members = logs
        .into_iter()
        .map(|log| {
            let dir = log.parent().expect("log belongs to a member");
            let reviewer = dir.file_name().and_then(|name| name.to_str()) == Some(REVIEWER_DIR);
            let id = if dir == root_dir {
                Some(root)
            } else if reviewer {
                super::reviewer::first_record_session(&log)
            } else {
                dir.file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| name.parse::<SessionId>().ok())
            };
            let id = id.ok_or_else(|| {
                SessionError::Event(EventLogError::Corrupt {
                    path: log.clone(),
                    message: "missing session ID during ownership migration".to_owned(),
                })
            })?;
            Ok((id, dir.to_owned(), !reviewer))
        })
        .collect::<Result<Vec<_>, SessionError>>()?;
    let mut staged = Vec::new();
    let mut conversion = TreeConversion {
        artifacts_moved,
        ..TreeConversion::default()
    };
    for (id, dir, with_metadata) in &members {
        match stage(*id, dir, *with_metadata) {
            Ok(Stage::Staged(log)) => {
                conversion.converted.push((*id, log.format));
                staged.push(log);
            }
            Ok(Stage::Current) => {}
            Ok(Stage::Left(format)) => conversion.left.push((*id, format)),
            Err(error) => {
                for log in &staged {
                    let _ = fs::remove_file(&log.log);
                    if let Some(metadata) = &log.metadata {
                        let _ = fs::remove_file(metadata);
                    }
                }
                return Err(error);
            }
        }
    }
    record_obsolete_blobs(root_dir, &members, &staged)?;
    for log in &staged {
        commit(log)?;
    }
    if !staged.is_empty() {
        let index = root_dir.join(SUBAGENTS_DIR).join(SUBAGENT_INDEX_FILE);
        match fs::remove_file(&index) {
            Ok(()) => fsync_directory(&root_dir.join(SUBAGENTS_DIR))?,
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(SessionError::Io {
                    path: index,
                    source,
                });
            }
        }
    }
    if conversion.left.is_empty() {
        artifact_migration::index_history(root_dir)?;
        artifact_migration::finish(root_dir)?;
    }
    Ok(conversion)
}

/// Adds the blobs the staged logs stopped naming to the tree's record, but for
/// any that a log of the tree still names.
fn record_obsolete_blobs(
    root_dir: &Path,
    members: &[(SessionId, PathBuf, bool)],
    staged: &[Staged],
) -> Result<(), SessionError> {
    let mut obsolete = staged
        .iter()
        .flat_map(|log| log.obsolete.iter().cloned())
        .collect::<BTreeSet<_>>();
    if obsolete.is_empty() {
        return Ok(());
    }
    for (_, dir, _) in members {
        let path = staged
            .iter()
            .find(|log| log.dir == *dir)
            .map_or_else(|| dir.join(EVENTS_FILE), |log| log.log.clone());
        keep_unnamed(&path, &mut obsolete)?;
    }
    let path = root_dir.join(OBSOLETE_BLOBS_FILE);
    obsolete.extend(read_obsolete_blobs(root_dir)?);
    let bytes = serde_json::to_vec(&obsolete).map_err(|source| SessionError::Json {
        path: path.clone(),
        source,
    })?;
    let temporary = root_dir.join("artifact-ownership.obsolete.tmp");
    write_staged(&temporary, &bytes)?;
    replace(&temporary, &path)?;
    fsync_directory(root_dir)?;
    Ok(())
}

/// Removes from `digests` every one the log at `path` mentions, as a whole run
/// of hex digits anywhere in it. A log that does not exist mentions nothing.
fn keep_unnamed(path: &Path, digests: &mut BTreeSet<String>) -> Result<(), SessionError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(SessionError::Io {
                path: path.to_owned(),
                source,
            });
        }
    };
    for run in bytes.split(|byte| !byte.is_ascii_hexdigit()) {
        if let Ok(run) = std::str::from_utf8(run)
            && blobs::is_digest(run)
        {
            digests.remove(run);
        }
    }
    Ok(())
}

/// Older maintenance code recognizes `blobs.obsolete` and tries to decide
/// what may be unlinked using bare history digests. Retire that name *before*
/// converting any history so it cannot authorize deletion in a v6 tree.
fn quarantine_legacy_obsolete_blobs(root_dir: &Path) -> Result<(), SessionError> {
    let old = root_dir.join(LEGACY_OBSOLETE_BLOBS_FILE);
    let new = root_dir.join(OBSOLETE_BLOBS_FILE);
    match fs::symlink_metadata(&old) {
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(source) => return Err(SessionError::Io { path: old, source }),
        Ok(meta)
            if !meta.is_file()
                || new.try_exists().map_err(|source| SessionError::Io {
                    path: new.clone(),
                    source,
                })? =>
        {
            return Err(SessionError::Io {
                path: old,
                source: std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "conflicting or invalid backup blob records",
                ),
            });
        }
        Ok(_) => {}
    }
    replace(&old, &new)?;
    fsync_directory(root_dir)?;
    Ok(())
}

fn read_obsolete_blobs(root_dir: &Path) -> Result<BTreeSet<String>, SessionError> {
    let path = root_dir.join(OBSOLETE_BLOBS_FILE);
    match fs::read(&path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).map_err(|source| SessionError::Json { path, source })
        }
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(source) => Err(SessionError::Io { path, source }),
    }
}

/// Whether the file `name` is the backup of a converted log.
pub(super) fn is_log_backup(name: &str) -> bool {
    name.strip_prefix(&format!("{EVENTS_FILE}.v"))
        .and_then(|rest| rest.strip_suffix(".bak"))
        .is_some_and(|format| format.parse::<u32>().is_ok())
}

pub(super) fn mark_history_archive(root_dir: &Path) -> Result<(), SessionError> {
    artifact_migration::mark_archiving(root_dir)
}

pub(super) fn finish_history_archive(root_dir: &Path) -> Result<(), SessionError> {
    artifact_migration::finish_archiving(root_dir)
}

/// An external backup can be discarded only once the tree is sealed and
/// its indexed conversion has survived recovery. The tree lock is held.
pub(super) fn validate_history_backup_disposal(root_dir: &Path) -> Result<(), SessionError> {
    artifact_migration::sealed_inventory(root_dir)?;
    artifact_migration::recover(root_dir)
}

/// Transfers the legacy obsolete list to the ordinary candidate queue once
/// neither local nor archived backups need it. Conversion never unlinks a
/// sealed tree's blobs; only the normal collector can recheck live and
/// temporary owners and unlink. The caller holds the tree lock.
pub(super) fn queue_obsolete_blobs(root_dir: &Path) -> Result<(), SessionError> {
    let path = root_dir.join(OBSOLETE_BLOBS_FILE);
    if !path.try_exists().map_err(|source| SessionError::Io {
        path: path.clone(),
        source,
    })? {
        return Ok(());
    }
    let logs = artifact_migration::sealed_inventory(root_dir)?;
    if artifact_migration::backups_present(root_dir, &logs)? {
        return Ok(());
    }
    let obsolete = read_obsolete_blobs(root_dir)?;
    super::artifact_cleanup::queue_candidates(root_dir, obsolete).map_err(|source| {
        SessionError::Io {
            path: path.clone(),
            source,
        }
    })?;
    fs::remove_file(&path).map_err(|source| SessionError::Io { path, source })?;
    fsync_directory(root_dir)?;
    Ok(())
}

/// Moves the tree's artifacts from `artifacts/`, where trees kept them
/// before history format 2, to `blobs/`: the whole folder when there is no
/// `blobs/` yet, else file by file, so a move a crash cut short goes on at
/// the next conversion. Returns whether there was anything to move.
fn move_legacy_artifacts(root_dir: &Path) -> Result<bool, SessionError> {
    let legacy = root_dir.join(LEGACY_ARTIFACTS_DIR);
    let io_error = |path: &Path| {
        let path = path.to_owned();
        move |source| SessionError::Io { path, source }
    };
    let entries = match fs::read_dir(&legacy) {
        Ok(entries) => entries,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(source) => return Err(io_error(&legacy)(source)),
    };
    let target = root_dir.join(BLOBS_DIR);
    if !target.exists() {
        drop(entries);
        // Windows renames no folder a handle inside it keeps open: the
        // artifacts of a tree not converted yet are read through handles
        // closed after each read.
        fs::rename(&legacy, &target).map_err(io_error(&target))?;
        fsync_directory(root_dir)?;
        return Ok(true);
    }
    for entry in entries {
        let entry = entry.map_err(io_error(&legacy))?;
        let source = entry.path();
        let name = entry.file_name();
        let into = target.join(&name);
        if let Some(digest) = name.to_str().filter(|name| blobs::is_digest(name)) {
            match fs::symlink_metadata(&into) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    replace(&source, &into)?;
                    continue;
                }
                Err(source) => return Err(io_error(&into)(source)),
                Ok(_) => {
                    // Do not discard the old copy solely because a name was
                    // already installed by a previous interrupted move.
                    blobs::read(&target, digest).map_err(io_error(&into))?;
                }
            }
        }
        // Only a verified duplicate, or a temporary a writer left.
        fs::remove_file(&source).map_err(io_error(&source))?;
    }
    fsync_directory(&target)?;
    fs::remove_dir(&legacy).map_err(io_error(&legacy))?;
    fsync_directory(root_dir)?;
    Ok(true)
}

/// The history format the log at `path` declares on its first line: `None`
/// when there is no log, `Some(None)` when it declares none.
pub(super) fn log_format(path: &Path) -> Result<Option<Option<u32>>, SessionError> {
    use std::io::BufRead as _;
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(SessionError::Io {
                path: path.to_owned(),
                source,
            });
        }
    };
    let mut first = Vec::new();
    std::io::BufReader::new(file)
        .read_until(b'\n', &mut first)
        .map_err(|source| SessionError::Io {
            path: path.to_owned(),
            source,
        })?;
    Ok(Some(
        serde_json::from_slice::<serde_json::Value>(&first)
            .ok()
            .as_ref()
            .and_then(history::history_format),
    ))
}

/// Converts one member's log beside the original, when it needs it.
fn stage(id: SessionId, dir: &Path, with_metadata: bool) -> Result<Stage, SessionError> {
    let path = dir.join(EVENTS_FILE);
    let format = match log_format(&path)? {
        None => return Ok(Stage::Current),
        Some(Some(format)) if cookie_agent_protocol::is_current_history_format(format) => {
            return Ok(Stage::Current);
        }
        Some(Some(format)) if history::convertible(format) => format,
        Some(format) => return Ok(Stage::Left(format)),
    };
    let bytes = fs::read(&path).map_err(|source| SessionError::Io {
        path: path.clone(),
        source,
    })?;
    // A torn final record stays in the backup only.
    let complete = bytes
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |at| at + 1);
    let blob_dir = blobs::tree_blob_dir(&path);
    let history::Converted {
        log: converted,
        moved,
        obsolete,
    } = history::convert_bytes(format, &bytes[..complete], Some(&blob_dir)).map_err(
        |error: ConvertError| {
            SessionError::Event(EventLogError::Corrupt {
                path: path.clone(),
                message: error.to_string(),
            })
        },
    )?;
    // The blobs are in place and synced before any log names them.
    blobs::write_synced(&blob_dir, &moved).map_err(|source| SessionError::Io {
        path: blob_dir,
        source,
    })?;
    let log = dir.join(format!("{EVENTS_FILE}.{STAGED_SUFFIX}"));
    let metadata = with_metadata.then(|| dir.join(format!("{SESSION_META_FILE}.{STAGED_SUFFIX}")));
    let staged = Staged {
        dir: dir.to_owned(),
        format,
        log,
        metadata,
        obsolete,
    };
    let result = (|| {
        write_staged(&staged.log, &converted)?;
        let Some(metadata) = &staged.metadata else {
            return Ok(());
        };
        let meta = projection(EventLog::open_read_only(staged.log.clone(), id)?)?
            .meta
            .clone();
        let meta = serde_json::to_vec_pretty(&meta).map_err(|source| SessionError::Json {
            path: metadata.clone(),
            source,
        })?;
        write_staged(metadata, &meta)
    })();
    match result {
        Ok(()) => Ok(Stage::Staged(staged)),
        Err(error) => {
            let _ = fs::remove_file(&staged.log);
            if let Some(metadata) = &staged.metadata {
                let _ = fs::remove_file(metadata);
            }
            Err(error)
        }
    }
}

/// Writes `bytes` as the private file at `path`, replacing what a crash left
/// there, and syncs it.
fn write_staged(path: &Path, bytes: &[u8]) -> Result<(), SessionError> {
    let io_error = |source| SessionError::Io {
        path: path.to_owned(),
        source,
    };
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => {}
        Err(source) => return Err(io_error(source)),
    }
    #[cfg(unix)]
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(io_error)?;
    #[cfg(windows)]
    let mut file =
        cookie_agent_models::secure_store::create_windows_private_file(path).map_err(io_error)?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(io_error)
}

/// Puts one staged log in place: the original stays as its backup.
fn commit(staged: &Staged) -> Result<(), SessionError> {
    let log = staged.dir.join(EVENTS_FILE);
    let backup = staged
        .dir
        .join(format!("{EVENTS_FILE}.v{}.bak", staged.format));
    let backup_error = |source| SessionError::Io {
        path: backup.clone(),
        source,
    };
    match fs::remove_file(&backup) {
        Ok(()) => {}
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => {}
        Err(source) => return Err(backup_error(source)),
    }
    // The backup is a second name for the original, so `events.jsonl` names
    // a complete log at every moment; a copy where links do not work.
    if fs::hard_link(&log, &backup).is_err() {
        // Synced through a handle opened for writing: Windows refuses to
        // flush a read-only one.
        fs::copy(&log, &backup)
            .and_then(|_| fs::OpenOptions::new().write(true).open(&backup)?.sync_all())
            .map_err(backup_error)?;
    }
    fsync_directory(&staged.dir)?;
    // The view cache names lines of the old log. One left behind (a reader
    // held it open) names an older history format, so it is not used.
    let _ = fs::remove_file(staged.dir.join(crate::events::page_file::FILE));
    let _ = fs::remove_file(staged.dir.join(super::VIEW_FILE));
    let _ = fs::remove_file(staged.dir.join(super::STATE_FILE));
    replace(&staged.log, &log)?;
    if let Some(metadata) = &staged.metadata {
        replace(metadata, &meta_path(&staged.dir))?;
    }
    fsync_directory(&staged.dir)?;
    Ok(())
}

fn replace(source: &Path, target: &Path) -> Result<(), SessionError> {
    #[cfg(unix)]
    let result = fs::rename(source, target);
    #[cfg(windows)]
    let result = replace_windows_path_with_retry(source, target);
    result.map_err(|source| SessionError::Io {
        path: target.to_owned(),
        source,
    })
}

/// What upgrading one session tree did.
#[derive(Debug)]
pub enum TreeUpgrade {
    /// Every log was already in this build's history format.
    Current,
    /// Logs were converted, or left as they are (see
    /// [`TreeConversion::left`]).
    Converted(TreeConversion),
    /// Another cookie process holds the tree; it converts it itself.
    InUse,
    Failed(SessionError),
}

/// Converts every session tree of the store under `data_root` to this
/// build's history format, as an owned open would (`cookie sessions
/// upgrade`), after bringing the store to this build's layout the way a
/// daemon's start does. Returns each tree's month folder and root with what
/// happened to it.
pub fn upgrade_sessions(
    data_root: &Path,
) -> Result<Vec<(PathBuf, SessionId, TreeUpgrade)>, SessionError> {
    let sessions = data_root.join(SESSIONS_ROOT_DIR);
    #[cfg(unix)]
    create_unix_session_directory_all(&sessions)?;
    #[cfg(windows)]
    create_windows_session_directory(&sessions)?;
    super::layout::prepare(&sessions, &crate::status::StatusBoard::default())?;
    let mut upgrades = Vec::new();
    for month in super::layout::month_dirs(&sessions) {
        let month_dir = sessions.join(month.to_string());
        for root in super::layout::month_root_ids(&sessions, month) {
            let root_dir = month_dir.join(root.to_string());
            if !root_dir.join(EVENTS_FILE).is_file() {
                continue;
            }
            let upgrade = match try_acquire(&root_dir) {
                Ok(SessionOwnership::Owned(_lock)) => match convert_tree(root, &root_dir) {
                    Ok(conversion) if conversion == TreeConversion::default() => {
                        TreeUpgrade::Current
                    }
                    Ok(conversion) => TreeUpgrade::Converted(conversion),
                    Err(error) => TreeUpgrade::Failed(error),
                },
                Ok(SessionOwnership::Foreign) => TreeUpgrade::InUse,
                Err(source) => TreeUpgrade::Failed(SessionError::Io {
                    path: root_dir.clone(),
                    source,
                }),
            };
            upgrades.push((month_dir.clone(), root, upgrade));
        }
    }
    Ok(upgrades)
}

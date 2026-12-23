//! Archiving sessions (`docs/site/specs/large-sessions.md` section 3): a
//! finished root with its whole tree, or a finished subagent with everything
//! it delegated, packed losslessly into one zstd-compressed tar file, with a
//! small index beside it that answers for the archived sessions without
//! unpacking them.
//!
//! On disk, beside the folders the archive replaced:
//!
//! - `<head>.archive.tar.zst`: the folders (and the archives nested in
//!   them), as they were;
//! - `<head>.archive.json`: the [`ArchiveIndex`], every archived session's
//!   summary and final result.
//!
//! A root's pair lives in its month folder, a subagent's in its root's
//! `subagents/`. Packing writes the archive under a temporary name, then
//! the index, then renames the archive into place: that rename is the commit
//! point, and the folders are removed after it. Unpacking extracts into a
//! temporary folder and checks it, then renames the archive to
//! `<head>.restoring.tar.zst` (its commit point), moves the folders into
//! place, and removes the archive and its index. A crash in between is
//! finished by [`recover_dir`] the next time the store looks there.

use std::io::{BufReader, BufWriter, Write as _};

use jiff::Timestamp;

use super::*;
use crate::ownership::{OWNER_LOCK_FILE, SessionOwnership, try_acquire};

/// The archive file's suffix: `<head>.archive.tar.zst`.
pub const ARCHIVE_SUFFIX: &str = ".archive.tar.zst";
/// The archive index's suffix: `<head>.archive.json`.
pub const ARCHIVE_INDEX_SUFFIX: &str = ".archive.json";
/// An archive whose unpacking committed: `<head>.restoring.tar.zst`.
const RESTORING_SUFFIX: &str = ".restoring.tar.zst";
/// A temporary archive being written: `.packing-<head>-<uuid>`.
const PACKING_PREFIX: &str = ".packing-";
/// A temporary folder an archive is unpacked into: `.unpacking-<head>-<uuid>`.
const UNPACKING_PREFIX: &str = ".unpacking-";
const ARCHIVE_INDEX_VERSION: u32 = 1;
/// The zstd level: level 3 took a 137 MB log to 24.5 MB (section 3.1).
const ZSTD_LEVEL: i32 = 3;

/// One archived session as the tree index keeps it.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub struct ArchivedMember {
    /// Its summary when it was archived; `meta.archived_at` is set.
    pub summary: SessionSummary,
    /// Its final result: the last assistant message of its latest turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    /// Run ids that reached a terminal status, for the delegation registry.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub terminal_runs: BTreeMap<String, SessionStatus>,
}

impl ArchivedMember {
    #[must_use]
    pub fn session_id(&self) -> SessionId {
        self.summary.meta.session_id
    }
}

/// `<head>.archive.json`: what the store answers for an archive's sessions
/// without unpacking it.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub struct ArchiveIndex {
    pub version: u32,
    /// The session archived, whose subtree the archive holds.
    pub session_id: SessionId,
    pub archived_at: Timestamp,
    /// Every session the archive holds, the head first, nested archives'
    /// sessions included.
    pub members: Vec<ArchivedMember>,
    /// The heads of the archives packed inside this one: their sessions stay
    /// archived when this one is unarchived.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nested: Vec<SessionId>,
    /// The blobs the members own in the tree's shared store (a subagent's
    /// archive only), which artifact collection keeps while they are packed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blobs: Vec<String>,
}

impl ArchiveIndex {
    /// The archived session `id`, when this archive holds it.
    #[must_use]
    pub fn member(&self, id: SessionId) -> Option<&ArchivedMember> {
        self.members.iter().find(|member| member.session_id() == id)
    }

    /// The head's own entry.
    #[must_use]
    pub fn head(&self) -> Option<&ArchivedMember> {
        self.member(self.session_id)
    }

    /// Whether `id` sits in one of the archives packed inside this one.
    fn is_nested_member(&self, id: SessionId, nested: &[ArchiveIndex]) -> bool {
        nested
            .iter()
            .any(|index| index.member(id).is_some() && index.session_id != self.session_id)
    }
}

/// What automatic archiving needs of a root's tree, read without loading it.
#[derive(Clone, Debug)]
pub struct TreeActivity {
    /// The latest activity of any session of the tree.
    pub last_activity: Timestamp,
    /// Whether any session of the tree is running or waits for something.
    pub pending: bool,
    /// The tree's sessions, the root first.
    pub members: Vec<SessionId>,
}

/// Where an archived session is: the root of its tree, and the head of the
/// outermost archive that holds it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ArchivedAt {
    pub root: SessionId,
    pub head: SessionId,
}

/// The archives of one root's `subagents/`, as last read.
#[derive(Debug, Default)]
pub(super) struct ChildArchives {
    pub(super) indexes: Vec<Arc<ArchiveIndex>>,
}

impl ChildArchives {
    fn find(&self, id: SessionId) -> Option<&Arc<ArchiveIndex>> {
        self.indexes.iter().find(|index| index.member(id).is_some())
    }
}

fn archive_name(head: SessionId) -> String {
    format!("{head}{ARCHIVE_SUFFIX}")
}

fn index_name(head: SessionId) -> String {
    format!("{head}{ARCHIVE_INDEX_SUFFIX}")
}

fn restoring_name(head: SessionId) -> String {
    format!("{head}{RESTORING_SUFFIX}")
}

fn io_at(path: &Path) -> impl FnOnce(std::io::Error) -> SessionError + '_ {
    |source| SessionError::Io {
        path: path.to_owned(),
        source,
    }
}

/// Reads an archive index, `None` when it is missing or does not read.
fn read_index(path: &Path) -> Option<ArchiveIndex> {
    let bytes = fs::read(path).ok()?;
    match serde_json::from_slice::<ArchiveIndex>(&bytes) {
        Ok(index) if index.version == ARCHIVE_INDEX_VERSION => Some(index),
        Ok(index) => {
            eprintln!(
                "archive index {} has version {}, which this build does not read",
                path.display(),
                index.version
            );
            None
        }
        Err(error) => {
            eprintln!("archive index {} does not read: {error}", path.display());
            None
        }
    }
}

fn write_index(path: &Path, index: &ArchiveIndex) -> Result<(), SessionError> {
    let bytes = serde_json::to_vec(index).map_err(|source| SessionError::Json {
        path: path.to_owned(),
        source,
    })?;
    replace_cache_file(path, &bytes, CacheSync::Durable)
}

/// Creates a private file for writing, replacing nothing.
fn create_private(path: &Path) -> std::io::Result<fs::File> {
    #[cfg(windows)]
    {
        cookie_agent_models::secure_store::create_windows_private_file(path)?;
        fs::OpenOptions::new().write(true).open(path)
    }
    #[cfg(not(windows))]
    {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        options.open(path)
    }
}

/// Appends `dir`'s contents under `name`, leaving out the tree's lock.
fn append_dir<W: std::io::Write>(
    builder: &mut tar::Builder<W>,
    name: &Path,
    dir: &Path,
) -> std::io::Result<()> {
    builder.append_dir(name, dir)?;
    let mut entries = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let file_name = entry.file_name();
        if file_name == OWNER_LOCK_FILE {
            continue;
        }
        let path = entry.path();
        let kind = entry.file_type()?;
        let entry_name = name.join(&file_name);
        if kind.is_dir() {
            append_dir(builder, &entry_name, &path)?;
        } else if kind.is_file() {
            let mut file = fs::File::open(&path)?;
            builder.append_file(&entry_name, &mut file)?;
        }
        // Symbolic links and other entries are never written by the store.
    }
    Ok(())
}

/// What one archive packs: names in the archive and where they are now.
struct Packing {
    /// Folders, packed with their contents.
    dirs: Vec<(PathBuf, PathBuf)>,
    /// Single files (nested archives and their indexes).
    files: Vec<(PathBuf, PathBuf)>,
}

/// Writes `packing` to `temporary` as a zstd-compressed tar, synced.
fn pack(temporary: &Path, packing: &Packing) -> std::io::Result<u64> {
    let file = create_private(temporary)?;
    let encoder = zstd::Encoder::new(BufWriter::with_capacity(1 << 20, file), ZSTD_LEVEL)?;
    let mut builder = tar::Builder::new(encoder);
    builder.mode(tar::HeaderMode::Complete);
    for (name, dir) in &packing.dirs {
        append_dir(&mut builder, name, dir)?;
    }
    for (name, path) in &packing.files {
        let mut file = fs::File::open(path)?;
        builder.append_file(name, &mut file)?;
    }
    let encoder = builder.into_inner()?;
    let mut writer = encoder.finish()?;
    writer.flush()?;
    let file = writer.into_inner().map_err(|error| error.into_error())?;
    file.sync_all()?;
    Ok(file.metadata()?.len())
}

/// Unpacks `archive` into the new folder `into`.
fn unpack(archive: &Path, into: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    create_unix_session_directory_all(into).map_err(std::io::Error::other)?;
    #[cfg(windows)]
    create_windows_session_directory(into).map_err(std::io::Error::other)?;
    let file = fs::File::open(archive)?;
    let decoder = zstd::Decoder::with_buffer(BufReader::with_capacity(1 << 20, file))?;
    let mut tar = tar::Archive::new(decoder);
    tar.set_preserve_permissions(true);
    tar.set_overwrite(false);
    tar.unpack(into)
}

/// Removes a folder or file, reporting what fails.
fn remove_path(path: &Path) {
    let removed = if path.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    match removed {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => eprintln!("{} could not be removed: {error}", path.display()),
    }
}

/// The names `<head><suffix>` in `dir`, by head.
fn heads_with_suffix(dir: &Path, suffix: &str) -> Vec<SessionId> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut heads = entries
        .flatten()
        .filter_map(|entry| {
            entry
                .file_name()
                .to_str()?
                .strip_suffix(suffix)?
                .parse::<SessionId>()
                .ok()
        })
        .collect::<Vec<_>>();
    heads.sort_unstable();
    heads
}

/// The entries one archive's unpacking puts back in `dir`: each member's
/// folder that is not inside a nested archive, and each nested archive with
/// its index. For a root's archive, `dir` is its month folder and the one
/// entry is the root's folder.
fn restored_entries(index: &ArchiveIndex, nested: &[ArchiveIndex]) -> Vec<String> {
    let mut entries = index
        .members
        .iter()
        .map(ArchivedMember::session_id)
        .filter(|id| !index.is_nested_member(*id, nested))
        .map(|id| id.to_string())
        .collect::<Vec<_>>();
    for head in &index.nested {
        entries.push(archive_name(*head));
        entries.push(index_name(*head));
    }
    entries
}

/// The nested archives' indexes an index names, read from where they sit.
fn nested_indexes(dir: &Path, index: &ArchiveIndex) -> Vec<ArchiveIndex> {
    index
        .nested
        .iter()
        .filter_map(|head| read_index(&dir.join(index_name(*head))))
        .collect()
}

/// Finishes what a crash left of a packing or an unpacking in `dir` (a
/// month folder or a root's `subagents/`): a committed archive's folders
/// are removed, a committed unpacking is completed, and temporaries and
/// orphaned indexes go. Returns whether anything was changed.
pub(super) fn recover_dir(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    let names = entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
        .collect::<Vec<_>>();
    if !names.iter().any(|name| {
        name.ends_with(ARCHIVE_INDEX_SUFFIX)
            || name.ends_with(RESTORING_SUFFIX)
            || name.starts_with(PACKING_PREFIX)
            || name.starts_with(UNPACKING_PREFIX)
    }) {
        return false;
    }
    let mut changed = false;
    // A packing that did not reach its commit point.
    for name in names
        .iter()
        .filter(|name| name.starts_with(PACKING_PREFIX) || name.starts_with(UNPACKING_PREFIX))
    {
        remove_path(&dir.join(name));
        changed = true;
    }
    // An unpacking that committed: put back what is not back yet.
    for head in heads_with_suffix(dir, RESTORING_SUFFIX) {
        let restoring = dir.join(restoring_name(head));
        let index_path = dir.join(index_name(head));
        let temporary = dir.join(format!("{UNPACKING_PREFIX}{head}-{}", Uuid::now_v7()));
        let finished = read_index(&index_path).is_some_and(|index| {
            let nested = Vec::new();
            let wanted = restored_entries(&index, &nested);
            if wanted.iter().all(|name| dir.join(name).exists()) {
                return true;
            }
            if let Err(error) = unpack(&restoring, &temporary) {
                eprintln!(
                    "archive {} could not be unpacked again: {error}",
                    restoring.display()
                );
                return false;
            }
            for name in wanted {
                let target = dir.join(&name);
                if !target.exists() {
                    let _ = fs::rename(temporary.join(&name), &target);
                }
            }
            // A root's children are inside its folder. Never discard the
            // archive if moving that folder into place failed.
            dir.join(head.to_string()).is_dir() && fsync_directory(dir).is_ok()
        });
        remove_path(&temporary);
        if finished {
            remove_path(&index_path);
            remove_path(&restoring);
        }
        changed = true;
    }
    // An archive that committed: its folders go. An index without its
    // archive belongs to a packing that never committed.
    for head in heads_with_suffix(dir, ARCHIVE_INDEX_SUFFIX) {
        let index_path = dir.join(index_name(head));
        if !dir.join(archive_name(head)).is_file() {
            if dir.join(restoring_name(head)).is_file() {
                continue; // A failed restore still needs its index on retry.
            }
            remove_path(&index_path);
            changed = true;
            continue;
        }
        let Some(index) = read_index(&index_path) else {
            continue;
        };
        let nested = nested_indexes(dir, &index);
        for member in &index.members {
            let id = member.session_id();
            if index.is_nested_member(id, &nested) {
                continue;
            }
            let folder = dir.join(id.to_string());
            if folder.is_dir() {
                remove_path(&folder);
                changed = true;
            }
        }
        // Nested archives are inside this one; copies left beside it go.
        for nested in &index.nested {
            for name in [archive_name(*nested), index_name(*nested)] {
                let path = dir.join(name);
                if path.exists() {
                    remove_path(&path);
                    changed = true;
                }
            }
        }
    }
    if changed {
        let _ = fsync_directory(dir);
    }
    changed
}

impl SessionStore {
    /// The archives of `root`'s subagents, read once and kept.
    pub(super) fn child_archives(&self, root: SessionId) -> Arc<ChildArchives> {
        let cached = || {
            self.archives
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(&root)
                .map(Arc::clone)
        };
        if let Some(archives) = cached() {
            return archives;
        }
        // One read per root: subscribers to many of its subagents at once
        // would otherwise each parse every index of the tree.
        let gate = super::keyed_gate(&self.archive_reads, root);
        let archives = {
            let _reading = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            cached().unwrap_or_else(|| self.read_child_archives(root))
        };
        drop(gate);
        super::release_gate(&self.archive_reads, root);
        archives
    }

    fn read_child_archives(&self, root: SessionId) -> Arc<ChildArchives> {
        let dir = self.subagents_dir(root);
        recover_dir(&dir);
        let indexes = heads_with_suffix(&dir, ARCHIVE_INDEX_SUFFIX)
            .into_iter()
            .filter(|head| dir.join(archive_name(*head)).is_file())
            .filter_map(|head| read_index(&dir.join(index_name(head))))
            .filter(|index| index.head().is_some())
            .map(Arc::new)
            .collect::<Vec<_>>();
        let archives = Arc::new(ChildArchives { indexes });
        #[cfg(any(test, feature = "test-support"))]
        self.archive_index_reads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.archives
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(root, Arc::clone(&archives));
        archives
    }

    fn forget_child_archives(&self, root: SessionId) {
        self.archives
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&root);
    }

    /// The archived sessions of `root`'s tree, from the tree index: every
    /// archived subagent's summary, nested ones included.
    #[must_use]
    pub fn archived_members(&self, root: SessionId) -> Vec<ArchivedMember> {
        self.child_archives(root)
            .indexes
            .iter()
            .flat_map(|index| index.members.iter().cloned())
            .collect()
    }

    /// Collection holds the tree lock. Unlike the display cache, its inventory
    /// must be fresh and complete, including archives mid-restore. Look for
    /// the archive itself too: a missing index is not proof of no owners.
    pub(super) fn archived_blobs(&self, root: SessionId) -> Result<HashSet<String>, SessionError> {
        let dir = self.subagents_dir(root);
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(HashSet::new()),
            Err(error) => return Err(io_at(&dir)(error)),
        };
        let mut heads = HashSet::new();
        let mut blobs = HashSet::new();
        for entry in entries {
            let entry = entry.map_err(io_at(&dir))?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Some(head) = [ARCHIVE_SUFFIX, RESTORING_SUFFIX, ARCHIVE_INDEX_SUFFIX]
                .iter()
                .find_map(|suffix| name.strip_suffix(suffix))
            else {
                continue;
            };
            let head = head.parse::<SessionId>().map_err(|_| {
                io_at(&entry.path())(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "invalid archive name",
                ))
            })?;
            if !heads.insert(head) {
                continue;
            }
            let path = dir.join(index_name(head));
            let metadata = fs::symlink_metadata(&path).map_err(io_at(&path))?;
            let index = metadata
                .is_file()
                .then(|| read_index(&path))
                .flatten()
                .filter(|index| index.session_id == head && index.head().is_some())
                .ok_or_else(|| {
                    io_at(&path)(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "unreadable or mismatched archive index",
                    ))
                })?;
            blobs.extend(index.blobs);
        }
        Ok(blobs)
    }

    pub(super) fn recover_root_restore(
        &self,
        root: SessionId,
        dir: &Path,
    ) -> Result<(), SessionError> {
        let restoring = dir.with_file_name(restoring_name(root));
        if !restoring.is_file() {
            return Ok(());
        }
        // Wait out a live unarchive between its two renames. Even a shared
        // mutation guard excludes it and cannot be upgraded.
        let _mutation = (!self.mutation_held()).then(|| self.lock_mutation());
        if !restoring.is_file() {
            return Ok(());
        }
        let index = read_index(&self.root_archive_index_path(root));
        recover_dir(dir.parent().expect("root has a month directory"));
        if dir.is_dir() {
            if let Some(index) = index {
                self.note_root_archive(&index, false);
            }
            self.journal_root(&self.read_meta(root, dir)?);
        }
        Ok(())
    }

    fn root_archive_path(&self, root: SessionId) -> PathBuf {
        let dir = self.root_path(root);
        dir.with_file_name(archive_name(root))
    }

    fn root_archive_index_path(&self, root: SessionId) -> PathBuf {
        let dir = self.root_path(root);
        dir.with_file_name(index_name(root))
    }

    /// The archive index of the archived root `id`, read from disk.
    #[must_use]
    pub fn root_archive(&self, id: SessionId) -> Option<ArchiveIndex> {
        if !self.root_archive_path(id).is_file() {
            return None;
        }
        read_index(&self.root_archive_index_path(id))
    }

    /// Whether `id` is an archived root.
    #[must_use]
    pub fn is_archived_root(&self, id: SessionId) -> bool {
        self.root_archive_path(id).is_file()
    }

    /// Where the archived session `id` is, `None` when it is not archived (or
    /// not found). Roots are a file check; a subagent is looked up in the
    /// tree indexes this store has read, then as the head of an archive in
    /// any root's `subagents/`.
    #[must_use]
    pub fn archived_location(&self, id: SessionId) -> Option<ArchivedAt> {
        if self.is_archived_root(id) {
            return Some(ArchivedAt { root: id, head: id });
        }
        let known = self
            .archives
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .find_map(|(root, archives)| {
                archives.find(id).map(|index| ArchivedAt {
                    root: *root,
                    head: index.session_id,
                })
            });
        if known.is_some() {
            return known;
        }
        if let Some(SessionLocation::Child { root }) = self.cached_location(id) {
            if self.is_archived_root(root) {
                // Archived with its root: the root's archive holds it.
                return self
                    .root_archive(root)
                    .is_some_and(|index| index.member(id).is_some())
                    .then_some(ArchivedAt { root, head: root });
            }
            return self.archived_in(root, id);
        }
        let months = layout::month_dirs(&self.sessions_dir);
        let own = Month::of_id(id);
        let (earlier, later): (Vec<Month>, Vec<Month>) = months
            .into_iter()
            .partition(|month| own.is_none_or(|own| *month <= own));
        let head_root = earlier.into_iter().rev().chain(later).find_map(|month| {
            let month_dir = self.sessions_dir.join(month.to_string());
            layout::month_root_ids(&self.sessions_dir, month)
                .into_iter()
                .find(|root| {
                    month_dir
                        .join(root.to_string())
                        .join(SUBAGENTS_DIR)
                        .join(index_name(id))
                        .is_file()
                })
        });
        if let Some(root) = head_root {
            return self.archived_in(root, id);
        }
        self.archived_root_of_member(id)
            .map(|root| ArchivedAt { root, head: root })
    }

    /// The archived root whose archive holds `id`, from every archived
    /// root's index, read once per process when first needed.
    fn archived_root_of_member(&self, id: SessionId) -> Option<SessionId> {
        let mut members = self
            .root_archive_members
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        members
            .get_or_insert_with(|| {
                let mut members = HashMap::new();
                for month in layout::month_dirs(&self.sessions_dir) {
                    let dir = self.sessions_dir.join(month.to_string());
                    for root in heads_with_suffix(&dir, ARCHIVE_INDEX_SUFFIX) {
                        if let Some(index) = read_index(&dir.join(index_name(root))) {
                            for member in &index.members {
                                members.insert(member.session_id(), root);
                            }
                        }
                    }
                }
                members
            })
            .get(&id)
            .copied()
    }

    /// Keeps the member map of archived roots current, once it was read.
    fn note_root_archive(&self, index: &ArchiveIndex, archived: bool) {
        if let Some(members) = self
            .root_archive_members
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_mut()
        {
            for member in &index.members {
                if archived {
                    members.insert(member.session_id(), index.session_id);
                } else {
                    members.remove(&member.session_id());
                }
            }
        }
    }

    /// Where `id` is archived in `root`'s tree.
    pub(super) fn archived_in(&self, root: SessionId, id: SessionId) -> Option<ArchivedAt> {
        self.child_archives(root).find(id).map(|index| ArchivedAt {
            root,
            head: index.session_id,
        })
    }

    /// The archived session `id`'s entry in its tree index.
    #[must_use]
    pub fn archived_member(&self, id: SessionId) -> Option<ArchivedMember> {
        let at = self.archived_location(id)?;
        if at.head == at.root {
            return self.root_archive(at.root)?.member(id).cloned();
        }
        self.child_archives(at.root).find(id)?.member(id).cloned()
    }

    /// The tree of the root `root` as its `metadata` files, its subagent
    /// index and its archives tell it, reading no log. `None` when the root
    /// is gone or archived.
    #[must_use]
    pub fn tree_activity(&self, root: SessionId) -> Option<TreeActivity> {
        let meta = self.root_meta(root)?;
        let busy = |meta: &SessionMeta| {
            meta.status == SessionStatus::Running
                || !meta.waiting_on.is_empty()
                || !meta.needs_you.is_empty()
                || !meta.queue.is_empty()
                || meta.held.is_some()
        };
        let mut activity = TreeActivity {
            last_activity: meta.last_activity,
            pending: busy(&meta),
            members: vec![root],
        };
        let indexed = self
            .read_subagent_index(root)
            .map(|index| {
                index
                    .children
                    .into_iter()
                    .map(|child| (child.summary.meta.session_id, child.summary.meta))
                    .collect::<HashMap<_, _>>()
            })
            .unwrap_or_default();
        let dir = self.subagents_dir(root);
        for id in self.child_dir_ids(root) {
            let meta = match indexed.get(&id) {
                Some(meta) => meta.clone(),
                None => match self.read_meta(id, &dir.join(id.to_string())) {
                    Ok(meta) => meta,
                    Err(_) => continue,
                },
            };
            activity.last_activity = activity.last_activity.max(meta.last_activity);
            activity.pending |= busy(&meta);
            activity.members.push(id);
        }
        for member in self.archived_members(root) {
            activity.last_activity = activity
                .last_activity
                .max(member.summary.meta.last_activity);
        }
        Some(activity)
    }

    /// The tree below the archived session `id`, from its archive's index.
    pub(super) fn archived_tree(
        &self,
        id: SessionId,
        at: ArchivedAt,
    ) -> Result<SessionTree, SessionError> {
        let index = if at.root == at.head && at.root == id {
            Arc::new(self.root_archive(id).ok_or(SessionError::Missing(id))?)
        } else {
            Arc::clone(
                self.child_archives(at.root)
                    .find(id)
                    .ok_or(SessionError::Missing(id))?,
            )
        };
        let mut children = HashMap::<SessionId, Vec<SessionId>>::new();
        let mut metadata = HashMap::new();
        for member in &index.members {
            let meta = &member.summary.meta;
            if let SessionOrigin::Delegated {
                parent_session_id, ..
            } = meta.origin
            {
                children
                    .entry(parent_session_id)
                    .or_default()
                    .push(meta.session_id);
            }
            metadata.insert(meta.session_id, meta.clone());
        }
        fn build(
            id: SessionId,
            metadata: &mut HashMap<SessionId, SessionMeta>,
            children: &HashMap<SessionId, Vec<SessionId>>,
        ) -> Option<SessionTree> {
            let session = metadata.remove(&id)?;
            let mut subtrees = Vec::new();
            let mut below = children.get(&id).cloned().unwrap_or_default();
            below.sort_unstable();
            for child in below {
                subtrees.extend(build(child, metadata, children));
            }
            Some(SessionTree {
                session,
                children: subtrees,
            })
        }
        build(id, &mut metadata, &children).ok_or(SessionError::Missing(id))
    }

    /// Bytes an archived session takes: its archive and index for the head
    /// of an archive, nothing for the sessions inside it.
    pub(super) fn archived_storage_bytes(&self, id: SessionId) -> Option<u64> {
        let at = self.archived_location(id)?;
        if at.head != id {
            return Some(0);
        }
        let dir = if at.root == id {
            self.root_path(id)
                .parent()
                .map_or_else(|| self.sessions_dir.clone(), Path::to_owned)
        } else {
            self.subagents_dir(at.root)
        };
        let size = |name: String| fs::metadata(dir.join(name)).map_or(0, |meta| meta.len());
        Some(size(archive_name(id)).saturating_add(size(index_name(id))))
    }

    /// Takes the tree lock of `root` unless this process holds the tree.
    /// Returns the lock taken, if any.
    fn hold_tree_for_archive(
        &self,
        root: SessionId,
    ) -> Result<Option<crate::ownership::HeldLock>, SessionError> {
        let root_dir = self.tree_root_dir(root);
        let state = self
            .ownership
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .trees
            .get(&root)
            .map(|tree| match tree {
                TreeOwnership::PendingPublish { .. } | TreeOwnership::Owned { .. } => Some(true),
                TreeOwnership::Adopting { .. } => None,
                TreeOwnership::Foreign => Some(false),
            });
        match state {
            Some(Some(true)) => Ok(None),
            Some(None) => Err(SessionError::TreeBusy(root)),
            Some(Some(false)) | None => {
                if !root_dir.is_dir() {
                    return Err(SessionError::Missing(root));
                }
                match try_acquire(&root_dir) {
                    Ok(SessionOwnership::Owned(lock)) => Ok(Some(lock)),
                    Ok(SessionOwnership::Foreign) => {
                        self.mark_tree_foreign(root);
                        Err(SessionError::SessionLocked(root))
                    }
                    Err(source) => Err(SessionError::Io {
                        path: root_dir,
                        source,
                    }),
                }
            }
        }
    }

    /// Fails with [`SessionError::TreeBusy`] while any of `members` is in
    /// memory: the engine pages a subtree out before archiving it.
    fn ensure_not_resident(&self, members: &[SessionId]) -> Result<(), SessionError> {
        let residency = self
            .residency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match members
            .iter()
            .find(|id| residency.resident.contains_key(*id))
        {
            Some(id) => Err(SessionError::TreeBusy(*id)),
            None => Ok(()),
        }
    }

    /// Archives the root `root` with its whole tree. `members` are the
    /// tree's sessions with their final results, the root first; none may
    /// be in memory. The archive holds the root's folder as it is, with
    /// every subagent, blob and nested archive in it. Returns the root's
    /// entry as the session list now shows it.
    pub fn archive_root(
        &self,
        root: SessionId,
        mut members: Vec<ArchivedMember>,
    ) -> Result<SessionMeta, SessionError> {
        let mutation = self.lock_mutation();
        self.ensure_open()?;
        if members.first().map(ArchivedMember::session_id) != Some(root) {
            return Err(SessionError::Missing(root));
        }
        let ids = members
            .iter()
            .map(ArchivedMember::session_id)
            .collect::<Vec<_>>();
        self.ensure_not_resident(&ids)?;
        let taken_lock = self.hold_tree_for_archive(root)?;
        let root_dir = self.tree_root_dir(root);
        let month_dir = root_dir
            .parent()
            .map_or_else(|| self.sessions_dir.clone(), Path::to_owned);
        // The subagents already archived in the tree stay in its index.
        let mut nested_members = self.archived_members(root);
        let nested_ids = nested_members
            .iter()
            .map(ArchivedMember::session_id)
            .collect::<HashSet<_>>();
        members.retain(|member| !nested_ids.contains(&member.session_id()));
        members.append(&mut nested_members);
        let archived_at = Timestamp::now();
        for member in &mut members {
            member.summary.meta.archived_at.get_or_insert(archived_at);
        }
        let index = ArchiveIndex {
            version: ARCHIVE_INDEX_VERSION,
            session_id: root,
            archived_at,
            members,
            nested: Vec::new(),
            blobs: Vec::new(),
        };
        let temporary = month_dir.join(format!("{PACKING_PREFIX}{root}-{}", Uuid::now_v7()));
        let packing = Packing {
            dirs: vec![(PathBuf::from(root.to_string()), root_dir.clone())],
            files: Vec::new(),
        };
        if let Err(source) = pack(&temporary, &packing) {
            remove_path(&temporary);
            return Err(SessionError::Io {
                path: root_dir,
                source,
            });
        }
        let index_path = month_dir.join(index_name(root));
        if let Err(error) = write_index(&index_path, &index) {
            remove_path(&temporary);
            return Err(error);
        }
        let archive = month_dir.join(archive_name(root));
        if let Err(source) = fs::rename(&temporary, &archive) {
            remove_path(&temporary);
            remove_path(&index_path);
            return Err(SessionError::Io {
                path: archive,
                source,
            });
        }
        fsync_directory(&month_dir)?;
        // Committed: the tree is archived from here on.
        self.note_root_archive(&index, true);
        let meta = index
            .head()
            .map(|head| head.summary.meta.clone())
            .ok_or(SessionError::Missing(root))?;
        self.journal_root(&meta);
        let all = index
            .members
            .iter()
            .map(ArchivedMember::session_id)
            .collect::<Vec<_>>();
        self.artifact_cleanup
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .forget(root);
        self.read_only_logs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .0
            .retain(|entry| !all.contains(&entry.id));
        self.forget_tree(root, &all);
        self.forget_child_archives(root);
        drop(taken_lock);
        #[cfg(windows)]
        let _ = fs::remove_file(crate::ownership::owner_lock_path(&root_dir));
        let tombstone = self.sessions_dir.join(format!(
            "{}{root}-{}",
            super::delete::TOMBSTONE_PREFIX,
            Uuid::now_v7()
        ));
        let moved = super::delete::rename_directory(&root_dir, &tombstone);
        drop(mutation);
        match moved {
            Ok(()) => super::delete::remove_tombstone(&tombstone),
            Err(error) => eprintln!(
                "session tree {root} archived, but its folder stays until the next look: {error}"
            ),
        }
        for member in &index.members {
            self.notify_index_change(
                cookie_agent_protocol::SessionsChangedNotification::Upserted {
                    session: Box::new(self.for_clients(member.summary.meta.clone())),
                },
            );
        }
        Ok(meta)
    }

    /// Archives the subagent `head` of `root`'s tree with everything it
    /// delegated. `members` are the subtree's sessions not yet archived, with
    /// their final results, the head first; none may be in memory. Archives
    /// already packed below the head go inside the new one. Returns the
    /// archive's index.
    pub fn archive_subagent(
        &self,
        root: SessionId,
        mut members: Vec<ArchivedMember>,
    ) -> Result<Arc<ArchiveIndex>, SessionError> {
        let head = members
            .first()
            .map(ArchivedMember::session_id)
            .ok_or(SessionError::Missing(root))?;
        let mutation = self.lock_mutation();
        self.ensure_open()?;
        let ids = members
            .iter()
            .map(ArchivedMember::session_id)
            .collect::<Vec<_>>();
        self.ensure_not_resident(&ids)?;
        let taken_lock = self.hold_tree_for_archive(root)?;
        let dir = self.subagents_dir(root);
        let id_set = ids.iter().copied().collect::<HashSet<_>>();
        // Archives already made below the head: their heads' parents are in
        // the subtree.
        let existing = self.child_archives(root);
        let nested = existing
            .indexes
            .iter()
            .filter(|index| {
                index
                    .head()
                    .is_some_and(|head| match &head.summary.meta.origin {
                        SessionOrigin::Delegated {
                            parent_session_id, ..
                        } => id_set.contains(parent_session_id),
                        SessionOrigin::Root => false,
                    })
            })
            .cloned()
            .collect::<Vec<_>>();
        let mut blobs = BTreeSet::new();
        let mut packing = Packing {
            dirs: Vec::new(),
            files: Vec::new(),
        };
        for id in &ids {
            let folder = dir.join(id.to_string());
            if !folder.is_dir() {
                drop(taken_lock);
                return Err(SessionError::Missing(*id));
            }
            let log = folder.join(EVENTS_FILE);
            if log.is_file() {
                match crate::events::artifact_owners::stamp::read_committed(&log) {
                    Ok((_, digests)) => blobs.extend(digests),
                    Err(error) => {
                        drop(taken_lock);
                        return Err(error.into());
                    }
                }
            }
            packing.dirs.push((PathBuf::from(id.to_string()), folder));
        }
        for index in &nested {
            blobs.extend(index.blobs.iter().cloned());
            for name in [archive_name(index.session_id), index_name(index.session_id)] {
                packing.files.push((PathBuf::from(&name), dir.join(&name)));
            }
        }
        let archived_at = Timestamp::now();
        for member in &mut members {
            member.summary.meta.archived_at = Some(archived_at);
        }
        for index in &nested {
            members.extend(index.members.iter().cloned());
        }
        let index = ArchiveIndex {
            version: ARCHIVE_INDEX_VERSION,
            session_id: head,
            archived_at,
            members,
            nested: nested.iter().map(|index| index.session_id).collect(),
            blobs: blobs.into_iter().collect(),
        };
        let temporary = dir.join(format!("{PACKING_PREFIX}{head}-{}", Uuid::now_v7()));
        if let Err(source) = pack(&temporary, &packing) {
            remove_path(&temporary);
            return Err(SessionError::Io { path: dir, source });
        }
        let index_path = dir.join(index_name(head));
        if let Err(error) = write_index(&index_path, &index) {
            remove_path(&temporary);
            return Err(error);
        }
        let archive = dir.join(archive_name(head));
        if let Err(source) = fs::rename(&temporary, &archive) {
            remove_path(&temporary);
            remove_path(&index_path);
            return Err(SessionError::Io {
                path: archive,
                source,
            });
        }
        fsync_directory(&dir)?;
        // Committed. The subtree leaves the tree's live state, then its
        // folders and the nested archives go.
        self.forget_archived_members(root, &ids);
        // The tree's archives as read before, less the ones now packed
        // inside this one, plus this one: reading every index again would
        // make each archive slower than the last, under the exclusive lock.
        let index = Arc::new(index);
        let mut indexes = existing
            .indexes
            .iter()
            .filter(|known| {
                !nested
                    .iter()
                    .any(|packed| packed.session_id == known.session_id)
            })
            .cloned()
            .collect::<Vec<_>>();
        let at = indexes.partition_point(|known| known.session_id < head);
        indexes.insert(at, Arc::clone(&index));
        self.archives
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(root, Arc::new(ChildArchives { indexes }));
        for id in &ids {
            remove_path(&dir.join(id.to_string()));
        }
        for nested in &nested {
            remove_path(&dir.join(archive_name(nested.session_id)));
            remove_path(&dir.join(index_name(nested.session_id)));
        }
        let _ = fsync_directory(&dir);
        let persisted = self.persist_subagent_index(root);
        drop(taken_lock);
        drop(mutation);
        persisted?;
        for member in &index.members {
            self.notify_index_change(
                cookie_agent_protocol::SessionsChangedNotification::Upserted {
                    session: Box::new(self.for_clients(member.summary.meta.clone())),
                },
            );
        }
        Ok(index)
    }

    /// Drops what the store keeps in memory for subagents an archive took.
    fn forget_archived_members(&self, root: SessionId, members: &[SessionId]) {
        let gone = members.iter().copied().collect::<HashSet<_>>();
        self.forget_reviewers(&gone);
        {
            let mut residency = self
                .residency
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for id in members {
                residency.resident.remove(id);
                residency.evicted.remove(id);
                residency.stale_meta_caches.remove(id);
                residency.unjournaled.remove(id);
            }
        }
        if let Some(state) = self
            .trees
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get_mut(&root)
        {
            for siblings in state.children.values_mut() {
                siblings.retain(|id| !gone.contains(id));
            }
            state.children.retain(|parent, _| !gone.contains(parent));
            state.terminal_runs.retain(|id, _| !gone.contains(id));
            state.stale_seeds.retain(|id| !gone.contains(id));
            state.producer_sessions.retain(|id| !gone.contains(id));
            state.parent_facts.retain(|id, _| !gone.contains(id));
        }
        self.locations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|id, _| !gone.contains(id));
        {
            let mut ownership = self
                .ownership
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            ownership.writable.retain(|id, _| !gone.contains(id));
            ownership.adopting.retain(|id, _| !gone.contains(id));
        }
        self.subscribers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|id, _| !gone.contains(id));
        self.read_only_logs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .0
            .retain(|entry| !gone.contains(&entry.id));
    }

    /// Unarchives the archive that holds `id`: the whole archive comes back,
    /// the archives nested in it staying archived. Returns the sessions
    /// brought back, the archive's head first.
    pub fn unarchive(&self, id: SessionId) -> Result<Vec<SessionId>, SessionError> {
        let at = self
            .archived_location(id)
            .ok_or(SessionError::Missing(id))?;
        if at.root == at.head {
            self.unarchive_root(at.root)
        } else {
            self.unarchive_subagent(at.root, at.head)
        }
    }

    fn unarchive_root(&self, root: SessionId) -> Result<Vec<SessionId>, SessionError> {
        let mutation = self.lock_mutation();
        self.ensure_open()?;
        let root_dir = self.root_path(root);
        let month_dir = root_dir
            .parent()
            .map_or_else(|| self.sessions_dir.clone(), Path::to_owned);
        let index_path = month_dir.join(index_name(root));
        let index = read_index(&index_path).ok_or_else(|| SessionError::Io {
            path: index_path.clone(),
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "the archive's index is missing or does not read",
            ),
        })?;
        if root_dir.exists() {
            return Err(SessionError::SessionLocked(root));
        }
        let archive = month_dir.join(archive_name(root));
        let temporary = month_dir.join(format!("{UNPACKING_PREFIX}{root}-{}", Uuid::now_v7()));
        let restored = temporary.join(root.to_string());
        let checked = unpack(&archive, &temporary).and_then(|()| {
            check_session_folder(&restored)?;
            Ok(())
        });
        if let Err(source) = checked {
            remove_path(&temporary);
            return Err(SessionError::Io {
                path: archive,
                source,
            });
        }
        let restoring = month_dir.join(restoring_name(root));
        fs::rename(&archive, &restoring).map_err(io_at(&archive))?;
        fsync_directory(&month_dir)?;
        // Committed: from here a crash is finished by `recover_dir`.
        self.note_root_archive(&index, false);
        fs::rename(&restored, &root_dir).map_err(io_at(&root_dir))?;
        fsync_directory(&month_dir)?;
        remove_path(&index_path);
        remove_path(&restoring);
        remove_path(&temporary);
        let _ = fsync_directory(&month_dir);
        let meta = self.read_meta(root, &root_dir)?;
        self.record_location(root, SessionLocation::Root);
        self.journal_root(&meta);
        drop(mutation);
        self.notify_index_change(
            cookie_agent_protocol::SessionsChangedNotification::Upserted {
                session: Box::new(self.for_clients(meta)),
            },
        );
        // The subagents archived before the root stay archived inside it.
        Ok(index
            .members
            .iter()
            .filter(|member| member.summary.meta.archived_at == Some(index.archived_at))
            .map(ArchivedMember::session_id)
            .collect())
    }

    fn unarchive_subagent(
        &self,
        root: SessionId,
        head: SessionId,
    ) -> Result<Vec<SessionId>, SessionError> {
        let mutation = self.lock_mutation();
        self.ensure_open()?;
        let taken_lock = self.hold_tree_for_archive(root)?;
        let dir = self.subagents_dir(root);
        let index_path = dir.join(index_name(head));
        let index = read_index(&index_path).ok_or_else(|| SessionError::Io {
            path: index_path.clone(),
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "the archive's index is missing or does not read",
            ),
        })?;
        let archive = dir.join(archive_name(head));
        let temporary = dir.join(format!("{UNPACKING_PREFIX}{head}-{}", Uuid::now_v7()));
        let checked = unpack(&archive, &temporary).and_then(|()| {
            let nested = nested_indexes(&temporary, &index);
            let entries = restored_entries(&index, &nested);
            for name in &entries {
                let path = temporary.join(name);
                if name.parse::<SessionId>().is_ok() {
                    check_session_folder(&path)?;
                } else if !path.is_file() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("the archive holds no {name}"),
                    ));
                }
                if dir.join(name).exists() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::AlreadyExists,
                        format!("{name} is already back in the tree"),
                    ));
                }
            }
            Ok((entries, nested))
        });
        let (entries, nested) = match checked {
            Ok(checked) => checked,
            Err(source) => {
                remove_path(&temporary);
                return Err(SessionError::Io {
                    path: archive,
                    source,
                });
            }
        };
        let restoring = dir.join(restoring_name(head));
        fs::rename(&archive, &restoring).map_err(io_at(&archive))?;
        fsync_directory(&dir)?;
        // Committed: from here a crash is finished by `recover_dir`.
        for name in &entries {
            let target = dir.join(name);
            fs::rename(temporary.join(name), &target).map_err(io_at(&target))?;
        }
        fsync_directory(&dir)?;
        remove_path(&index_path);
        remove_path(&restoring);
        remove_path(&temporary);
        let _ = fsync_directory(&dir);
        self.forget_child_archives(root);
        self.child_archives(root);
        let restored = index
            .members
            .iter()
            .map(ArchivedMember::session_id)
            .filter(|id| !index.is_nested_member(*id, &nested))
            .collect::<Vec<_>>();
        // The tree adopts the folders back as it would ones a crash left
        // unindexed: their own `metadata` is the authority.
        for id in &restored {
            self.record_location(*id, SessionLocation::Child { root });
        }
        self.mark_index_repair_pending(root);
        drop(taken_lock);
        drop(mutation);
        self.discover_filed_children(root)?;
        for id in &restored {
            if let Some(summary) = self.cached_summary(*id) {
                self.notify_index_change(
                    cookie_agent_protocol::SessionsChangedNotification::Upserted {
                        session: Box::new(self.for_clients(summary.meta)),
                    },
                );
            }
        }
        Ok(restored)
    }

    /// Removes an archived root's archive and index, for `session.delete`.
    /// Returns the members of the same archive whose sequence was checked.
    pub fn delete_archived_root(
        &self,
        root: SessionId,
        expected_last_seq: u64,
    ) -> Result<Vec<SessionId>, SessionError> {
        let mutation = self.lock_mutation();
        self.ensure_open()?;
        let archive = self.root_archive_path(root);
        let dir = archive.parent().expect("root archive has a month");
        let index = self.root_archive(root).ok_or(SessionError::Missing(root))?;
        let head = index.member(root).ok_or(SessionError::Missing(root))?;
        let current_last_seq = head.summary.meta.last_event_seq;
        if current_last_seq != expected_last_seq {
            return Err(SessionError::StaleDelete {
                session_id: root,
                current_last_seq,
            });
        }
        fs::remove_file(&archive).map_err(io_at(&archive))?;
        self.note_root_archive(&index, false);
        remove_path(&self.root_archive_index_path(root));
        let _ = fsync_directory(dir);
        self.journal_deleted(root);
        drop(mutation);
        self.notify_index_change(
            cookie_agent_protocol::SessionsChangedNotification::Removed { session_id: root },
        );
        Ok(index
            .members
            .iter()
            .map(ArchivedMember::session_id)
            .collect())
    }
}

/// Checks that an unpacked folder is a session's: its log and `metadata`.
fn check_session_folder(folder: &Path) -> std::io::Result<()> {
    for file in [EVENTS_FILE, SESSION_META_FILE] {
        let path = folder.join(file);
        if !path.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("the archive holds no {}", path.display()),
            ));
        }
    }
    Ok(())
}

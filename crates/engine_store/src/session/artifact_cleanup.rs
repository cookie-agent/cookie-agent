//! The tree-local queue of blobs that may be collectable. A marker is made
//! durable before its blob is published; neither its presence nor absence is
//! evidence of reachability. The committed owner journals are the authority.

use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    fs::{self, ReadDir},
    io,
    path::{Path, PathBuf},
};

use super::{Month, MutationGuard, SessionError, SessionId, SessionStore, TreeOwnership};
use crate::{
    events::{EventLogError, artifact_owners, blobs::BLOBS_DIR, fsync_directory},
    ownership::{HeldLock, SessionOwnership, owner_lock_path, try_acquire},
};

pub(super) const CANDIDATES_DIR: &str = "artifact-candidates";
const THUMBNAILS_DIR: &str = "thumbnails";
// Keep in sync with the engine's `assets::thumbnail::Format::ALL`.
const THUMBNAIL_EXTENSIONS: [&str; 2] = ["png", "jpg"];
// Keep in sync with the engine's `ArtifactStore::model_image` and `model_image::MAX_EDGE`.
const MODEL_IMAGES_DIR: &str = "model-images";
const MODEL_IMAGE_SUFFIXES: [&str; 3] = ["2000.png", "2000.jpg", "2000.none"];
const CACHED_TREE_LIMIT: usize = 24;
const OPEN_QUEUE_LIMIT: usize = 64;

#[cfg(test)]
mod tests;

fn valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn at(path: &Path) -> impl FnOnce(io::Error) -> SessionError + '_ {
    |source| SessionError::Io {
        path: path.to_owned(),
        source,
    }
}

/// `false` only for absence, not a symlink or the wrong type of entry.
fn directory(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => Err(invalid("expected a real directory")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn marker(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() == 0 => Ok(true),
        Ok(_) => Err(invalid(
            "expected an empty regular artifact candidate marker",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn sync_directory(path: &Path) -> io::Result<()> {
    fsync_directory(path).map_err(|error| match error {
        EventLogError::Io { source, .. } => source,
        other => io::Error::other(other),
    })
}

fn private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    let result = {
        use std::os::unix::fs::DirBuilderExt as _;
        fs::DirBuilder::new().mode(0o700).create(path)
    };
    #[cfg(windows)]
    let result = cookie_agent_models::secure_store::SecureDirectory::open(path)
        .map(drop)
        .map_err(io::Error::other);
    match result {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && directory(path)? => Ok(()),
        other => other,
    }
}

pub(crate) fn queue_candidate(tree_dir: &Path, digest: &str) -> io::Result<()> {
    queue_candidates(tree_dir, [digest])
}

/// Enqueues a batch under its publisher's ownership/placement coordination.
/// No queue file is rewritten, and the whole batch shares a directory sync.
/// `tree_dir` already exists (for a staged publication it can be temporary).
pub(crate) fn queue_candidates(
    tree_dir: &Path,
    digests: impl IntoIterator<Item = impl AsRef<str>>,
) -> io::Result<()> {
    let mut digests = digests.into_iter().peekable();
    if digests.peek().is_none() {
        return Ok(());
    }
    if !directory(tree_dir)? {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "missing artifact tree",
        ));
    }
    let queue = tree_dir.join(CANDIDATES_DIR);
    if !directory(&queue)? {
        private_dir(&queue)?;
    }
    for digest in digests {
        let digest = digest.as_ref();
        if !valid_digest(digest) {
            return Err(invalid("invalid artifact digest"));
        }
        let path = queue.join(digest);
        #[cfg(unix)]
        let result = {
            use std::os::unix::fs::OpenOptionsExt as _;
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
        };
        #[cfg(windows)]
        let result = cookie_agent_models::secure_store::create_windows_private_file(&path);
        match result {
            Ok(file) => {
                // On Unix the record is the name and the batch directory
                // sync below suffices. Windows may not flush directory
                // handles; match SecureDirectory's durable file barrier.
                #[cfg(windows)]
                file.sync_all()?;
                drop(file);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists && marker(&path)? => {
                #[cfg(windows)]
                fs::OpenOptions::new().write(true).open(&path)?.sync_all()?;
            }
            Err(error) => return Err(error),
        }
    }
    // Sync even after an idempotent retry: existence doesn't establish that
    // another writer's earlier attempt made the queue name durable.
    sync_directory(&queue)?;
    sync_directory(tree_dir)
}

/// Directory cursors (not file contents) let a page bound *work*, even in a
/// store with many unrelated roots or a queue full of retained markers.
#[derive(Debug, Default)]
pub(super) struct ArtifactCleanup {
    discovery: Discovery,
    pages: HashMap<SessionId, (PathBuf, ReadDir)>,
    owners: VecDeque<(SessionId, Reachability)>,
}

#[derive(Debug, Default)]
struct Discovery {
    months: Option<ReadDir>,
    roots: Option<(Month, ReadDir)>,
}

impl ArtifactCleanup {
    pub(super) fn forget(&mut self, root: SessionId) {
        self.pages.remove(&root);
        self.owners.retain(|(id, _)| *id != root);
    }

    fn take_reachability(&mut self, root: SessionId) -> Reachability {
        self.owners
            .iter()
            .position(|(id, _)| *id == root)
            .and_then(|index| self.owners.remove(index))
            .map_or_else(Reachability::default, |(_, graph)| graph)
    }

    fn cache_reachability(&mut self, root: SessionId, graph: Reachability) {
        self.owners.retain(|(id, _)| *id != root);
        self.owners.push_back((root, graph));
        if self.owners.len() > CACHED_TREE_LIMIT {
            self.owners.pop_front();
        }
    }
}

impl SessionStore {
    /// Durably queues a digest before its bytes can be published. A producer
    /// must own a published tree, since a daemon cannot see other processes'
    /// temporary holds. The engine coordinates those holds and publication
    /// with the janitor; this method doesn't itself take a temporary hold.
    pub fn queue_artifact_candidate(
        &self,
        root: SessionId,
        digest: &str,
    ) -> Result<(), SessionError> {
        let root_dir = self.tree_root_dir(root);
        if !valid_digest(digest) {
            return Err(at(&root_dir)(invalid("invalid artifact digest")));
        }
        let _mutation = (!self.mutation_held()).then(|| {
            self.mutation
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        });
        self.ensure_open()?;
        match self
            .ownership
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .trees
            .get(&root)
        {
            Some(TreeOwnership::Owned { .. }) => {}
            Some(TreeOwnership::PendingPublish { .. } | TreeOwnership::Adopting { .. }) => {
                return Err(SessionError::TreeBusy(root));
            }
            _ => return Err(SessionError::SessionLocked(root)),
        }
        let month_dir = root_dir.parent().expect("root has a month directory");
        if !directory(month_dir).map_err(at(month_dir))? {
            return Err(SessionError::Missing(root));
        }
        queue_candidate(&root_dir, digest).map_err(at(&root_dir.join(CANDIDATES_DIR)))
    }

    /// Takes one bounded page of candidate-root discovery. `limit` counts
    /// directory entries inspected, so an empty page may still have more
    /// work behind it. Repeated calls cycle through the tree placement on
    /// disk; there is no log open, tree adoption, or full restart scan.
    pub fn discover_artifact_candidate_roots(
        &self,
        limit: usize,
    ) -> Result<Vec<SessionId>, SessionError> {
        let mut state = self
            .artifact_cleanup
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        self.ensure_open()?;
        state.discovery.page(self, limit)
    }

    /// Checks one digest against committed persistent owners in this tree.
    /// Unknown ownership returns an error, never `false`. This is a snapshot,
    /// not permission to unlink once the store guards have been released.
    pub fn artifact_is_reachable(
        &self,
        root: SessionId,
        digest: &str,
    ) -> Result<bool, SessionError> {
        let dir = self.tree_root_dir(root);
        if !valid_digest(digest) {
            return Err(at(&dir)(invalid("invalid artifact digest")));
        }
        self.with_artifact_owners(
            root,
            &dir,
            || Ok(self.lock_mutation()),
            |reachable| Ok(reachable(digest)),
        )
    }

    // A waiting writer would also stall every new session append. Cleanup
    // can leave the queue intact and try again on the next pass instead.
    #[track_caller]
    fn try_cleanup_lock(&self, root: SessionId) -> Result<MutationGuard<'_>, SessionError> {
        let guard = match self.mutation.try_write() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return Err(SessionError::TreeBusy(root)),
        };
        Ok(self.register_exclusive(guard))
    }

    /// Visits at most `limit` queue entries in one tree and returns the count
    /// of blobs actually unlinked. The caller must hold the tree's engine
    /// publication and temporary-lease guards for the entire call. `is_held`
    /// runs after the durable ownership check, immediately before deletion;
    /// it must not reenter the store. This method doesn't recover uncertain
    /// owner writes or open any history: uncertainty pauses just this tree.
    pub fn reap_artifact_candidates(
        &self,
        root: SessionId,
        limit: usize,
        is_held: impl FnMut(&str) -> bool,
    ) -> Result<usize, SessionError> {
        if limit == 0 {
            return Ok(0);
        }
        let _mutation = self.try_cleanup_lock(root)?;
        self.ensure_open()?;
        let dir = self.tree_root_dir(root);
        let queue = dir.join(CANDIDATES_DIR);
        let _lock = self.lock_artifact_tree(root, &dir).inspect_err(|_| {
            self.artifact_cleanup
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .forget(root);
        })?;
        let page = {
            let mut state = self
                .artifact_cleanup
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            candidate_page(&mut state, root, &queue, limit).map_err(at(&queue))?
        };
        if page.is_empty() {
            // Drop an empty queue so ordinary root discovery does not keep
            // waking up a tree that has no more work. `remove_dir`, never a
            // recursive remove: a retained or concurrent entry wins.
            match fs::remove_dir(&queue) {
                Ok(()) => fsync_directory(&dir)?,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
                    ) => {}
                Err(error) => return Err(at(&queue)(error)),
            }
            return Ok(0);
        }
        drop(_lock);
        drop(_mutation);
        self.with_artifact_owners(
            root,
            &dir,
            || self.try_cleanup_lock(root),
            |reachable| reap_page(&dir, &queue, &page, reachable, is_held),
        )
    }

    /// Parse cold or changed owner journals without excluding writes in
    /// unrelated trees. Optimistic accounting alone conveys no permission:
    /// certify the *same* inventory and stamps under both write barriers
    /// before using its counts. A raced or damaged snapshot is discarded.
    fn with_artifact_owners<'a, T>(
        &'a self,
        root: SessionId,
        dir: &Path,
        lock: impl FnOnce() -> Result<MutationGuard<'a>, SessionError>,
        consume: impl FnOnce(&dyn Fn(&str) -> bool) -> Result<T, SessionError>,
    ) -> Result<T, SessionError> {
        self.ensure_open()?;
        let month_dir = dir.parent().expect("root has a month directory");
        if !directory(month_dir).map_err(at(month_dir))? || !directory(dir).map_err(at(dir))? {
            return Err(SessionError::Missing(root));
        }
        let mut owners = self
            .artifact_cleanup
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .take_reachability(root);
        owners.refresh(dir)?;
        let _mutation = match lock() {
            Ok(guard) => guard,
            Err(error) => {
                // A busy store skips this pass. Keep the parsed counts:
                // the next pass still refreshes and certifies every stamp.
                self.artifact_cleanup
                    .lock()
                    .unwrap_or_else(|err| err.into_inner())
                    .cache_reachability(root, owners);
                return Err(error);
            }
        };
        self.ensure_open()?;
        let _lock = self.lock_artifact_tree(root, dir)?;
        if self.has_buffered_owners(root) {
            return Err(SessionError::TreeBusy(root));
        }
        if owners.members.values().any(|member| member.stamp.is_none()) {
            // Without metadata that stamps a file firmly enough, only a
            // reread with the writers excluded can serve as authority.
            owners.refresh(dir)?;
        } else if !owners.is_current(dir)? {
            return Err(SessionError::TreeContended(root));
        }
        // Archived subagents' blobs stay in the tree's store while they are
        // packed (`docs/site/specs/large-sessions.md` section 3.1).
        let archived = self.archived_blobs(root)?;
        let late = crate::events::artifact_refs::resolve_late_manifests(dir, |digest| {
            owners.contains(digest) || archived.contains(digest)
        })
        .map_err(at(dir))?;
        let result = consume(&|digest| {
            owners.contains(digest) || late.contains(digest) || archived.contains(digest)
        });
        self.artifact_cleanup
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .cache_reachability(root, owners);
        result
    }

    fn has_buffered_owners(&self, root: SessionId) -> bool {
        // The in-memory tree records the edge at child creation, even before
        // first publication. It supplements, not replaces, the strict disk
        // inventory; if persistence failed these owners may still be live.
        let children: Vec<_> = self
            .trees
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(&root)
            .into_iter()
            .flat_map(|tree| tree.children.values().flatten().copied())
            .collect();
        let residency = self.residency.lock().unwrap_or_else(|err| err.into_inner());
        std::iter::once(root).chain(children).any(|id| {
            residency
                .resident
                .get(&id)
                .is_some_and(|session| session.log.has_buffered_artifact_owners())
        })
    }

    /// `lock_mutation` keeps local writer authority and placement stable.
    /// For cold roots take only the advisory lock, not `hold_tree` (which
    /// may convert history). Never treat pending publication/adoption as
    /// complete authority, even if some of the files are already visible.
    fn lock_artifact_tree(
        &self,
        root: SessionId,
        dir: &Path,
    ) -> Result<Option<HeldLock>, SessionError> {
        let month_dir = dir.parent().expect("root has a month directory");
        if !directory(month_dir).map_err(at(month_dir))? || !directory(dir).map_err(at(dir))? {
            return Err(SessionError::Missing(root));
        }
        match self
            .ownership
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .trees
            .get(&root)
        {
            Some(TreeOwnership::Owned { .. }) => return Ok(None),
            Some(TreeOwnership::PendingPublish { .. } | TreeOwnership::Adopting { .. }) => {
                return Err(SessionError::TreeBusy(root));
            }
            Some(TreeOwnership::Foreign) | None => {}
        }
        // On Unix try_acquire creates owner.lock inside the root. Never put
        // that file in a still-unpublished scaffold, even from another daemon.
        let log = dir.join(super::EVENTS_FILE);
        let metadata = fs::symlink_metadata(&log).map_err(at(&log))?;
        if !metadata.is_file() {
            return Err(at(&log)(invalid("expected a published session log")));
        }
        match try_acquire(dir).map_err(at(&owner_lock_path(dir)))? {
            SessionOwnership::Owned(lock) => Ok(Some(lock)),
            SessionOwnership::Foreign => Err(SessionError::SessionLocked(root)),
        }
    }
}

impl Discovery {
    fn page(&mut self, store: &SessionStore, limit: usize) -> Result<Vec<SessionId>, SessionError> {
        let mut roots = Vec::new();
        if limit == 0 {
            return Ok(roots);
        }
        if self.months.is_none() {
            self.months = Some(fs::read_dir(&store.sessions_dir).map_err(at(&store.sessions_dir))?);
        }
        for _ in 0..limit {
            if let Some((month, entries)) = &mut self.roots {
                let Some(entry) = entries.next() else {
                    self.roots = None;
                    continue;
                };
                let entry = entry.map_err(at(&store.sessions_dir))?;
                let Some(root) = entry.file_name().to_str().and_then(|name| {
                    let uuid = uuid::Uuid::parse_str(name).ok()?;
                    (uuid.hyphenated().to_string() == name).then_some(SessionId(uuid))
                }) else {
                    continue;
                };
                if Month::of_id(root).is_some_and(|expected| expected != *month)
                    || !entry.file_type().map_err(at(&entry.path()))?.is_dir()
                {
                    continue;
                }
                let queue = entry.path().join(CANDIDATES_DIR);
                // Surface malformed candidate dirs via that root's reap,
                // rather than blocking discovery of unrelated roots.
                if !matches!(fs::symlink_metadata(&queue), Err(err) if err.kind() == io::ErrorKind::NotFound)
                {
                    if Month::of_id(root).is_none() {
                        store
                            .root_months
                            .lock()
                            .unwrap_or_else(|err| err.into_inner())
                            .entry(root)
                            .or_insert(*month);
                    }
                    roots.push(root);
                }
            } else {
                let Some(entry) = self.months.as_mut().and_then(Iterator::next) else {
                    self.months = None;
                    break;
                };
                let entry = entry.map_err(at(&store.sessions_dir))?;
                if let Some(month) = entry.file_name().to_str().and_then(Month::parse)
                    && entry.file_type().map_err(at(&entry.path()))?.is_dir()
                {
                    self.roots = Some((
                        month,
                        fs::read_dir(entry.path()).map_err(at(&entry.path()))?,
                    ));
                }
            }
        }
        Ok(roots)
    }
}

fn candidate_page(
    state: &mut ArtifactCleanup,
    root: SessionId,
    queue: &Path,
    limit: usize,
) -> io::Result<Vec<String>> {
    if !directory(queue)? {
        state.pages.remove(&root);
        return Ok(Vec::new());
    }
    // Keep any active cursor so a large retained prefix cannot starve the
    // tail; once those pages reach EOF a new root can take the free slot.
    // In particular, an arbitrarily large number of roots must not keep an
    // arbitrarily large number of directory handles open at once.
    if state.pages.len() == OPEN_QUEUE_LIMIT && !state.pages.contains_key(&root) {
        // Another daemon may have deleted a cold root between our pages.
        // Discovery won't visit it again, so reclaim vanished queue slots.
        state
            .pages
            .retain(|_, (path, _)| directory(path).unwrap_or(false));
        if state.pages.len() == OPEN_QUEUE_LIMIT {
            return Ok(Vec::new());
        }
    }
    let (_, entries) = match state.pages.entry(root) {
        std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
        std::collections::hash_map::Entry::Vacant(entry) => {
            entry.insert((queue.to_owned(), fs::read_dir(queue)?))
        }
    };
    let mut digests = Vec::new();
    for _ in 0..limit {
        let Some(entry) = entries.next() else {
            state.pages.remove(&root);
            break;
        };
        let entry = entry?;
        let name = entry.file_name();
        let digest = name
            .to_str()
            .filter(|name| valid_digest(name))
            .ok_or_else(|| invalid("invalid artifact candidate filename"))?;
        digests.push(digest.to_owned());
    }
    Ok(digests)
}

#[derive(Debug, Default)]
struct Reachability {
    members: HashMap<PathBuf, MemberOwners>,
    /// Number of distinct indexed members retaining a digest. Individual
    /// event identities and counts within each member live in its journal.
    counts: HashMap<String, usize>,
}

#[derive(Debug)]
struct MemberOwners {
    stamp: Option<artifact_owners::stamp::Stamp>,
    min_history_len: u64,
    digests: BTreeSet<String>,
}

impl Reachability {
    fn contains(&self, digest: &str) -> bool {
        self.counts.contains_key(digest)
    }

    fn is_current(&self, dir: &Path) -> Result<bool, SessionError> {
        let logs = super::convert::artifact_owner_logs(dir)?;
        if logs.len() != self.members.len() {
            return Ok(false);
        }
        for log in logs {
            let Some(known) = self.members.get(&log) else {
                return Ok(false);
            };
            let probe = artifact_owners::stamp::probe(&log)?;
            if probe.stamp.is_none()
                || probe.stamp != known.stamp
                || probe.history_len < known.min_history_len
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn refresh(&mut self, dir: &Path) -> Result<(), SessionError> {
        // Validate every member once per page, never per candidate. The
        // aggregate updates only for changed members, and each digest lookup
        // below is independent of tree size or the count of live owners.
        let logs: HashSet<_> = super::convert::artifact_owner_logs(dir)?
            .into_iter()
            .collect();
        self.members.retain(|log, owners| {
            if logs.contains(log) {
                true
            } else {
                forget_owners(&mut self.counts, &owners.digests);
                false
            }
        });
        for log in logs {
            let probe = artifact_owners::stamp::probe(&log)?;
            if probe.stamp.is_some()
                && let Some(previous) = self.members.get(&log)
                && previous.stamp == probe.stamp
                && probe.history_len >= previous.min_history_len
            {
                continue;
            }
            let (min_history_len, digests) = artifact_owners::stamp::read_committed(&log)?;
            for digest in &digests {
                *self.counts.entry(digest.clone()).or_default() += 1;
            }
            let member = MemberOwners {
                stamp: probe.stamp,
                min_history_len,
                digests,
            };
            if let Some(old) = self.members.insert(log, member) {
                forget_owners(&mut self.counts, &old.digests);
            }
        }
        Ok(())
    }
}

fn forget_owners(counts: &mut HashMap<String, usize>, digests: &BTreeSet<String>) {
    for digest in digests {
        if let std::collections::hash_map::Entry::Occupied(mut entry) = counts.entry(digest.clone())
        {
            if *entry.get() == 1 {
                entry.remove();
            } else {
                *entry.get_mut() -= 1;
            }
        }
    }
}

fn unlink_file(path: &Path) -> Result<bool, SessionError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_file() => {
            return Err(at(path)(invalid("expected a real artifact file")));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(at(path)(error)),
        Ok(_) => {}
    }
    fs::remove_file(path).map_err(at(path))?;
    Ok(true)
}

fn reap_page(
    dir: &Path,
    queue: &Path,
    page: &[String],
    reachable: impl Fn(&str) -> bool,
    mut is_held: impl FnMut(&str) -> bool,
) -> Result<usize, SessionError> {
    if !directory(queue).map_err(at(queue))? {
        return Ok(0);
    }
    let blobs = dir.join(BLOBS_DIR);
    let thumbnails = dir.join(THUMBNAILS_DIR);
    let model_images = dir.join(MODEL_IMAGES_DIR);
    let has_model_images = directory(&model_images).map_err(at(&model_images))?;
    let has_blobs = directory(&blobs).map_err(at(&blobs))?;
    let has_thumbnails = directory(&thumbnails).map_err(at(&thumbnails))?;
    let mut removed = 0;
    let mut done = Vec::new();
    for digest in page {
        let candidate = queue.join(digest);
        if !marker(&candidate).map_err(at(&candidate))? || reachable(digest) || is_held(digest) {
            continue;
        }
        if has_blobs && unlink_file(&blobs.join(digest))? {
            removed += 1;
        }
        if has_thumbnails {
            for ext in THUMBNAIL_EXTENSIONS {
                unlink_file(&thumbnails.join(format!("{digest}.{ext}")))?;
            }
        }
        if has_model_images {
            for suffix in MODEL_IMAGE_SUFFIXES {
                unlink_file(&model_images.join(format!("{digest}-{suffix}")))?;
            }
        }
        done.push(digest);
    }
    if !done.is_empty() {
        // Even a missing blob can be the result of an earlier interrupted
        // reap. Make the absence durable before dropping the retry marker.
        if has_blobs {
            fsync_directory(&blobs)?;
        }
        if has_thumbnails {
            fsync_directory(&thumbnails)?;
        }
        if has_model_images {
            fsync_directory(&model_images)?;
        }
        for digest in done {
            unlink_file(&queue.join(digest))?;
        }
        fsync_directory(queue)?;
    }
    Ok(removed)
}

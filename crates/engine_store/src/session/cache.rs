//! Rebuildable metadata caches, the subagent index, and the mutation guards.

use super::*;

/// RAII holder for the store's mutation lock, in either mode: exclusive for
/// structural changes, or shared plus one session's slot for the writes of a
/// single session. A guard with nothing held is a no-op: this thread already
/// holds what it needs further up the stack.
pub(super) struct MutationGuard<'a> {
    pub(super) store: &'a SessionStore,
    pub(super) exclusive: Option<std::sync::RwLockWriteGuard<'a, ()>>,
    pub(super) shared: Option<std::sync::RwLockReadGuard<'a, ()>>,
    /// The session slot this guard took, released on drop.
    pub(super) session: Option<SessionId>,
    /// Whether this guard registered the thread's hold of the store.
    pub(super) registered: bool,
    /// When the guard took the lock, and where: a long hold is noted on
    /// release ([`crate::timing::note_hold`]).
    pub(super) acquired: Option<(std::time::Instant, &'static std::panic::Location<'static>)>,
}

impl Drop for MutationGuard<'_> {
    fn drop(&mut self) {
        if let Some((acquired, location)) = self.acquired {
            let session = self.session;
            let exclusive = self.exclusive.is_some();
            crate::timing::note_hold(acquired.elapsed(), || {
                let what = if exclusive {
                    "a structural change"
                } else {
                    "a write"
                };
                let file = location
                    .file()
                    .rsplit('/')
                    .next()
                    .unwrap_or(location.file());
                match session {
                    Some(session) => {
                        format!("{what} of session {session} ({file}:{})", location.line())
                    }
                    None => format!("{what} ({file}:{})", location.line()),
                }
            });
        }
        let store = self.store.store_key();
        if let Some(id) = self.session.take() {
            self.store.release_session_slot(id);
            MUTATION_DEPTH.with(|depths| {
                if let Some(HeldMutation::Shared(sessions)) = depths.borrow_mut().get_mut(&store) {
                    sessions.retain(|held| *held != id);
                }
            });
        }
        if self.registered {
            MUTATION_DEPTH.with(|depths| {
                depths.borrow_mut().remove(&store);
            });
        }
        self.shared = None;
        self.exclusive = None;
    }
}

/// What one thread holds of one store's mutation lock.
#[derive(Debug)]
pub(super) enum HeldMutation {
    Exclusive,
    /// The shared lock, plus the slots of these sessions.
    Shared(Vec<SessionId>),
}

/// Whether an atomic cache replacement is also made crash-durable.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CacheSync {
    /// fsync the staged file before the rename and the parent directory after
    /// it. Used where the file's existence publishes something (a new session
    /// directory's `metadata`).
    Durable,
    /// Atomic rename only: readers never observe a torn file, but a power loss
    /// may leave the previous version behind. Used for the append-path
    /// `metadata` refresh, a rebuildable cache of the event log whose on-disk
    /// tip may lag the log anyway, and for `subagents/index.json`, a cache of
    /// those.
    Atomic,
}

/// Atomically rewrites `subagents/index.json`, creating its directory first.
pub(super) fn write_subagent_index(path: &Path, bytes: &[u8]) -> Result<(), SessionError> {
    let parent = cache_parent(path)?;
    #[cfg(unix)]
    create_unix_session_directory_all(parent)?;
    #[cfg(windows)]
    create_windows_session_directory(parent)?;
    replace_cache_file(path, bytes, CacheSync::Atomic)
}

fn cache_parent(path: &Path) -> Result<&Path, SessionError> {
    path.parent().ok_or_else(|| SessionError::Io {
        path: path.to_owned(),
        source: std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "session cache has no parent",
        ),
    })
}

/// Stages `bytes` in a private temporary beside `path` and renames it over
/// `path`, so a reader sees either the old or the new file, never a partial one.
pub(super) fn replace_cache_file(
    path: &Path,
    bytes: &[u8],
    sync: CacheSync,
) -> Result<(), SessionError> {
    let parent = cache_parent(path)?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "cache".to_owned());
    let temporary = parent.join(format!(".{name}.{}.tmp", Uuid::now_v7()));
    let durable = sync == CacheSync::Durable;
    let result = (|| -> Result<(), SessionError> {
        #[cfg(unix)]
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(|source| SessionError::Io {
                path: temporary.clone(),
                source,
            })?;
        #[cfg(windows)]
        let mut file = cookie_agent_models::secure_store::create_windows_private_file(&temporary)
            .map_err(|source| SessionError::Io {
            path: temporary.clone(),
            source,
        })?;
        file.write_all(bytes)
            .and_then(|()| if durable { file.sync_all() } else { Ok(()) })
            .map_err(|source| SessionError::Io {
                path: temporary.clone(),
                source,
            })?;
        drop(file);
        #[cfg(unix)]
        {
            fs::rename(&temporary, path).map_err(|source| SessionError::Io {
                path: path.to_owned(),
                source,
            })?;
            if durable {
                fsync_directory(parent)?;
            }
        }
        #[cfg(windows)]
        replace_windows_path_with_retry(&temporary, path).map_err(|source| SessionError::Io {
            path: path.to_owned(),
            source,
        })?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// How old a cache's temporary must be for an owned open to take it for what a
/// crash left: a write renames its own within moments of staging it.
const STALE_TEMPORARY_AGE: Duration = Duration::from_secs(5 * 60);

/// Removes the temporaries [`replace_cache_file`] staged in `directory` for the
/// caches `names` and never renamed, as a crash between the two leaves them:
/// `.<name>.<uuid>.tmp`, once older than [`STALE_TEMPORARY_AGE`], so a write in
/// flight keeps its own. Nothing else removes them. A failure is only logged.
pub(super) fn sweep_cache_temporaries(directory: &Path, names: &[&str]) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let staged = file_name.to_str().is_some_and(|file_name| {
            names.iter().any(|name| {
                file_name
                    .strip_prefix('.')
                    .and_then(|rest| rest.strip_prefix(name))
                    .and_then(|rest| rest.strip_prefix('.'))
                    .and_then(|rest| rest.strip_suffix(".tmp"))
                    .is_some_and(|id| Uuid::parse_str(id).is_ok())
            })
        });
        let stale = staged
            && entry.metadata().is_ok_and(|metadata| {
                metadata.is_file()
                    && metadata
                        .modified()
                        .ok()
                        .and_then(|modified| now.duration_since(modified).ok())
                        .is_some_and(|age| age >= STALE_TEMPORARY_AGE)
            });
        if !stale {
            continue;
        }
        match fs::remove_file(entry.path()) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => eprintln!("{} could not be removed: {error}", entry.path().display()),
        }
    }
}

/// Session metadata cache path.
pub fn meta_path(session_dir: &Path) -> PathBuf {
    session_dir.join(SESSION_META_FILE)
}

/// Replaces a session's `metadata` cache; `sync` picks crash durability.
pub(super) fn write_cache(
    path: &Path,
    cache: &SessionMeta,
    sync: CacheSync,
) -> Result<(), SessionError> {
    let bytes = serde_json::to_value(cache)
        .and_then(|persisted| serde_json::to_vec_pretty(&persisted))
        .map_err(|source| SessionError::Json {
            path: path.to_owned(),
            source,
        })?;
    replace_cache_file(path, &bytes, sync)
}

/// Display-only facts stored beside the wire-shaped metadata. Older caches
/// have no facts; the browser can consult the corresponding log on demand.
#[derive(serde::Deserialize, serde::Serialize)]
pub(super) struct BrowseFacts {
    pub(super) acp_subagent: bool,
    pub(super) children: BTreeMap<cookie_agent_protocol::InvocationId, SessionId>,
}

impl BrowseFacts {
    pub(super) fn from_log(id: SessionId, log: &EventLog) -> Self {
        Self {
            acp_subagent: log.is_acp_subagent(),
            children: crate::delegation_events::browse_membership(id, log),
        }
    }
}

#[derive(serde::Deserialize, serde::Serialize)]
struct BrowseCache {
    fingerprint: ReadOnlyLogFingerprint,
    facts: BrowseFacts,
}

pub(super) fn write_projection_cache(
    path: &Path,
    meta: &SessionMeta,
    log: &EventLog,
    sync: CacheSync,
) -> Result<(), SessionError> {
    let Ok(fingerprint) = ReadOnlyLogFingerprint::of(&path.with_file_name(EVENTS_FILE)) else {
        return write_cache(path, meta, sync);
    };
    // These are facts about the current event index, not another log scan.
    // There is no additional replacement or sync on the write path.
    #[derive(serde::Serialize)]
    struct Metadata<'a> {
        #[serde(flatten)]
        meta: &'a SessionMeta,
        browse: BrowseCache,
    }
    let bytes = serde_json::to_vec_pretty(&Metadata {
        meta,
        browse: BrowseCache {
            fingerprint,
            facts: BrowseFacts::from_log(meta.session_id, log),
        },
    })
    .map_err(|source| SessionError::Json {
        path: path.to_owned(),
        source,
    })?;
    replace_cache_file(path, &bytes, sync)
}

/// A display snapshot of metadata and, if the cache has them, tree facts.
/// A changed log may have a title, status, or reservation the cache missed.
pub(super) fn read_browse_cache(directory: &Path) -> Option<(SessionMeta, Option<BrowseFacts>)> {
    #[derive(serde::Deserialize)]
    struct Metadata {
        #[serde(flatten)]
        meta: SessionMeta,
        // Decode optional facts separately: invalid facts don't invalidate
        // otherwise usable legacy metadata.
        browse: Option<serde_json::Value>,
    }
    let path = meta_path(directory);
    let modified = fs::metadata(&path).ok()?.modified().ok()?;
    let bytes = cookie_agent_models::secure_store::read_replaced(&path).ok()?;
    let meta: Metadata = serde_json::from_slice(&bytes).ok()?;
    let fingerprint = ReadOnlyLogFingerprint::of(&directory.join(EVENTS_FILE)).ok()?;
    if modified < fingerprint.modified? {
        return None;
    }
    let facts = match meta
        .browse
        .and_then(|value| serde_json::from_value::<BrowseCache>(value).ok())
    {
        Some(cache) if cache.fingerprint != fingerprint => return None,
        Some(cache) => Some(cache.facts),
        None => None,
    };
    Some((meta.meta, facts))
}

/// Whether the `metadata` in `directory` says its session is an ACP agent's own
/// subagent, whatever its log recorded since.
pub(super) fn saved_acp_subagent(directory: &Path) -> Option<bool> {
    #[derive(serde::Deserialize)]
    struct Metadata {
        browse: BrowseCache,
    }
    let bytes = cookie_agent_models::secure_store::read_replaced(&meta_path(directory)).ok()?;
    let meta: Metadata = serde_json::from_slice(&bytes).ok()?;
    Some(meta.browse.facts.acp_subagent)
}

/// Retries a replacement that lost a race for the staged source or the target.
/// `replace_windows_path` prefers a superseding POSIX rename, which tolerates an
/// open target, so the remaining contention is an antivirus scanner or indexer
/// holding the staged temporary open, plus the same open-target contention as
/// before on hosts that fall back to `MoveFileExW`. The retryable set is
/// therefore unchanged.
#[cfg(windows)]
pub fn replace_windows_path_with_retry(source: &Path, target: &Path) -> std::io::Result<()> {
    const ATTEMPTS: usize = 50;
    const BACKOFF: cookie_agent_identity::Backoff =
        cookie_agent_identity::Backoff::fixed(std::time::Duration::from_millis(25));

    let mut pauses = BACKOFF.delays();
    for attempt in 0..ATTEMPTS {
        match cookie_agent_models::secure_store::replace_windows_path(source, target) {
            Ok(()) => return Ok(()),
            Err(error) if attempt + 1 < ATTEMPTS && windows_replace_is_contended(&error) => {
                std::thread::sleep(pauses.next_delay());
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("path replacement attempts are nonzero")
}

#[cfg(windows)]
pub(super) fn windows_replace_is_contended(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::PermissionDenied
        || matches!(error.raw_os_error(), Some(5 | 32))
}

/// The `metadata` file of the session in `directory`, when it is no older
/// than the session's log, so it holds all the log does, lists the session's
/// attachments, and says no run is going, which only a live daemon can know.
pub(super) fn settled_meta(directory: &Path) -> Option<SessionMeta> {
    let cache = directory.join(SESSION_META_FILE);
    let events = directory.join(EVENTS_FILE);
    let modified = |path: &Path| fs::metadata(path).and_then(|metadata| metadata.modified());
    if modified(&cache).ok()? < modified(&events).ok()? {
        return None;
    }
    read_cache(&cache, &events)
        .ok()
        .filter(|meta| !meta.attachments.is_empty() && meta.status != SessionStatus::Running)
}

pub(super) fn read_cache(path: &Path, events_path: &Path) -> Result<SessionMeta, SessionError> {
    // Listing reads the cache while its session's writer replaces it.
    let bytes = cookie_agent_models::secure_store::read_replaced(path).map_err(|source| {
        SessionError::Io {
            path: path.to_owned(),
            source,
        }
    })?;
    // Every cache this build writes decodes straight into its type; only
    // one written without `last_activity` takes the repairing path below.
    if let Ok(meta) = serde_json::from_slice::<SessionMeta>(&bytes) {
        return Ok(meta);
    }
    let mut value = serde_json::from_slice::<serde_json::Value>(&bytes).map_err(|source| {
        SessionError::Json {
            path: path.to_owned(),
            source,
        }
    })?;
    if value.get("last_activity").is_none() {
        let modified = fs::metadata(events_path)
            .and_then(|metadata| metadata.modified())
            .map_err(|source| SessionError::Io {
                path: events_path.to_owned(),
                source,
            })?;
        let timestamp =
            jiff::Timestamp::try_from(modified).unwrap_or_else(|_| jiff::Timestamp::now());
        value
            .as_object_mut()
            .ok_or_else(|| SessionError::Json {
                path: path.to_owned(),
                source: serde_json::Error::io(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "session metadata is not an object",
                )),
            })?
            .insert(
                "last_activity".into(),
                serde_json::to_value(timestamp).expect("timestamp serializes"),
            );
    }
    serde_json::from_value(value).map_err(|source| SessionError::Json {
        path: path.to_owned(),
        source,
    })
}

thread_local! {
    /// Which stores this thread holds a `lock_mutation` guard for. Keyed by store
    /// identity, so nesting two stores on one thread cannot make the second one
    /// skip its own mutex (review L15).
    pub(super) static MUTATION_DEPTH: std::cell::RefCell<HashMap<usize, HeldMutation>> =
        std::cell::RefCell::new(HashMap::new());
}

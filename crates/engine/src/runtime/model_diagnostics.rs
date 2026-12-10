//! Private, best-effort diagnostics. These files never enter session history,
//! artifact routing, or the client protocol.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

use cookie_agent_models::secure_store::{SecureDirectory, SecureDirectoryLock};
use cookie_agent_protocol::AttemptId;
use oven_sdk::AbortSignal;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub(super) const DIRECTORY: &str = "model-error-requests";
const LOCK: &str = "requests.lock";
const MAX_BODY_BYTES: usize = 1024 * 1024;
const MAX_FILES: usize = 16;
const RETENTION: Duration = Duration::from_secs(24 * 60 * 60);
const CLEANUP_INTERVAL: Duration = Duration::from_secs(15 * 60);

#[derive(Default)]
pub(super) struct RequestCapture(Arc<Mutex<Option<Vec<u8>>>>);

impl RequestCapture {
    pub(super) fn observe(&self, signal: AbortSignal) -> AbortSignal {
        let current = Arc::clone(&self.0);
        signal.with_request_body_observer(move |body| {
            // An adapter can send again (e.g. after refreshing an auth token).
            // Keep only the most recently attempted body, never a partial one.
            if let Ok(mut slot) = current.lock() {
                *slot = (body.len() <= MAX_BODY_BYTES).then(|| body.to_vec());
            }
        })
    }

    pub(super) fn take(self) -> Option<Vec<u8>> {
        self.0.lock().ok()?.take()
    }
}

pub(super) struct FailedRequestStore {
    data_dir: PathBuf,
    cleanup: CancellationToken,
}

impl FailedRequestStore {
    pub(super) fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            cleanup: CancellationToken::new(),
        }
    }

    pub(super) async fn save(&self, attempt: AttemptId, body: Vec<u8>) {
        let root = self.data_dir.clone();
        let _ = super::blocking_io::run(move || {
            let result = with_store(&root, Some((attempt, &body)), SystemTime::now());
            if result.is_err() {
                eprintln!("could not save failed model request for attempt {attempt}");
            }
        })
        .await;
    }

    pub(super) fn start_cleanup(&self, runtime: &tokio::runtime::Handle) {
        let root = self.data_dir.clone();
        let stop = self.cleanup.clone();
        runtime.spawn(async move {
            let mut interval = tokio::time::interval(CLEANUP_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = interval.tick() => {
                        let root = root.clone();
                        let _ = super::blocking_io::run(move || {
                            let _ = with_store(&root, None, SystemTime::now());
                        }).await;
                    }
                }
            }
        });
    }

    pub(super) fn stop_cleanup(&self) {
        self.cleanup.cancel();
    }
}

impl Drop for FailedRequestStore {
    fn drop(&mut self) {
        self.stop_cleanup();
    }
}

type StoreResult = Result<(), Box<dyn std::error::Error>>;

fn with_store(root: &Path, write: Option<(AttemptId, &[u8])>, now: SystemTime) -> StoreResult {
    let path = root.join(DIRECTORY);
    if write.is_none() && !path.try_exists()? {
        return Ok(()); // Never create the store just to look for expired files.
    }
    let directory = SecureDirectory::open_in(root, DIRECTORY)?;
    let Some(lock) = directory.try_lock(LOCK)? else {
        return Ok(()); // Diagnostics should not wait on a competing writer.
    };
    let max_existing = MAX_FILES - usize::from(write.is_some());
    prune(&directory, &lock, max_existing, now)?;
    if let Some((attempt, body)) = write {
        lock.replace_unsynced(&format!("{attempt}.json"), body)?;
    }
    Ok(())
}

fn prune(
    directory: &SecureDirectory,
    lock: &SecureDirectoryLock<'_>,
    keep: usize,
    now: SystemTime,
) -> StoreResult {
    let mut current = Vec::new();
    for entry in fs::read_dir(directory.path())? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let capture_name = |name: &str| {
            name.strip_suffix(".json")
                .is_some_and(|id| Uuid::parse_str(id).is_ok())
        };
        if name
            .strip_prefix('.')
            .and_then(|s| s.split_once(".tmp-"))
            .is_some_and(|(name, nonce)| capture_name(name) && Uuid::parse_str(nonce).is_ok())
        {
            // A process crashed between creating the temporary and renaming
            // it. The storage lock guarantees no current writer owns it.
            lock.remove(&name)?;
        } else if capture_name(&name) {
            let modified = entry.metadata()?.modified()?;
            if now.duration_since(modified).unwrap_or_default() >= RETENTION {
                lock.remove(&name)?;
            } else {
                current.push((modified, name));
            }
        }
    }
    current.sort_unstable();
    let excess = current.len().saturating_sub(keep);
    for (_, name) in current.into_iter().take(excess) {
        lock.remove(&name)?;
    }
    Ok(())
}

use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
};

use cookie_agent_models::secure_store;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    DashboardView, Quantity, Row, Totals,
    store::{State, oldest_day, utc_day},
};

const SNAPSHOT: &str = "usage.json";
const LOCK: &str = "usage.lock";
const VERSION: u32 = 1;
// Bound startup's allocation even if the local file was replaced or corrupted.
const MAX_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug)]
pub(super) struct SnapshotFile {
    root: PathBuf,
    lock: File,
}

impl SnapshotFile {
    pub(super) fn open(data_root: &Path) -> io::Result<Self> {
        let root = std::path::absolute(data_root)?;
        #[cfg(unix)]
        crate::session::create_unix_session_directory_all(&root).map_err(io::Error::other)?;
        #[cfg(windows)]
        secure_store::create_windows_private_dir_all(&root)?;
        let lock_path = root.join(LOCK);
        let lock = open_lock(&lock_path)?;
        if !lock.metadata()?.is_file() {
            return Err(invalid("usage lock is not a regular file"));
        }
        if !secure_store::try_lock_once(&lock)? {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                format!("usage snapshot already owned: {}", lock_path.display()),
            ));
        }
        Ok(Self { root, lock })
    }

    pub(super) fn read(&self) -> io::Result<Option<State>> {
        // No directory scan, including for abandoned temporary files.
        let mut options = OpenOptions::new();
        options.read(true);
        no_follow(&mut options);
        let file = match options.open(self.root.join(SNAPSHOT)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(invalid("usage snapshot is not a regular file"));
        }
        check_size(meta.len())?;
        let mut bytes = Vec::with_capacity(meta.len() as usize);
        file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        check_size(bytes.len() as u64)?;
        let snapshot: Snapshot<Vec<Row>> = serde_json::from_slice(&bytes)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        snapshot.into_state().map(Some)
    }

    pub(super) fn replace(&self, view: &DashboardView) -> io::Result<()> {
        self.replace_with(view, install)
    }

    pub(super) fn replace_with(
        &self,
        view: &DashboardView,
        install: impl FnOnce(&Path, &Path) -> io::Result<()>,
    ) -> io::Result<()> {
        let snapshot = Snapshot {
            version: VERSION,
            collection_started_at: view.collection_started_at,
            checkpointed_at: view.checkpointed_at.expect("new checkpoint timestamp"),
            rows: view.rows.as_slice(),
        };
        let bytes = serde_json::to_vec(&snapshot).map_err(io::Error::other)?;
        check_size(bytes.len() as u64)?;
        let temporary = self
            .root
            .join(format!(".{SNAPSHOT}.{}.tmp", Uuid::now_v7()));
        let mut file = create_temporary(&temporary)?;
        let result = file.write_all(&bytes).and_then(|()| file.sync_all());
        drop(file);
        let result = result.and_then(|()| install(&temporary, &self.root.join(SNAPSHOT)));
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result
    }
}

impl Drop for SnapshotFile {
    fn drop(&mut self) {
        // Release the process lock, but never unlink its name: waiters may
        // already have that inode/handle open.
        let _ = secure_store::unlock(&self.lock);
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Snapshot<Rows> {
    version: u32,
    collection_started_at: Timestamp,
    checkpointed_at: Timestamp,
    rows: Rows,
}

impl Snapshot<Vec<Row>> {
    fn into_state(self) -> io::Result<State> {
        if self.version != VERSION {
            return Err(invalid("unsupported usage snapshot version"));
        }
        if self.collection_started_at > self.checkpointed_at {
            return Err(invalid("usage snapshot checkpoint predates collection"));
        }
        let today = utc_day(self.checkpointed_at);
        let oldest = oldest_day(today).max(utc_day(self.collection_started_at));
        let mut days = BTreeMap::<_, BTreeMap<_, _>>::new();
        let mut completions = 0_u128;
        for row in self.rows {
            if !(oldest..=today).contains(&row.day) || !valid_totals(&row.totals) {
                return Err(invalid("invalid usage snapshot row"));
            }
            completions += u128::from(row.totals.completions);
            if days
                .entry(row.day)
                .or_default()
                .insert(row.dimensions, row.totals)
                .is_some()
            {
                return Err(invalid("duplicate usage snapshot row"));
            }
        }
        // Today's machines cannot produce this many real completions. Refuse
        // corrupt counters that would leave no headroom for recording or for
        // summing both inclusive token quantities over all rows.
        if completions > u128::from(u64::MAX / 2) {
            return Err(invalid("usage snapshot counters out of range"));
        }
        Ok(State {
            days,
            collection_started_at: self.collection_started_at,
            checkpointed_at: Some(self.checkpointed_at),
            latest_at: self.checkpointed_at,
            dirty: false,
        })
    }
}

fn valid_totals(totals: &Totals) -> bool {
    let valid_quantity = |q: Quantity, max_count| {
        q.count <= max_count && q.sum <= u128::from(q.count) * u128::from(u64::MAX)
    };
    let cost = &totals.cost;
    let tokens = &totals.tokens;
    let cache = &totals.cache;
    let priced =
        u128::from(cost.estimated_pico_usd.count) + u128::from(cost.reported_pico_usd.count);
    totals.completions != 0
        && totals.token_reports <= totals.completions
        && cost.unpriced <= totals.token_reports
        && cost.not_reported <= totals.completions - totals.token_reports
        && priced + u128::from(cost.unpriced) + u128::from(cost.not_reported)
            == u128::from(totals.completions)
        && [cost.estimated_pico_usd, cost.reported_pico_usd]
            .into_iter()
            .all(|q| valid_quantity(q, totals.completions))
        && [
            tokens.input,
            tokens.output,
            tokens.fresh_input,
            tokens.cache_read,
            tokens.cache_write,
            tokens.reasoning,
        ]
        .into_iter()
        .all(|q| valid_quantity(q, totals.token_reports))
        && cache.requests <= tokens.input.count.min(tokens.cache_read.count)
        && cache.read_tokens <= cache.input_tokens
        && cache.read_tokens <= tokens.cache_read.sum
        && cache.input_tokens
            <= tokens
                .input
                .sum
                .min(u128::from(cache.requests) * u128::from(u64::MAX))
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn check_size(bytes: u64) -> io::Result<()> {
    if bytes > MAX_BYTES {
        return Err(invalid("usage snapshot exceeds its size limit"));
    }
    Ok(())
}

#[cfg(unix)]
fn no_follow(options: &mut OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt as _;
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
}

#[cfg(windows)]
fn no_follow(options: &mut OpenOptions) {
    use std::os::windows::fs::OpenOptionsExt as _;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
    options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
}

#[cfg(unix)]
fn open_lock(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600);
    no_follow(&mut options);
    options.open(path)
}

#[cfg(windows)]
fn open_lock(path: &Path) -> io::Result<File> {
    match secure_store::create_windows_private_lock_file(path) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            secure_store::open_windows_private_lock_file(path)
        }
        result => result,
    }
}

#[cfg(unix)]
fn create_temporary(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(windows)]
fn create_temporary(path: &Path) -> io::Result<File> {
    secure_store::create_windows_private_file(path)
}

#[cfg(unix)]
fn install(temporary: &Path, target: &Path) -> io::Result<()> {
    fs::rename(temporary, target)?;
    // The rename is the commit point. A parent sync refusal after it cannot
    // undo the replacement, so report only errors before committing.
    if let Some(parent) = target.parent() {
        let _ = crate::events::fsync_directory(parent);
    }
    Ok(())
}

#[cfg(windows)]
fn install(temporary: &Path, target: &Path) -> io::Result<()> {
    let result = crate::session::replace_windows_path_with_retry(temporary, target);
    if result.is_err()
        && fs::symlink_metadata(temporary)
            .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
        && fs::symlink_metadata(target).is_ok_and(|metadata| metadata.is_file())
    {
        // The existing helper can report a parent-directory flush error after
        // a successful rename. Our exclusively staged name is gone: committed.
        return Ok(());
    }
    result
}

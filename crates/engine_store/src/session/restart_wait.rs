//! Private restart-recovery markers, separate from the activity journals and
//! the live waiting kinds. An empty file names a waiting root; its mtime is
//! when the wait began. There is no payload that could be torn by a crash.

use std::{
    fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
};

use cookie_agent_protocol::SessionId;
use jiff::Timestamp;

use super::{EVENTS_FILE, SessionError, SessionLocation, SessionStore};
use crate::events::fsync_directory;

pub(super) const RESTART_WAIT_DIR: &str = "restart-wait";

fn marker_path(directory: &Path, root: SessionId) -> PathBuf {
    directory.join(root.to_string())
}

fn io_at(path: &Path, source: io::Error) -> SessionError {
    SessionError::Io {
        path: path.to_owned(),
        source,
    }
}

fn marker_time(metadata: fs::Metadata) -> io::Result<Timestamp> {
    if !metadata.is_file() {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "restart wait marker is not a regular file",
        ));
    }
    Timestamp::try_from(metadata.modified()?)
        .map_err(|error| io::Error::new(ErrorKind::InvalidData, error))
}

impl SessionStore {
    /// When `root` began waiting for work that needs restart recovery. This
    /// reads only the marker, not the history or the live waiting kinds.
    pub fn restart_wait(&self, root: SessionId) -> Result<Option<Timestamp>, SessionError> {
        let path = marker_path(&self.sessions_dir.join(RESTART_WAIT_DIR), root);
        match fs::symlink_metadata(&path).and_then(marker_time) {
            Ok(time) => Ok(Some(time)),
            Err(source) if source.kind() == ErrorKind::NotFound => Ok(None),
            Err(source) => Err(io_at(&path, source)),
        }
    }

    /// Records a waiting or non-waiting transition for a root this store owns.
    /// Repeated calls do not change the marker time. Recovery may clear it
    /// during adoption, under the same authority as a recovery append.
    pub fn set_restart_wait(&self, root: SessionId, waiting: bool) -> Result<(), SessionError> {
        let _slot = self.lock_session(root);
        self.ensure_open()?;
        self.write_capability(root, !waiting)?;
        if self.cached_location(root) != Some(SessionLocation::Root) {
            return Err(SessionError::Missing(root));
        }
        if !waiting {
            return remove_marker(&self.sessions_dir, root);
        }
        // A restart can only recover a published root.
        if !self.tree_root_dir(root).join(EVENTS_FILE).is_file() {
            return Err(SessionError::Missing(root));
        }

        let directory = self.sessions_dir.join(RESTART_WAIT_DIR);
        if !directory.is_dir() {
            #[cfg(unix)]
            super::create_unix_session_directory_all(&directory)?;
            #[cfg(windows)]
            super::create_windows_session_directory(&directory)?;
        }
        let path = marker_path(&directory, root);
        match create_marker(&path) {
            Ok(file) => file.sync_all().map_err(|source| io_at(&path, source))?,
            Err(source) if source.kind() == ErrorKind::AlreadyExists => {
                self.restart_wait(root)?;
                return Ok(());
            }
            Err(source) => return Err(io_at(&path, source)),
        }
        fsync_directory(&directory)?;
        // Another root can be marking at the same time as the first one to
        // create this directory. Sync its parent on each creation so neither
        // can return before the directory itself is durable.
        fsync_directory(&self.sessions_dir)?;
        Ok(())
    }

    /// Scans only marker files, not the month folders or session histories.
    pub(super) fn restart_wait_markers(&self) -> Vec<(SessionId, Timestamp)> {
        let directory = self.sessions_dir.join(RESTART_WAIT_DIR);
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(source) if source.kind() == ErrorKind::NotFound => return Vec::new(),
            Err(source) => {
                eprintln!("{}", io_at(&directory, source));
                return Vec::new();
            }
        };
        let mut markers = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(source) => {
                    eprintln!("{}", io_at(&directory, source));
                    continue;
                }
            };
            let name = entry.file_name();
            let Some(id) = name
                .to_str()
                .and_then(|name| name.parse::<SessionId>().ok())
            else {
                continue;
            };
            if name != id.to_string().as_str() {
                continue;
            }
            match entry.metadata().and_then(marker_time) {
                Ok(time) => markers.push((id, time)),
                Err(source) if source.kind() == ErrorKind::NotFound => {}
                Err(source) => eprintln!("{}", io_at(&entry.path(), source)),
            }
        }
        markers
    }
}

fn create_marker(path: &Path) -> io::Result<fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;

        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
    }
    #[cfg(windows)]
    cookie_agent_models::secure_store::create_windows_private_file(path)
}

fn remove_marker(sessions_dir: &Path, root: SessionId) -> Result<(), SessionError> {
    let directory = sessions_dir.join(RESTART_WAIT_DIR);
    let path = marker_path(&directory, root);
    match fs::remove_file(&path) {
        Ok(()) => fsync_directory(&directory).map_err(SessionError::from),
        Err(source) if source.kind() == ErrorKind::NotFound => Ok(()),
        Err(source) => Err(io_at(&path, source)),
    }
}

/// After the deletion commit point no store can write the root. If removing
/// its marker fails, keep the tombstone for the next startup to try again.
pub(super) fn forget_deleted(sessions_dir: &Path, root: SessionId) -> bool {
    match remove_marker(sessions_dir, root) {
        Ok(()) => true,
        Err(error) => {
            eprintln!("deleted session {root} restart wait: {error}");
            false
        }
    }
}

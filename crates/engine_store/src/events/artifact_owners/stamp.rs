//! Metadata for reusing a previously validated, read-only owner snapshot
//! under the store mutation guard and tree advisory lock. Any replacement,
//! edit or pending-state change forces a fresh strict journal validation.

use std::{fs, io, path::Path};

use super::{Digests, EventLogError, INDEX, INTENT, Journal, index_error, invalid};

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Stamp {
    index: FileStamp,
    pending: Option<FileStamp>,
    history: FileIdentity,
}

pub(crate) struct Probe {
    /// `None` on filesystems that do not expose a stable file identity and
    /// change time. The caller should validate every journal, not guess.
    pub(crate) stamp: Option<Stamp>,
    pub(crate) history_len: u64,
}

#[derive(Debug, Eq, PartialEq)]
struct FileStamp {
    identity: FileIdentity,
    length: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

#[derive(Debug, Eq, PartialEq)]
struct FileIdentity {
    volume: u64,
    id: u128,
    generation_time: i64,
}

pub(crate) fn probe(log: &Path) -> Result<Probe, EventLogError> {
    probe_inner(log).map_err(|source| index_error(log, source))
}

fn probe_inner(log: &Path) -> io::Result<Probe> {
    let history = regular_file(log)?;
    let index_path = log.with_file_name(INDEX);
    let index_meta = regular_file(&index_path)?;
    let pending_path = log.with_file_name(INTENT);
    let pending = match regular_file(&pending_path) {
        Ok(meta) => Some(meta),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let stamp = (|| {
        Some(Stamp {
            history: attributes(log, &history)?.identity,
            index: attributes(&index_path, &index_meta)?,
            pending: match pending {
                Some(meta) => Some(attributes(&pending_path, &meta)?),
                None => None,
            },
        })
    })();
    Ok(Probe {
        stamp,
        history_len: history.len(),
    })
}

fn regular_file(path: &Path) -> io::Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() {
        return Err(invalid("artifact ownership requires regular files"));
    }
    Ok(meta)
}

#[cfg(unix)]
fn attributes(_path: &Path, meta: &fs::Metadata) -> Option<FileStamp> {
    use std::os::unix::fs::MetadataExt as _;

    Some(FileStamp {
        identity: FileIdentity {
            volume: meta.dev(),
            id: u128::from(meta.ino()),
            generation_time: 0,
        },
        length: meta.len(),
        modified: (meta.mtime(), meta.mtime_nsec()),
        changed: (meta.ctime(), meta.ctime_nsec()),
    })
}

#[cfg(windows)]
fn attributes(path: &Path, meta: &fs::Metadata) -> Option<FileStamp> {
    use std::{mem::size_of, os::windows::io::AsRawHandle as _};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_BASIC_INFO, FILE_ID_INFO, FileBasicInfo, FileIdInfo, GetFileInformationByHandleEx,
    };

    let file = fs::File::open(path).ok()?;
    let mut id = FILE_ID_INFO::default();
    let mut info = FILE_BASIC_INFO::default();
    // SAFETY: each initialized output struct matches its information class
    // and exposes a writable allocation of the indicated size. The open
    // file keeps the queried handle live across both calls.
    let read = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&raw mut id).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        ) != 0
            && GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileBasicInfo,
                (&raw mut info).cast(),
                size_of::<FILE_BASIC_INFO>() as u32,
            ) != 0
    };
    read.then(|| FileStamp {
        identity: FileIdentity {
            volume: id.VolumeSerialNumber,
            id: u128::from_ne_bytes(id.FileId.Identifier),
            generation_time: info.CreationTime,
        },
        length: meta.len(),
        modified: (info.LastWriteTime, 0),
        changed: (info.ChangeTime, 0),
    })
}

/// Full validation on a cold or changed stamp, with no history reads. The
/// returned minimum is the last owner commit's byte boundary. Ordinary
/// owner-free appends can advance the physical length and do not invalidate
/// the stamp; cutting below that committed offset does invalidate it.
pub(crate) fn read_committed(log: &Path) -> Result<(u64, Digests), EventLogError> {
    Journal::load(log, false)
        .map_err(|source| index_error(log, source))?
        .map(|journal| (journal.length, journal.digests()))
        .ok_or_else(|| index_error(log, invalid("missing artifact owner journal")))
}

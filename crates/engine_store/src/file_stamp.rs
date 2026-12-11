//! File identity, byte length and change times for disposable on-disk caches.

use std::{fs, path::Path};

#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub(crate) struct FileStamp {
    pub(crate) identity: FileIdentity,
    pub(crate) length: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub(crate) struct FileIdentity {
    volume: u64,
    id: u128,
    generation_time: i64,
}

#[cfg(unix)]
pub(crate) fn attributes(_path: &Path, meta: &fs::Metadata) -> Option<FileStamp> {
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
pub(crate) fn attributes(path: &Path, meta: &fs::Metadata) -> Option<FileStamp> {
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

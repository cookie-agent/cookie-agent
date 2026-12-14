//! A disposable snapshot of the bulk fold for one settled child. Never an
//! input to opening the child's own log, tree membership or artifact cleanup.
use std::{
    fs,
    io::{self, Read as _, Write},
    path::Path,
};

use cookie_agent_protocol::{HISTORY_FORMAT, SessionId};
use serde::{Deserialize, Serialize};

use super::{CacheSync, SUBAGENTS_DIR, replace_cache_file, tree_load::SavedChild};
use crate::{
    events::{artifact_owners, blobs, state_file::STATE_VERSION},
    file_stamp::{FileStamp, attributes},
};

pub(super) const FILE: &str = "child-recovery.json";
/// Bump for a change to the meaning of the *tree harvest* that does not
/// already bump the projection fold version. Old files simply become misses.
const VERSION: u32 = 1;
pub(super) const LIMIT: usize = 128 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Stamp {
    root: SessionId,
    log: FileStamp,
    // A redo may be pending even if the history bytes have not moved yet.
    owners: artifact_owners::stamp::Stamp,
}

impl Stamp {
    pub(super) fn len(&self) -> u64 {
        self.log.length
    }
}

pub(super) fn stamp(log: &Path) -> Option<Stamp> {
    let children = log.parent()?.parent()?;
    if children.file_name()? != SUBAGENTS_DIR {
        return None;
    }
    let root = children.parent()?.file_name()?.to_str()?.parse().ok()?;
    // state.json already shortens checkpointed opens. Keep that existing
    // source of fold facts separate, even if it first appears during a load.
    if !fs::symlink_metadata(log.with_file_name(super::STATE_FILE))
        .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
    {
        return None;
    }
    let meta = fs::symlink_metadata(log).ok()?;
    if !meta.is_file() {
        return None;
    }
    Some(Stamp {
        root,
        log: attributes(log, &meta)?,
        owners: artifact_owners::stamp::probe(log).ok()?.stamp?,
    })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record<S, C> {
    version: u32,
    history_format: u32,
    fold_version: u32,
    id: SessionId,
    stamp: S,
    child: C,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame<T> {
    record: T,
    sha256: String,
}

struct Capped(Vec<u8>);
impl Write for Capped {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > LIMIT - self.0.len() {
            return Err(io::Error::other(
                "child recovery snapshot exceeds its limit",
            ));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encode(value: &impl Serialize) -> Option<Vec<u8>> {
    let mut bytes = Capped(Vec::new());
    serde_json::to_writer(&mut bytes, value).ok()?;
    Some(bytes.0)
}

pub(super) fn load(log: &Path, id: SessionId, expected: &Stamp) -> Option<SavedChild> {
    let path = log.with_file_name(FILE);
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > LIMIT as u64 {
        return None;
    }
    let file = open_regular(&path)?;
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(LIMIT as u64 + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() > LIMIT {
        return None;
    }
    let frame: Frame<String> = serde_json::from_slice(&bytes).ok()?;
    if blobs::digest(frame.record.as_bytes()) != frame.sha256 {
        return None;
    }
    let r: Record<Stamp, SavedChild> = serde_json::from_str(&frame.record).ok()?;
    (r.id == id
        && r.version == VERSION
        && cookie_agent_protocol::is_current_history_format(r.history_format)
        && r.fold_version == STATE_VERSION
        && r.stamp == *expected
        && r.child.valid_for(id)
        && r.child.blobs.matches(log))
    .then_some(r.child)
}

/// Kept only until the owning tree can publish a backfilled entry. Encoding
/// here gives the tree an exact byte budget without holding log projections.
#[derive(Debug)]
pub(super) struct Prepared {
    bytes: Box<[u8]>,
    blobs: BlobProof,
}

impl Prepared {
    pub(super) fn len(&self) -> usize {
        self.bytes.len()
    }
}

pub(super) fn prepare(id: SessionId, expected: &Stamp, child: SavedChild) -> Option<Prepared> {
    let bytes = encode(&Record {
        version: VERSION,
        history_format: HISTORY_FORMAT,
        fold_version: STATE_VERSION,
        id,
        stamp: expected,
        child: &child,
    })?;
    let frame = Frame {
        sha256: blobs::digest(&bytes),
        record: std::str::from_utf8(&bytes).ok()?,
    };
    Some(Prepared {
        bytes: encode(&frame)?.into_boxed_slice(),
        blobs: child.blobs,
    })
}

pub(super) fn save_prepared(log: &Path, expected: &Stamp, prepared: &Prepared) -> bool {
    prepared.blobs.matches(log)
        && stamp(log).as_ref() == Some(expected)
        && replace_cache_file(
            &log.with_file_name(FILE),
            &prepared.bytes,
            CacheSync::Atomic,
        )
        .is_ok()
}

fn open_regular(path: &Path) -> Option<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    Some(file)
}

/// Only out-of-line values actually restored by the reader (or emitted by
/// the writer) affect this fold. Ordinary tool artifact references do not.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub(super) struct BlobProof(std::collections::BTreeMap<String, FileStamp>);

impl BlobProof {
    const NAMES: usize = 64;
    const BYTES: u64 = 4 * 1024 * 1024;

    /// Verify the content address once before publishing. Never hash history,
    /// and never read a blob body on a cache hit. Stop on any uncertainty.
    pub(super) fn capture(log: &Path, digests: Vec<String>) -> Option<Self> {
        use sha2::{Digest as _, Sha256};
        if digests.len() > Self::NAMES {
            return None;
        }
        let dir = blobs::tree_blob_dir(log);
        let mut budget = Self::BYTES;
        let mut proof = std::collections::BTreeMap::new();
        for digest in digests {
            if !blobs::is_digest(&digest) {
                return None;
            }
            let path = dir.join(&digest);
            let stamp = blob_stamp(&path)?;
            budget = budget.checked_sub(stamp.length)?;
            let mut hash = Sha256::new();
            let size =
                io::copy(&mut open_regular(&path)?.take(stamp.length + 1), &mut hash).ok()?;
            if size != stamp.length
                || format!("{:x}", hash.finalize()) != digest
                || blob_stamp(&path)? != stamp
            {
                return None;
            }
            proof.insert(digest, stamp);
        }
        Some(Self(proof))
    }

    pub(super) fn matches(&self, log: &Path) -> bool {
        if self.0.len() > Self::NAMES {
            return false;
        }
        let dir = blobs::tree_blob_dir(log);
        self.0.iter().all(|(digest, expected)| {
            blobs::is_digest(digest) && blob_stamp(&dir.join(digest)).as_ref() == Some(expected)
        })
    }
}

fn blob_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    attributes(path, &meta)
}

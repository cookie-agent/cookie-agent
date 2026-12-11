//! A sparse exception to flattening immutable manifest edges at event append:
//! a textual URI can name a digest before its bytes have been published. The
//! owner still retains the name. Keep those names in a durable, bounded file
//! so a sweep can also retain their *current* dependencies, without walking
//! historical records or re-reading every already expanded manifest.

use std::{ffi::OsStr, fs, io, path::Path};

use cookie_agent_models::secure_store::SecureDirectory;

use super::{Digests, ManifestGraph, blobs, invalid};

const NAME: &str = "artifact-unresolved.json";
const LOCK: &str = "artifact-unresolved.lock";
const MAX_NAMES: usize = 4096;
const MAX_BYTES: u64 = (MAX_NAMES as u64) * 68 + 128;
const MAX_LATE_EDGES: usize = 16_384;
pub(crate) const SEAL: &str = "artifact-ownership.sealed";

/// A null payload parks deletion if we cannot account for all the late names
/// within our bound. Event publication can continue; it never clears the park.
type Pending = Option<Digests>;

fn open(root: &Path) -> io::Result<SecureDirectory> {
    if !root.symlink_metadata()?.is_dir() {
        return Err(invalid(
            "invalid tree directory for unresolved artifact ownership",
        ));
    }
    SecureDirectory::open(root).map_err(io::Error::other)
}

fn load(tree: &SecureDirectory) -> io::Result<Option<Pending>> {
    let Some(bytes) = tree.read(NAME, MAX_BYTES).map_err(io::Error::other)? else {
        return Ok(None);
    };
    let Some(split) = bytes.iter().position(|byte| *byte == b'\n') else {
        return Err(invalid("invalid unresolved artifact ownership record"));
    };
    let (digest, body) = (&bytes[..split], &bytes[split + 1..]);
    if blobs::digest(body).as_bytes() != digest {
        return Err(invalid("invalid unresolved artifact ownership checksum"));
    }
    let pending: Pending = serde_json::from_slice(body)?;
    if pending.as_ref().is_some_and(|digests| {
        digests.len() > MAX_NAMES || !digests.iter().all(|digest| blobs::is_digest(digest))
    }) {
        return Err(invalid("invalid unresolved artifact owner digest set"));
    }
    Ok(Some(pending))
}

pub(crate) fn initialize_unresolved(root: &Path) -> io::Result<()> {
    update(root, Some(&Digests::new()))
}

pub(crate) fn record_unresolved(root: &Path, missing: &Digests) -> io::Result<()> {
    if missing.is_empty() {
        return Ok(());
    }
    update(root, Some(missing))
}

fn update(root: &Path, missing: Option<&Digests>) -> io::Result<()> {
    let tree = open(root)?;
    // Multiple member slots can publish at once. Only rare writers of a
    // dangling name take this per-tree lock, before committing their owner.
    let lock = tree.lock(LOCK).map_err(io::Error::other)?;
    let old = load(&tree)?;
    if old.is_none() && root.join(SEAL).try_exists()? {
        return Err(invalid("missing unresolved artifact ownership record"));
    }
    let updated = match (&old, missing) {
        (Some(None), _) => return Ok(()),
        (_, None) => None,
        (Some(Some(digests)), Some(missing)) if missing.is_subset(digests) => return Ok(()),
        (Some(Some(digests)), Some(missing)) => {
            let together = digests
                .union(missing)
                .take(MAX_NAMES + 1)
                .cloned()
                .collect::<Digests>();
            (together.len() <= MAX_NAMES).then_some(together)
        }
        (None, Some(missing)) => (missing.len() <= MAX_NAMES).then(|| missing.clone()),
    };
    let body = serde_json::to_vec(&updated)?;
    let mut bytes = blobs::digest(&body).into_bytes();
    bytes.push(b'\n');
    bytes.extend(body);
    lock.atomic_replace(NAME, &bytes).map_err(io::Error::other)
}

pub(crate) fn is_unresolved_scaffold_entry(name: &OsStr, is_file: bool) -> bool {
    is_file && (name == NAME || name == LOCK)
}

/// A buffered root may have published a child first. Union that scaffold's
/// late names with the staged root's before revealing the root's event log.
/// Never move the staged ledger over the scaffold's more recent ledger.
pub(crate) fn merge_staged_unresolved(staged: &Path, final_dir: &Path) -> io::Result<()> {
    let Some(pending) = load(&open(staged)?)? else {
        return Ok(());
    };
    update(final_dir, pending.as_ref())?;
    fs::remove_file(staged.join(NAME))?;
    match fs::remove_file(staged.join(LOCK)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn required(root: &Path) -> io::Result<Pending> {
    load(&open(root)?)?.ok_or_else(|| invalid("missing unresolved artifact ownership record"))
}

pub(crate) fn validate_unresolved(root: &Path) -> io::Result<()> {
    required(root).map(drop)
}

/// Called once while preparing a tree's cleanup batch, under the same
/// publication coordination as the final unlink. Only still-owned late
/// names and the manifests those names now reach are inspected.
pub(crate) fn resolve_late_manifests(
    root: &Path,
    is_live: impl Fn(&str) -> bool,
) -> io::Result<Digests> {
    let pending = required(root)?
        .ok_or_else(|| invalid("too many unresolved artifact owners; deletion is paused"))?;
    let mut extra: Digests = pending
        .into_iter()
        .filter(|digest| is_live(digest))
        .collect();
    let blob_dir = root.join(blobs::BLOBS_DIR);
    let mut graph = ManifestGraph::new(&blob_dir);
    graph.expand_bounded(&mut extra, MAX_LATE_EDGES)?;
    Ok(extra)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artifact_ownership_retains_late_manifest_children_and_checks_ledger_integrity() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let dir = root.join(blobs::BLOBS_DIR);
        fs::create_dir(&dir).unwrap();
        let child = blobs::digest(b"child");
        let bytes = format!(r#"{{"ref":"artifact://sha256/{child}"}}"#);
        let digest = blobs::digest(bytes.as_bytes());
        super::super::expand_and_track(&dir, &mut Digests::from([digest.clone()])).unwrap();
        assert_eq!(
            resolve_late_manifests(root, |_| true).unwrap(),
            Digests::from([digest.clone()])
        );
        fs::write(dir.join(&digest), bytes).unwrap();
        fs::write(dir.join(&child), b"child").unwrap();
        assert_eq!(
            resolve_late_manifests(root, |name| name == digest).unwrap(),
            Digests::from([digest, child])
        );
        assert!(resolve_late_manifests(root, |_| false).unwrap().is_empty());
        fs::write(root.join(NAME), b"invalid\n[]").unwrap();
        assert!(resolve_late_manifests(root, |_| true).is_err());
    }
}

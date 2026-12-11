//! Client uploads into a session tree's artifact store, reads of any
//! artifact of a tree, and the leases that keep a finished upload until an
//! input references it (`docs/site/specs/compatibility-v1.md` section 11.3).
//!
//! An upload in progress streams into a private temporary file of its
//! tree's store, hashing as it goes, and belongs to the connection that
//! began it. Finishing it checks the digest, recognizes the content, and
//! publishes the blob under its digest with a lease of [`UPLOAD_LEASE`].
//!
//! Publication/admission holds the tree's read gate through the durable
//! handoff. Collection takes the write gate without waiting, then the
//! tree's upload lease lock, then the store mutation guard. Finishing an
//! upload records a durable candidate before publishing, while holding the
//! lease lock through installation of its one-hour lease. After restart,
//! a candidate is still discoverable but its dead operation's lease is not.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::File,
    io::{Read as _, Seek as _, SeekFrom, Write as _},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use cookie_agent_protocol::{
    ARTIFACT_CHUNK_BYTES, ArtifactRef, ArtifactUploadFinishResult, ImageSize, SessionId, UploadId,
    UserContent,
};
use cookie_agent_runtime_api::media::{
    self as runtime_media, MAX_VIDEO_ATTACHMENT_BYTES, UploadRejection,
};
use sha2::{Digest as _, Sha256};

use crate::runtime::{
    Engine, EngineError, Inner,
    artifacts::{ArtifactStore, is_digest_name_common},
    blocking_io,
};

/// How long a finished upload no event references is kept.
pub(crate) const UPLOAD_LEASE: Duration = Duration::from_secs(60 * 60);
const LEASES_PER_PAGE: usize = 64;
/// The most uploads one connection may have in progress. Each holds a
/// temporary file, never its bytes in memory.
pub const MAX_UPLOADS_PER_CONNECTION: usize = 8;

/// Why an upload, a read, or an input's media was refused. The server
/// answers each with its registry code.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum MediaError {
    #[error("no upload of this connection has that ID")]
    UploadNotFound,
    #[error("a chunk at offset {offset}, but the upload holds {expected_offset} bytes")]
    OffsetMismatch { offset: u64, expected_offset: u64 },
    #[error("the upload began with {byte_length} bytes and would hold {received}")]
    SizeMismatch { byte_length: u64, received: u64 },
    #[error("the connection already has {max_uploads} uploads in progress")]
    TooManyUploads { max_uploads: usize },
    #[error("the uploaded bytes hash to {actual}")]
    DigestMismatch { actual: String },
    #[error("content of type {media_type} cannot be attached: {reason}")]
    TypeUnsupported { media_type: String, reason: String },
    #[error("{byte_length} bytes{}; the limit is {max_bytes} bytes{}", .width.zip(*.height).map(|(width, height)| format!(" ({width}×{height})")).unwrap_or_default(), .max_dimension.map(|side| format!(", {side} pixels a side")).unwrap_or_default())]
    TooLarge {
        kind: String,
        byte_length: u64,
        max_bytes: u64,
        width: Option<u32>,
        height: Option<u32>,
        max_dimension: Option<u32>,
        max_pixels: Option<u64>,
    },
    #[error("artifact {sha256} is not in the session tree's store: {reason}")]
    ArtifactNotFound { sha256: String, reason: String },
    #[error("{0}")]
    InvalidRequest(String),
}

impl From<MediaError> for EngineError {
    fn from(error: MediaError) -> Self {
        Self::Media(error)
    }
}

/// The engine's uploads in progress and its per-tree leases.
#[derive(Debug, Default)]
pub(crate) struct UploadState {
    in_progress: Mutex<HashMap<UploadId, InProgress>>,
    leases: Mutex<LeaseRegistry>,
}

#[derive(Debug, Default)]
struct LeaseRegistry {
    roots: BTreeMap<SessionId, Arc<Mutex<Leases>>>,
    scan_after: Option<SessionId>,
}

/// Immutable identity is outside the upload lock so deleting a tree need not
/// wait on a chunk or a finisher while holding the store mutation guard.
#[derive(Debug)]
struct InProgress {
    connection: u64,
    tree: SessionId,
    upload: Arc<Mutex<Upload>>,
}

#[derive(Debug, Default)]
pub(crate) struct Leases {
    expiry: HashMap<String, Instant>,
    deadlines: BTreeSet<(Instant, String)>,
}

impl UploadState {
    pub(crate) fn lease_state(&self, tree: SessionId) -> Arc<Mutex<Leases>> {
        let mut states = self.leases.lock().unwrap_or_else(|p| p.into_inner());
        Arc::clone(states.roots.entry(tree).or_default())
    }

    /// Removes an unused empty slot without allowing two locks for one tree.
    pub(crate) fn prune_lease_state(&self, tree: SessionId, state: &Arc<Mutex<Leases>>) {
        let mut states = self.leases.lock().unwrap_or_else(|p| p.into_inner());
        if Arc::strong_count(state) == 2
            && state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .expiry
                .is_empty()
        {
            states.roots.remove(&tree);
        }
    }

    /// An owned digest can lose its candidate marker before its upload lease
    /// expires. Age out such leases too, independently of disk discovery, in
    /// bounded pages so an idle janitor pass need not visit every active tree.
    fn expire_upload_leases(&self, now: Instant) {
        use std::ops::Bound::{Excluded, Unbounded};

        const LEASE_ROOTS_PER_PASS: usize = 64;
        let page = {
            let mut states = self.leases.lock().unwrap_or_else(|p| p.into_inner());
            let after = states.scan_after.map_or(Unbounded, Excluded);
            let page = states
                .roots
                .range((after, Unbounded))
                .take(LEASE_ROOTS_PER_PASS)
                .map(|(&tree, state)| (tree, Arc::clone(state)))
                .collect::<Vec<_>>();
            states.scan_after = page
                .last()
                .filter(|_| page.len() == LEASE_ROOTS_PER_PASS)
                .map(|(tree, _)| *tree);
            page
        };
        for (tree, state) in page {
            let Ok(mut leases) = state.try_lock() else {
                continue;
            };
            leases.expire(now, LEASES_PER_PAGE);
            drop(leases);
            self.prune_lease_state(tree, &state);
        }
    }

    /// Drops private upload handles before deleting a tree, while holding its
    /// lease lock. A late finisher cannot republish into the deleted tree.
    pub(crate) fn forget_uploads(&self, tree: SessionId) {
        self.in_progress
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|_, upload| upload.tree != tree);
    }
}

impl Leases {
    /// Call only after root deletion committed. A failed deletion must not
    /// revoke the leases on a tree that still exists.
    pub(crate) fn clear(&mut self) {
        self.expiry.clear();
        self.deadlines.clear();
    }

    fn lease(&mut self, digest: String, until: Instant) {
        if let Some(previous) = self.expiry.get(&digest).copied() {
            if previous >= until {
                return;
            }
            self.deadlines.remove(&(previous, digest.clone()));
        }
        self.expiry.insert(digest.clone(), until);
        self.deadlines.insert((until, digest));
    }

    fn expire(&mut self, now: Instant, limit: usize) {
        for _ in 0..limit {
            if self.deadlines.first().is_none_or(|(when, _)| *when > now) {
                break;
            }
            let (_, digest) = self.deadlines.pop_first().expect("the next lease was due");
            self.expiry.remove(&digest);
        }
    }
}

#[derive(Debug)]
struct Upload {
    tree: SessionId,
    store: Arc<ArtifactStore>,
    temporary: String,
    file: File,
    byte_length: u64,
    received: u64,
    hasher: Sha256,
    filename: Option<String>,
    kind: cookie_agent_protocol::UploadKind,
    published: bool,
}

impl Drop for Upload {
    fn drop(&mut self) {
        if !self.published {
            self.store.discard_capture(&self.temporary);
        }
    }
}

/// A tree's blobs stay put until admission has committed its event (or
/// abandoned the request). This also holds any transitive manifest files
/// and avoids a manifest traversal in admission merely to enumerate pins.
#[must_use = "the artifacts are held only while the pin lives"]
pub(crate) struct PinnedArtifacts {
    _publication: tokio::sync::OwnedRwLockReadGuard<()>,
}

impl Engine {
    /// Starts an upload of `byte_length` bytes into the store of `session`'s
    /// tree for `connection`.
    pub async fn begin_upload(
        &self,
        connection: u64,
        session: SessionId,
        byte_length: u64,
        filename: Option<String>,
    ) -> Result<UploadId, EngineError> {
        self.begin_upload_of_kind(
            connection,
            session,
            byte_length,
            filename,
            cookie_agent_protocol::UploadKind::Media,
        )
        .await
    }

    /// [`Self::begin_upload`] of an upload of `kind`: a `file` upload is any
    /// file, stored as `application/octet-stream`.
    pub async fn begin_upload_of_kind(
        &self,
        connection: u64,
        session: SessionId,
        byte_length: u64,
        filename: Option<String>,
        kind: cookie_agent_protocol::UploadKind,
    ) -> Result<UploadId, EngineError> {
        if byte_length == 0 {
            return Err(
                MediaError::InvalidRequest("an upload has at least one byte".into()).into(),
            );
        }
        if byte_length > MAX_VIDEO_ATTACHMENT_BYTES {
            return Err(MediaError::TooLarge {
                kind: "file".into(),
                byte_length,
                max_bytes: MAX_VIDEO_ATTACHMENT_BYTES,
                width: None,
                height: None,
                max_dimension: None,
                max_pixels: None,
            }
            .into());
        }
        if let Some(filename) = &filename {
            let reference = ArtifactRef {
                sha256: "0".repeat(64),
                byte_length,
                media_type: "application/octet-stream".into(),
                filename: Some(filename.clone()),
                folder: None,
            };
            reference
                .validate()
                .map_err(|error| MediaError::InvalidRequest(error.to_string()))?;
        }
        self.inner.store.get(session)?;
        self.ensure_session_owned(session)?;
        let tree = self.inner.artifacts.tree_for(session);
        let publishing = self.inner.artifacts.hold(session).await;
        let inner = Arc::clone(&self.inner);
        let upload = blocking_io::run(move || {
            let _publishing = publishing;
            let namespace = inner.artifacts.namespace(tree);
            let _namespace = namespace.lock().unwrap_or_else(|p| p.into_inner());
            // Publish the root too when starting in a buffered child. The
            // daemon must own the tree before any finished upload can lease it.
            inner.store.persist_buffered_session(tree)?;
            if tree != session {
                inner.store.persist_buffered_session(session)?;
            }
            let store = inner.artifacts.write_store(tree)?;
            let temporary = format!(".upload-{}.tmp", uuid::Uuid::now_v7());
            let file = store.create_upload_file(&temporary)?;
            Ok::<_, EngineError>(Upload {
                tree,
                store,
                temporary,
                file,
                byte_length,
                received: 0,
                hasher: Sha256::new(),
                filename,
                kind,
                published: false,
            })
        })
        .await
        .map_err(|error| EngineError::ToolFailed(error.to_string()))??;
        // Do not register from the blocking closure: if the request is
        // cancelled while that closure runs, the returned Upload drops and
        // removes its temporary file without adding a connection entry.
        let mut in_progress = self
            .inner
            .uploads
            .in_progress
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let held = in_progress
            .values()
            .filter(|held| held.connection == connection)
            .count();
        if held >= MAX_UPLOADS_PER_CONNECTION {
            return Err(MediaError::TooManyUploads {
                max_uploads: MAX_UPLOADS_PER_CONNECTION,
            }
            .into());
        }
        let id = UploadId::new(format!("upl_{}", uuid::Uuid::now_v7().simple()))
            .expect("a UUID makes a valid upload ID");
        in_progress.insert(
            id.clone(),
            InProgress {
                connection,
                tree,
                upload: Arc::new(Mutex::new(upload)),
            },
        );
        Ok(id)
    }

    /// Appends `data` at `offset`, which must be exactly the bytes the
    /// upload holds so far.
    pub async fn upload_chunk(
        &self,
        connection: u64,
        upload: &UploadId,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<(), EngineError> {
        if data.is_empty() || data.len() as u64 > ARTIFACT_CHUNK_BYTES {
            return Err(MediaError::InvalidRequest(format!(
                "a chunk carries 1 to {ARTIFACT_CHUNK_BYTES} bytes"
            ))
            .into());
        }
        let (_, upload) = self.connection_upload(connection, upload)?;
        blocking_io::run(move || {
            let mut upload = upload
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if offset != upload.received {
                return Err(MediaError::OffsetMismatch {
                    offset,
                    expected_offset: upload.received,
                }
                .into());
            }
            let received = upload.received + data.len() as u64;
            if received > upload.byte_length {
                return Err(MediaError::SizeMismatch {
                    byte_length: upload.byte_length,
                    received,
                }
                .into());
            }
            upload.file.write_all(&data).map_err(EngineError::from)?;
            upload.hasher.update(&data);
            upload.received = received;
            Ok(())
        })
        .await
        .map_err(|error| EngineError::ToolFailed(error.to_string()))?
    }

    /// Checks the upload's digest, recognizes and validates its content as a
    /// tool attachment is validated, and stores it under a lease. An upload
    /// that is not complete stays in progress; one whose digest or content
    /// is refused is dropped.
    pub async fn finish_upload(
        &self,
        connection: u64,
        id: &UploadId,
        sha256: &str,
    ) -> Result<ArtifactUploadFinishResult, EngineError> {
        let (tree, upload) = self.connection_upload(connection, id)?;
        let publishing = self.inner.artifacts.publication(tree).read_owned().await;
        let expected = sha256.to_owned();
        let inner = Arc::clone(&self.inner);
        let id = id.clone();
        blocking_io::run(move || {
            let _publishing = publishing;
            finish(&inner, &upload, &id, &expected, Instant::now())
        })
        .await
        .map_err(|error| EngineError::ToolFailed(error.to_string()))?
    }

    /// Drops one of `connection`'s uploads in progress.
    pub fn cancel_upload(&self, connection: u64, upload: &UploadId) -> Result<(), EngineError> {
        let mut in_progress = self
            .inner
            .uploads
            .in_progress
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match in_progress.get(upload) {
            Some(held) if held.connection == connection => {
                in_progress.remove(upload);
                Ok(())
            }
            _ => Err(MediaError::UploadNotFound.into()),
        }
    }

    /// Drops every upload `connection` has in progress, when it closes.
    pub fn drop_connection_uploads(&self, connection: u64) {
        let dropped = {
            let mut in_progress = self
                .inner
                .uploads
                .in_progress
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let ids = in_progress
                .iter()
                .filter(|(_, held)| held.connection == connection)
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>();
            ids.into_iter()
                .filter_map(|id| in_progress.remove(&id))
                .collect::<Vec<_>>()
        };
        // Each upload's temporary file goes with its last reference.
        drop(dropped);
    }

    /// Up to `length` bytes from `offset` of artifact `sha256` in the store
    /// of `session`'s tree, its length, and the media type its content is
    /// recognized as.
    pub async fn read_artifact_range(
        &self,
        session: SessionId,
        sha256: &str,
        path: Option<&str>,
        offset: u64,
        length: u64,
    ) -> Result<(Vec<u8>, u64, String), EngineError> {
        if !is_digest_name_common(sha256) {
            return Err(
                MediaError::InvalidRequest("a digest is 64 lowercase hex digits".into()).into(),
            );
        }
        if length == 0 || length > ARTIFACT_CHUNK_BYTES {
            return Err(MediaError::InvalidRequest(format!(
                "a read is 1 to {ARTIFACT_CHUNK_BYTES} bytes"
            ))
            .into());
        }
        self.inner.store.get(session)?;
        let hold = self.inner.artifacts.hold(session).await;
        let artifacts = Arc::clone(&self.inner.artifacts);
        let digest = sha256.to_owned();
        let wanted = path.map(str::to_owned);
        let read = blocking_io::run(move || {
            let _hold = hold;
            let Some(store) = artifacts.read_store(session)? else {
                return Ok(None);
            };
            // A folder reads as the file `path` names, or its main file.
            let (digest, folder_type) = match super::read_folder_manifest(&store, &digest) {
                Ok(Some(manifest)) => {
                    let entry = match &wanted {
                        Some(path) => manifest.entry(path).ok_or_else(|| {
                            std::io::Error::new(
                                std::io::ErrorKind::InvalidInput,
                                format!("the folder has no file {path:?}"),
                            )
                        })?,
                        None => manifest.main_entry(),
                    };
                    (entry.sha256.clone(), Some(entry.media_type.clone()))
                }
                Ok(None) if wanted.is_some() => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "a path names a file of a folder, and this artifact is a file",
                    ));
                }
                Ok(None) => (digest, None),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error),
            };
            match store.read_range(&digest, offset, length) {
                Ok(range) => Ok(Some((range, folder_type))),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error),
            }
        })
        .await
        .map_err(|error| EngineError::ToolFailed(error.to_string()))?;
        let not_found = |reason: &str| MediaError::ArtifactNotFound {
            sha256: sha256.to_owned(),
            reason: reason.to_owned(),
        };
        let (range, folder_type) = match read {
            Ok(Some(read)) => read,
            Ok(None) => return Err(not_found("missing").into()),
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
                return Err(not_found("its stored copy is damaged").into());
            }
            Err(error) if error.kind() == std::io::ErrorKind::InvalidInput => {
                return Err(MediaError::InvalidRequest(error.to_string()).into());
            }
            Err(error) => return Err(error.into()),
        };
        if offset > range.total_bytes {
            return Err(MediaError::InvalidRequest(format!(
                "offset {offset} is past the artifact's {} bytes",
                range.total_bytes
            ))
            .into());
        }
        let media_type = folder_type
            .unwrap_or_else(|| content_media_type(&range.head, range.total_bytes).to_owned());
        Ok((range.data, range.total_bytes, media_type))
    }

    /// The manifest of artifact `sha256` of `session`'s tree when it is a
    /// folder, for the tools.
    pub(crate) async fn folder_manifest_of(
        &self,
        session: SessionId,
        sha256: &str,
    ) -> Result<Option<cookie_agent_protocol::FolderManifest>, crate::ToolError> {
        let artifacts = Arc::clone(&self.inner.artifacts);
        let digest = sha256.to_owned();
        blocking_io::run(move || {
            let Some(store) = artifacts.read_store(session)? else {
                return Ok(None);
            };
            match super::read_folder_manifest(&store, &digest) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                read => read,
            }
        })
        .await
        .map_err(|error| crate::ToolError::execution(error.to_string()))?
        .map_err(|error: std::io::Error| crate::ToolError::execution(error.to_string()))
    }

    /// The manifest of folder artifact `sha256` in the store of `session`'s
    /// tree (`artifact.manifest`).
    pub async fn artifact_manifest(
        &self,
        session: SessionId,
        sha256: &str,
    ) -> Result<cookie_agent_protocol::FolderManifest, EngineError> {
        if !is_digest_name_common(sha256) {
            return Err(
                MediaError::InvalidRequest("a digest is 64 lowercase hex digits".into()).into(),
            );
        }
        self.inner.store.get(session)?;
        let artifacts = Arc::clone(&self.inner.artifacts);
        let digest = sha256.to_owned();
        let read = blocking_io::run(move || {
            let Some(store) = artifacts.read_store(session)? else {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "artifact missing",
                ));
            };
            super::read_folder_manifest(&store, &digest)
        })
        .await
        .map_err(|error| EngineError::ToolFailed(error.to_string()))?;
        let not_found = |reason: &str| MediaError::ArtifactNotFound {
            sha256: sha256.to_owned(),
            reason: reason.to_owned(),
        };
        match read {
            Ok(Some(manifest)) => Ok(manifest),
            Ok(None) => Err(MediaError::InvalidRequest(
                "the artifact is a file, not a folder".into(),
            )
            .into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Err(not_found("missing").into())
            }
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
                Err(not_found("its stored copy is damaged").into())
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Finds persisted candidates without consulting session logs or residency.
    /// A busy or uncertified tree does not prevent other trees from collecting.
    /// This only collects content-addressed blobs, not private partial uploads
    /// that never got far enough to have a digest candidate.
    pub(crate) fn sweep_artifact_candidates(&self, now: Instant) {
        const DISCOVERY_LIMIT: usize = 256;
        self.inner.uploads.expire_upload_leases(now);
        let roots = match self
            .inner
            .store
            .discover_artifact_candidate_roots(DISCOVERY_LIMIT)
        {
            Ok(roots) => roots,
            Err(error) => {
                eprintln!("artifact candidate discovery failed: {error}");
                return;
            }
        };
        for tree in roots {
            self.reap_tree_artifacts(tree, now);
        }
    }

    pub(crate) fn reap_tree_artifacts(&self, tree: SessionId, now: Instant) {
        self.reap_tree_artifacts_with_lease_limit(tree, now, 4096);
    }

    pub(in crate::runtime) fn reap_tree_artifacts_with_lease_limit(
        &self,
        tree: SessionId,
        now: Instant,
        lease_graph_limit: usize,
    ) {
        const REAP_LIMIT: usize = 64;
        let Ok(_publication) = self.inner.artifacts.publication(tree).try_write_owned() else {
            return;
        };
        let state = self.inner.uploads.lease_state(tree);
        let Ok(mut leases) = state.try_lock() else {
            return;
        };
        leases.expire(now, LEASES_PER_PAGE);
        if leases.expiry.len() > lease_graph_limit {
            return;
        }
        // A finished upload can itself be a manifest (even as a generic
        // file). Keep its children for the lease as well. Fail closed when
        // this bounded batch cannot establish the complete temporary set.
        let mut held = self.inner.background.finished_artifacts(tree);
        held.extend(leases.expiry.keys().cloned());
        if !held.is_empty()
            && let Err(error) = crate::events::expand_artifact_lease_manifests(
                &self.inner.store.root_dir(tree).join(super::ARTIFACTS_DIR),
                &mut held,
                lease_graph_limit,
            )
        {
            eprintln!("artifact collection of tree {tree} deferred by temporary owners: {error}");
            return;
        }
        let cached = self.inner.artifacts.cached_tree_store(tree);
        let mut invalidated = Vec::new();
        let removed = self
            .inner
            .store
            .reap_artifact_candidates(tree, REAP_LIMIT, |digest| {
                if held.contains(digest) {
                    return true;
                }
                if let Some(store) = &cached {
                    store.evict(digest);
                    invalidated.push(digest.to_owned());
                }
                false
            });
        if let Some(store) = cached {
            for digest in invalidated {
                store.evict(&digest);
            }
        }
        drop(leases);
        self.inner.uploads.prune_lease_state(tree, &state);
        match removed {
            Ok(_)
            | Err(
                crate::session::SessionError::Missing(_)
                | crate::session::SessionError::SessionLocked(_)
                | crate::session::SessionError::TreeBusy(_)
                | crate::session::SessionError::TreeContended(_),
            ) => {}
            Err(error) => eprintln!("artifact collection of tree {tree} deferred: {error}"),
        }
    }

    #[cfg(test)]
    pub(crate) fn pin_input_artifacts(
        &self,
        session: SessionId,
        artifacts: &[&ArtifactRef],
    ) -> Result<PinnedArtifacts, EngineError> {
        let pin = self
            .inner
            .artifacts
            .try_publication(self.inner.artifacts.tree_for(session))?;
        self.check_input_artifacts(session, artifacts)?;
        Ok(PinnedArtifacts { _publication: pin })
    }

    fn check_input_artifacts(
        &self,
        session: SessionId,
        artifacts: &[&ArtifactRef],
    ) -> Result<(), EngineError> {
        if artifacts.is_empty() {
            return Ok(());
        }
        let store = self.inner.artifacts.read_store(session)?;
        for artifact in artifacts {
            let stored = match &store {
                Some(store) => store.holds(&artifact.sha256, artifact.byte_length)?,
                None => false,
            };
            if !stored {
                return Err(MediaError::ArtifactNotFound {
                    sha256: artifact.sha256.clone(),
                    reason: format!("no blob of {} bytes", artifact.byte_length),
                }
                .into());
            }
        }
        Ok(())
    }

    /// Admits the file parts of `content`, an input to a run (section
    /// 11.4): each names an artifact of the tree's store whose content is
    /// what the part says, held to the daemon-wide upload checks. Whether a
    /// model gets a file's bytes is decided for each request
    /// (`docs/site/specs/attachment-handling.md` question Q2b): media the
    /// request's model does not take, or more of a kind than it takes,
    /// reach it as their label. The artifacts stay pinned for as long as the
    /// result lives, which the caller keeps until the event naming them is
    /// written.
    pub(crate) async fn admit_input_media(
        &self,
        session: SessionId,
        content: &UserContent,
    ) -> Result<PinnedArtifacts, EngineError> {
        let files = content.files().collect::<Vec<_>>();
        for artifact in &files {
            artifact
                .validate()
                .map_err(|error| MediaError::InvalidRequest(error.to_string()))?;
        }
        let pinned = PinnedArtifacts {
            _publication: self.inner.artifacts.hold(session).await,
        };
        self.check_input_artifacts(session, &files)?;
        let artifacts = Arc::clone(&self.inner.artifacts);
        let owned = files.into_iter().cloned().collect::<Vec<_>>();
        blocking_io::run(move || {
            for artifact in &owned {
                check_stored_media(&artifacts, session, artifact)?;
            }
            Ok::<_, EngineError>(())
        })
        .await
        .map_err(|error| EngineError::ToolFailed(error.to_string()))??;
        Ok(pinned)
    }

    /// Finishes `id` as of `now`, for tests that move the clock.
    #[cfg(test)]
    pub(crate) fn finish_upload_at(
        &self,
        connection: u64,
        id: &UploadId,
        sha256: &str,
        now: Instant,
    ) -> Result<ArtifactUploadFinishResult, EngineError> {
        let (tree, upload) = self.connection_upload(connection, id)?;
        let _publishing = self.inner.artifacts.try_publication(tree)?;
        finish(&self.inner, &upload, id, sha256, now)
    }

    fn connection_upload(
        &self,
        connection: u64,
        id: &UploadId,
    ) -> Result<(SessionId, Arc<Mutex<Upload>>), EngineError> {
        self.inner
            .uploads
            .in_progress
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(id)
            .filter(|held| held.connection == connection)
            .map(|held| (held.tree, Arc::clone(&held.upload)))
            .ok_or_else(|| MediaError::UploadNotFound.into())
    }
}

/// The body of [`Engine::finish_upload`], on a blocking thread.
fn finish(
    inner: &Inner,
    upload: &Mutex<Upload>,
    id: &UploadId,
    expected: &str,
    now: Instant,
) -> Result<ArtifactUploadFinishResult, EngineError> {
    let mut upload = upload
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if upload.received != upload.byte_length {
        return Err(MediaError::SizeMismatch {
            byte_length: upload.byte_length,
            received: upload.received,
        }
        .into());
    }
    // From here the upload ends whatever happens: refused content is not
    // retried, and stored content is no longer in progress.
    if inner
        .uploads
        .in_progress
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(id)
        .is_none()
    {
        return Err(MediaError::UploadNotFound.into());
    }
    let digest = format!("{:x}", upload.hasher.clone().finalize());
    if digest != expected {
        return Err(MediaError::DigestMismatch { actual: digest }.into());
    }
    let mut bytes = Vec::with_capacity(usize::try_from(upload.byte_length).unwrap_or(0));
    upload.file.seek(SeekFrom::Start(0))?;
    upload.file.read_to_end(&mut bytes)?;
    if bytes.len() as u64 != upload.byte_length {
        return Err(MediaError::SizeMismatch {
            byte_length: upload.byte_length,
            received: bytes.len() as u64,
        }
        .into());
    }
    let validated = if upload.kind == cookie_agent_protocol::UploadKind::File {
        // Any file: a model only ever sees its label.
        Ok(runtime_media::ValidatedUpload {
            media_type: cookie_agent_protocol::FILE_UPLOAD_MEDIA_TYPE,
            kind: "file",
            image: None,
        })
    } else {
        runtime_media::validate_upload(&bytes)
    };
    let validated = validated.map_err(|rejection| match rejection {
        UploadRejection::Unrecognized => MediaError::TypeUnsupported {
            media_type: "application/octet-stream".into(),
            reason: "not a recognized image, PDF, audio, video, or text file; upload it \
                         with `kind: file` to attach it as a file"
                .into(),
        },
        UploadRejection::Malformed { media_type } => MediaError::TypeUnsupported {
            media_type: media_type.into(),
            reason: "the content does not parse as one".into(),
        },
        UploadRejection::TooLarge {
            kind,
            byte_length,
            max_bytes,
            image,
        } => MediaError::TooLarge {
            kind: kind.into(),
            byte_length,
            max_bytes,
            width: image.map(|(width, _)| width),
            height: image.map(|(_, height)| height),
            max_dimension: image.map(|_| runtime_media::MAX_IMAGE_DIMENSION),
            max_pixels: image.map(|_| runtime_media::MAX_IMAGE_PIXELS),
        },
    })?;
    drop(bytes);
    {
        // Queue before even a deduplicated publication. If queuing fails the
        // upload never becomes a finished lease, and a crash after this point
        // leaves a candidate for the next daemon.
        let state = inner.uploads.lease_state(upload.tree);
        let mut leases = state.lock().unwrap_or_else(|p| p.into_inner());
        inner.store.queue_artifact_candidate(upload.tree, &digest)?;
        upload
            .store
            .commit_capture(&upload.temporary, &digest, upload.byte_length, true)?;
        upload.published = true;
        leases.lease(digest.clone(), now + UPLOAD_LEASE);
    }
    Ok(ArtifactUploadFinishResult {
        artifact: ArtifactRef {
            sha256: digest,
            byte_length: upload.byte_length,
            media_type: validated.media_type.into(),
            filename: upload.filename.clone(),
            folder: None,
        },
        image: validated
            .image
            .map(|(width, height)| ImageSize { width, height }),
    })
}

/// Reads `artifact` from the store and checks that its content is what the
/// reference says: a `file` upload is any bytes, and a file of a media type
/// the daemon recognizes (or UTF-8 text) must be that media and pass the
/// daemon-wide upload validation, whatever model it goes to.
fn check_stored_media(
    artifacts: &super::ArtifactRouter,
    session: SessionId,
    artifact: &ArtifactRef,
) -> Result<(), EngineError> {
    let not_found = |reason: String| MediaError::ArtifactNotFound {
        sha256: artifact.sha256.clone(),
        reason,
    };
    let attachment = cookie_agent_protocol::ToolAttachment {
        mime_type: cookie_agent_protocol::MimeType::new(artifact.media_type.clone())
            .map_err(|error| MediaError::InvalidRequest(error.to_string()))?,
        filename: artifact.filename.clone(),
        byte_length: artifact.byte_length,
        sha256: cookie_agent_protocol::Sha256Digest::new(artifact.sha256.clone())
            .map_err(|error| MediaError::InvalidRequest(error.to_string()))?,
        reference: cookie_agent_protocol::ArtifactReference {
            uri: format!("artifact://sha256/{}", artifact.sha256),
        },
    };
    let bytes = match artifacts.read_verified_attachment(session, &attachment) {
        Ok(bytes) => bytes,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidData
            ) =>
        {
            return Err(not_found(error.to_string()).into());
        }
        Err(error) => return Err(error.into()),
    };
    // A `file` upload, and a file of a type no upload is recognized as (one
    // a tool attached), goes as its label and is never read as media.
    if runtime_media::media_kind(&artifact.media_type).is_none()
        && artifact.media_type != cookie_agent_protocol::media_sniff::TEXT_MEDIA_TYPE
    {
        return Ok(());
    }
    let validated =
        runtime_media::validate_upload(&bytes).map_err(|rejection| match rejection {
            UploadRejection::Unrecognized => MediaError::TypeUnsupported {
                media_type: artifact.media_type.clone(),
                reason: "the stored content is not a recognized media file".into(),
            },
            UploadRejection::Malformed { media_type } => MediaError::TypeUnsupported {
                media_type: media_type.into(),
                reason: "the stored content does not parse as one".into(),
            },
            UploadRejection::TooLarge {
                kind,
                byte_length,
                max_bytes,
                image,
            } => MediaError::TooLarge {
                kind: kind.into(),
                byte_length,
                max_bytes,
                width: image.map(|(width, _)| width),
                height: image.map(|(_, height)| height),
                max_dimension: image.map(|_| runtime_media::MAX_IMAGE_DIMENSION),
                max_pixels: image.map(|_| runtime_media::MAX_IMAGE_PIXELS),
            },
        })?;
    if runtime_media::canonical_video_mime_type(validated.media_type)
        != runtime_media::canonical_video_mime_type(&artifact.media_type)
    {
        return Err(not_found(format!(
            "its content is {}, not {}",
            validated.media_type, artifact.media_type
        ))
        .into());
    }
    Ok(())
}

/// What `artifact.read` says a blob is: the media type its content is
/// recognized as, `text/plain` when its head is UTF-8, and
/// `application/octet-stream` otherwise.
pub(crate) fn content_media_type(head: &[u8], total_bytes: u64) -> &'static str {
    if let Some(media_type) = runtime_media::recognize_media_type(head, total_bytes) {
        return media_type;
    }
    match std::str::from_utf8(head) {
        Ok(_) => "text/plain",
        // A head cut inside a character is still text.
        Err(error) if error.error_len().is_none() => "text/plain",
        Err(_) => "application/octet-stream",
    }
}

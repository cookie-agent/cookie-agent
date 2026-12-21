//! Where a `transfer` reads and writes: one of the session's attachments on
//! the machine it names (`docs/site/specs/machines-on-demand.md` section 6).

use std::{collections::HashMap, sync::Arc};

use cookie_agent_protocol::{AttachmentName, RuntimeId, SessionId, runtime_protocol::FsKind};
use cookie_agent_runtime_api::ResourceScope;
use tokio_util::sync::CancellationToken;

use crate::runtime::{Engine, artifacts::reads::CombinedStreams, blocking_io};
use crate::runtimes::InstanceConnection;

/// One end of a transfer on a machine: the attachment's runtime connection,
/// and where its path permission is checked.
pub(crate) struct TransferEndpoint {
    pub(crate) connection: InstanceConnection,
    /// The machine as the session's machines block names it.
    pub(crate) machine: String,
    pub(crate) scope: ResourceScope,
}

impl Engine {
    /// The end of a transfer on `machine`: the session's attachment there
    /// whose runtime takes transfers.
    pub(crate) fn transfer_endpoint(
        &self,
        session: SessionId,
        machine: &str,
        routes: Option<&HashMap<AttachmentName, String>>,
    ) -> Result<TransferEndpoint, String> {
        let attachments = self
            .session_runtimes(session)
            .map_err(|error| error.to_string())?;
        let mut machines = std::collections::BTreeSet::new();
        let mut refusals = Vec::new();
        let root = self.root_session_of(session);
        for attachment in attachments {
            if attachment.runtime_id.as_str() == RuntimeId::GLOBAL {
                continue;
            }
            let named = if let Some(routes) = routes {
                let Some(name) = routes.get(&attachment.name) else {
                    continue;
                };
                name.clone()
            } else {
                self.runtime_machine(attachment.runtime_id.as_str())
                    .map_or_else(
                        || attachment.runtime_id.to_string(),
                        |name| name.to_string(),
                    )
            };
            machines.insert(named.clone());
            if named != machine {
                continue;
            }
            let Some(instance) = self.inner.runtimes.instance(root, &attachment) else {
                refusals.push(format!(
                    "runtime `{}` is not connected",
                    attachment.runtime_id
                ));
                continue;
            };
            let Some(connection) = instance.connection() else {
                refusals.push(format!(
                    "runtime `{}` runs inside the daemon without the runtime protocol",
                    attachment.runtime_id
                ));
                continue;
            };
            if !connection.client.files() {
                refusals.push(format!(
                    "runtime `{}` speaks runtime protocol {}, which has no transfers (1.13.0 \
                     and later have them): update it",
                    attachment.runtime_id,
                    connection
                        .client
                        .protocol_version()
                        .map_or_else(|| "unknown".to_owned(), |version| version.to_string())
                ));
                continue;
            }
            let info = instance.info();
            return Ok(TransferEndpoint {
                scope: ResourceScope {
                    runtime: attachment.runtime_id.to_string(),
                    workspace: info
                        .workspace()
                        .map(|workspace| workspace.root().to_owned()),
                    home: info.home().map(str::to_owned),
                    platform: info
                        .workspace()
                        .and_then(|workspace| workspace.platform().map(str::to_owned)),
                },
                connection,
                machine: named,
            });
        }
        if refusals.is_empty() {
            if routes.is_some_and(|routes| routes.values().any(|name| name == machine)) {
                return Err(format!(
                    "machine `{machine}` is no longer attached to this session"
                ));
            }
            let known = if machines.is_empty() {
                "none".to_owned()
            } else {
                machines
                    .iter()
                    .map(|name| format!("`{name}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            return Err(format!(
                "machine `{machine}` is not attached to this session (its machines: {known}); \
                 attach it with attach_machine first"
            ));
        }
        Err(format!(
            "machine `{machine}` takes no transfers: {}",
            refusals.join("; ")
        ))
    }

    /// Whether `session` has a machine attached whose runtime takes
    /// transfers, which `transfer` is offered for.
    pub(crate) fn session_takes_transfers(&self, session: SessionId) -> bool {
        self.session_runtimes(session)
            .unwrap_or_default()
            .iter()
            .filter(|attachment| attachment.runtime_id.as_str() != RuntimeId::GLOBAL)
            .any(|attachment| {
                self.inner
                    .runtimes
                    .instance(self.root_session_of(session), attachment)
                    .and_then(|instance| instance.connection())
                    .is_some_and(|connection| connection.client.files())
            })
    }

    /// The most bytes one transfer moves, when `[transfer] max_bytes` sets
    /// a limit.
    pub(crate) fn transfer_limit(&self) -> Option<u64> {
        self.inner.config.load().runtime.transfer.limit()
    }
}

pub(crate) struct ArtifactTransfer {
    pub(crate) digest: String,
    pub(crate) size: u64,
    pub(crate) data: ArtifactTransferData,
}

pub(crate) enum ArtifactTransferData {
    Blob,
    Spooled(Arc<SpooledArtifact>, FsKind),
    Combined(CombinedStreams),
}

impl ArtifactTransfer {
    pub(crate) fn kind(&self) -> FsKind {
        match &self.data {
            ArtifactTransferData::Spooled(_, kind) => *kind,
            _ => FsKind::File,
        }
    }

    /// A named-stream combination acquires its content digest only once it
    /// has been approved and spooled. Dropping the awaiter stops that work.
    pub(crate) async fn spool_combined(
        &mut self,
        cancellation: &CancellationToken,
    ) -> Result<(), crate::ToolError> {
        if !matches!(&self.data, ArtifactTransferData::Combined(_)) {
            return Ok(());
        }
        let ArtifactTransferData::Combined(combined) =
            std::mem::replace(&mut self.data, ArtifactTransferData::Blob)
        else {
            unreachable!();
        };
        let cancel = cancellation.child_token();
        let _cancel_on_drop = cancel.clone().drop_guard();
        let (file, sha256) = tokio::select! {
            biased;
            () = cancellation.cancelled() => return Err(crate::ToolError::execution("the transfer was stopped")),
            result = blocking_io::run(move || combined.spool(&cancel)) => result??,
        };
        self.digest.clone_from(&sha256);
        self.data = ArtifactTransferData::Spooled(
            Arc::new(SpooledArtifact {
                file: std::sync::Mutex::new(file),
                size: self.size,
                sha256,
                files: 1,
                bytes: self.size,
            }),
            FsKind::File,
        );
        Ok(())
    }
}

/// A transfer's temporary file (not a blob of the artifact tree).
pub(crate) struct SpooledArtifact {
    file: std::sync::Mutex<std::fs::File>,
    /// The stream's length and SHA-256.
    size: u64,
    pub(crate) sha256: String,
    pub(crate) files: u64,
    /// The payload bytes, excluding tar overhead for folders.
    pub(crate) bytes: u64,
}

impl SpooledArtifact {
    /// A folder artifact's tar stream, with mode `0644` and the time it was
    /// built (`docs/site/specs/folder-artifacts.md` section 7.4).
    fn folder_tar(
        store: &crate::runtime::artifacts::ArtifactStore,
        manifest: &cookie_agent_protocol::FolderManifest,
    ) -> std::io::Result<Self> {
        use sha2::Digest as _;
        use std::io::{Read as _, Seek as _};

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        let mut builder = tar::Builder::new(tempfile::tempfile()?);
        for entry in &manifest.entries {
            let blob = store.open_existing(&entry.sha256)?.ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("the folder's file {} is missing", entry.path),
                )
            })?;
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Regular);
            header.set_size(entry.byte_length);
            header.set_mode(0o644);
            header.set_mtime(now);
            header.set_uid(0);
            header.set_gid(0);
            builder.append_data(&mut header, &entry.path, blob.take(entry.byte_length))?;
        }
        let mut file = builder.into_inner()?;
        file.rewind()?;
        let mut hasher = sha2::Sha256::new();
        let size = std::io::copy(&mut file, &mut hasher)?;
        file.rewind()?;
        Ok(Self {
            file: std::sync::Mutex::new(file),
            size,
            sha256: format!("{:x}", hasher.finalize()),
            files: manifest.entries.len() as u64,
            bytes: manifest.byte_length(),
        })
    }

    /// `length` bytes of the stream from `offset`. Blocking.
    pub(crate) fn read(&self, offset: u64, length: u64) -> std::io::Result<Vec<u8>> {
        use std::io::{Read as _, Seek as _};

        let mut file = self
            .file
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        file.seek(std::io::SeekFrom::Start(offset))?;
        let mut data = Vec::new();
        (&mut *file).take(length).read_to_end(&mut data)?;
        Ok(data)
    }
}

impl Engine {
    /// The artifact a transfer's `from` names in `session`'s tree, and its
    /// length. A folder comes with its tar stream; a named-stream manifest
    /// comes with a plan to spool its combined contents after approval.
    pub(crate) async fn transfer_artifact(
        &self,
        session: SessionId,
        artifact: String,
        stream: Option<String>,
    ) -> Result<ArtifactTransfer, crate::ToolError> {
        let store = Arc::clone(&self.inner.artifacts);
        blocking_io::run(move || {
            let (digest, mut size, combined) = crate::runtime::artifacts::reads::transfer_source(
                &store,
                session,
                &artifact,
                stream.as_deref(),
            )?;
            let data = if let Some(combined) = combined {
                ArtifactTransferData::Combined(combined)
            } else if stream.is_none() {
                let read_error =
                    |error: std::io::Error| crate::ToolError::execution(error.to_string());
                let tree = store
                    .read_store(session)
                    .map_err(read_error)?
                    .ok_or_else(|| {
                        crate::ToolError::execution("the session's artifacts are gone")
                    })?;
                match crate::runtime::artifacts::read_folder_manifest(&tree, &digest)
                    .map_err(read_error)?
                {
                    Some(manifest) => {
                        let tar =
                            SpooledArtifact::folder_tar(&tree, &manifest).map_err(read_error)?;
                        size = tar.size;
                        ArtifactTransferData::Spooled(Arc::new(tar), FsKind::Folder)
                    }
                    None => ArtifactTransferData::Blob,
                }
            } else {
                ArtifactTransferData::Blob
            };
            Ok(ArtifactTransfer { digest, size, data })
        })
        .await?
    }

    /// `length` bytes of blob `digest` of `session`'s tree from `offset`.
    pub(crate) async fn transfer_artifact_chunk(
        &self,
        session: SessionId,
        digest: String,
        offset: u64,
        length: u64,
    ) -> Result<Vec<u8>, crate::ToolError> {
        let store = Arc::clone(&self.inner.artifacts);
        blocking_io::run(move || {
            crate::runtime::artifacts::reads::read_transfer_chunk(
                &store, session, &digest, offset, length,
            )
        })
        .await?
    }
}

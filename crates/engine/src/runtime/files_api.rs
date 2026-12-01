//! Browsing a machine's files (`docs/site/specs/file-browsing.md`
//! sections 4 and 5): the `files.*` client methods, and the streamed reads
//! the daemon's `/m/` route serves. A request names a machine, served by a
//! connected runtime of it that reports `browse`, or one runtime. The user
//! acts here, so no permission rule applies; the routes that call these
//! are for owner connections only.

use std::{
    collections::HashMap,
    path::Path,
    sync::{LazyLock, Mutex},
};

use base64::Engine as _;
use cookie_agent_protocol::{
    FILES_READ_MAX_BYTES, FILES_WRITE_MAX_BYTES, FileEntry, FilesListParams, FilesListResult,
    FilesMkdirParams, FilesMkdirResult, FilesReadParams, FilesReadResult, FilesRemoveFailure,
    FilesRemoveParams, FilesRemoveResult, FilesRenameParams, FilesRenameResult,
    FilesSaveAssetParams, FilesSaveAssetResult, FilesWriteParams, FilesWriteResult, MachineName,
    RuntimeId, SessionId,
    runtime_protocol::{FsDirection, FsExpect, FsKind, FsListParams, MAX_FS_CHUNK_BYTES},
};

use super::{Engine, EngineError};
use crate::runtimes::RuntimeClient;

/// Why a `files.*` request failed.
#[derive(Debug, thiserror::Error)]
pub enum FilesError {
    /// The request does not fit: neither or both of machine and runtime, a
    /// path that is not absolute.
    #[error("{0}")]
    Invalid(String),
    /// The machine or runtime is unknown, not connected, or cannot browse.
    #[error("{0}")]
    Unavailable(String),
    /// The machine's browsing runtimes see different files.
    #[error("the runtimes of {machine} do not share files")]
    Ambiguous {
        machine: String,
        runtimes: Vec<String>,
    },
    /// The runtime could not do it; the system's reason.
    #[error("{0}")]
    Failed(String),
    /// A write's `expect` no longer holds, or a rename's new name is
    /// taken: what is at the path now.
    #[error("{detail}")]
    Conflict {
        detail: String,
        sha256: Option<String>,
        modified: Option<String>,
    },
}

impl From<crate::runtimes::FsFault> for FilesError {
    fn from(fault: crate::runtimes::FsFault) -> Self {
        match fault {
            crate::runtimes::FsFault::Conflict {
                detail,
                sha256,
                modified,
            } => Self::Conflict {
                detail,
                sha256,
                modified,
            },
            crate::runtimes::FsFault::CrossDevice(detail)
            | crate::runtimes::FsFault::Other(detail) => Self::Failed(detail),
        }
    }
}

/// The runtime a request reaches, and what clients show of it.
pub(crate) struct FilesRuntime {
    pub(super) client: RuntimeClient,
    pub(super) runtime: RuntimeId,
    pub(super) machine: Option<MachineName>,
}

/// The bytes before the media type is known to be what the extension says:
/// enough for every signature `media_sniff` knows, and for telling text.
const MEDIA_HEAD_BYTES: u64 = 8 * 1024;

/// A file a runtime read: its runtime and path.
type MediaKey = (String, String);
/// What a media type was told from: the file's size and time.
type MediaSeen = (u64, Option<String>, String);

/// Media types of files read lately, by runtime, path, size, and time, so
/// each range request of a video does not read its first bytes again.
static MEDIA_TYPES: LazyLock<Mutex<HashMap<MediaKey, MediaSeen>>> = LazyLock::new(Mutex::default);
const MEDIA_TYPES_KEPT: usize = 512;

impl Engine {
    /// The runtime `machine` or `runtime` names, connected and able to
    /// browse.
    pub(crate) async fn files_runtime(
        &self,
        machine: Option<&MachineName>,
        runtime: Option<&RuntimeId>,
        session: Option<SessionId>,
    ) -> Result<FilesRuntime, FilesError> {
        match (machine, runtime) {
            (_, Some(runtime)) => {
                let client = self.browse_client(runtime.as_str(), session).await?;
                Ok(FilesRuntime {
                    client,
                    machine: self.runtime_machine(runtime.as_str()),
                    runtime: runtime.clone(),
                })
            }
            (Some(machine), None) => {
                let info = self
                    .machines()
                    .into_iter()
                    .find(|info| &info.name == machine)
                    .ok_or_else(|| {
                        FilesError::Unavailable(format!("there is no machine named {machine}"))
                    })?;
                let browsing = info
                    .connected
                    .iter()
                    .filter(|runtime| runtime.browse)
                    .collect::<Vec<_>>();
                let mut filesystems = browsing
                    .iter()
                    .map(|runtime| {
                        runtime
                            .filesystem
                            .clone()
                            .unwrap_or_else(|| format!("runtime:{}", runtime.runtime_id))
                    })
                    .collect::<Vec<_>>();
                filesystems.sort();
                filesystems.dedup();
                if filesystems.len() > 1 {
                    return Err(FilesError::Ambiguous {
                        machine: machine.to_string(),
                        runtimes: browsing
                            .iter()
                            .map(|runtime| runtime.runtime_id.to_string())
                            .collect(),
                    });
                }
                let mut last = None;
                for listed in browsing {
                    match self.browse_client(listed.runtime_id.as_str(), None).await {
                        Ok(client) => {
                            return Ok(FilesRuntime {
                                client,
                                runtime: listed.runtime_id.clone(),
                                machine: Some(machine.clone()),
                            });
                        }
                        Err(error) => last = Some(error),
                    }
                }
                Err(last.unwrap_or_else(|| {
                    FilesError::Unavailable(if info.connected.is_empty() {
                        format!("{machine} is not connected")
                    } else {
                        format!(
                            "no runtime of {machine} lets you browse its files: update cookie there"
                        )
                    })
                }))
            }
            (None, None) => Err(FilesError::Invalid(
                "name a machine or a runtime".to_owned(),
            )),
        }
    }

    /// The connection of `runtime_id`, when it is up and reports `browse`;
    /// with `session`, the process of a per-session runtime that serves the
    /// session's tree.
    async fn browse_client(
        &self,
        runtime_id: &str,
        session: Option<SessionId>,
    ) -> Result<RuntimeClient, FilesError> {
        let root = session.map(|session| self.root_session_of(session));
        let link = self
            .inner
            .runtimes
            .agent_connection(runtime_id, root)
            .await
            .map_err(|_| {
                FilesError::Unavailable(format!("runtime `{runtime_id}` is not connected"))
            })?;
        let client = link.0;
        if client.is_closed() {
            return Err(FilesError::Unavailable(format!(
                "runtime `{runtime_id}` is not connected"
            )));
        }
        if !client.browse() {
            return Err(FilesError::Unavailable(format!(
                "runtime `{runtime_id}` speaks runtime protocol {}, which cannot list files \
                 (1.20.0 and later can): update it",
                client
                    .protocol_version()
                    .map_or_else(|| "unknown".to_owned(), |version| version.to_string())
            )));
        }
        Ok(client)
    }

    /// `files.list`.
    pub async fn files_list(
        &self,
        params: FilesListParams,
    ) -> Result<FilesListResult, EngineError> {
        let reached = self
            .files_runtime(
                params.machine.as_ref(),
                params.runtime.as_ref(),
                params.session,
            )
            .await?;
        let listed = reached
            .client
            .fs_list(&FsListParams {
                path: params.path,
                hidden: params.hidden,
                filter: params.filter,
                limit: None,
                folders_only: params.folders_only,
                marks: params.marks,
            })
            .await
            .map_err(FilesError::Failed)?;
        let parent = Path::new(&listed.path)
            .parent()
            .map(|parent| parent.to_string_lossy().into_owned());
        Ok(FilesListResult {
            machine: reached.machine,
            runtime: reached.runtime,
            home: reached.client.home(),
            parent,
            path: listed.path,
            entries: listed.entries.into_iter().map(FileEntry::from).collect(),
            total: listed.total,
            truncated: listed.truncated,
        })
    }

    /// `files.read`.
    pub async fn files_read(
        &self,
        params: FilesReadParams,
    ) -> Result<FilesReadResult, EngineError> {
        let reached = self
            .files_runtime(
                params.machine.as_ref(),
                params.runtime.as_ref(),
                params.session,
            )
            .await?;
        let max = params
            .max_bytes
            .unwrap_or(FILES_READ_MAX_BYTES)
            .clamp(1, FILES_READ_MAX_BYTES);
        let offset = params.offset;
        let mut stream = FileStream::open_digest(
            reached.client,
            reached.runtime.as_str(),
            &params.path,
            params.digest,
            |_| (offset, Some(max)),
        )
        .await?;
        let mut data = stream.first.take().unwrap_or_default();
        while let Some(more) = stream.next().await? {
            data.extend_from_slice(&more);
        }
        let eof = params.offset.saturating_add(data.len() as u64) >= stream.size;
        Ok(FilesReadResult {
            data: base64::engine::general_purpose::STANDARD.encode(&data),
            size: stream.size,
            modified: stream.modified.clone(),
            media_type: stream.media_type.clone(),
            eof,
            sha256: stream.sha256.clone(),
        })
    }

    /// `files.mkdir`.
    pub async fn files_mkdir(
        &self,
        params: FilesMkdirParams,
    ) -> Result<FilesMkdirResult, EngineError> {
        let reached = self
            .files_runtime(
                params.machine.as_ref(),
                params.runtime.as_ref(),
                params.session,
            )
            .await?;
        let made = reached
            .client
            .fs_mkdir(&params.path)
            .await
            .map_err(FilesError::Failed)?;
        Ok(FilesMkdirResult { path: made.path })
    }

    /// The runtime `params` names, when it can change its files.
    async fn files_manager(
        &self,
        machine: Option<&MachineName>,
        runtime: Option<&RuntimeId>,
        session: Option<SessionId>,
    ) -> Result<FilesRuntime, FilesError> {
        let reached = self.files_runtime(machine, runtime, session).await?;
        if !reached.client.manages_files() {
            return Err(FilesError::Unavailable(format!(
                "runtime `{}` can list files but not change them (runtime protocol 1.21.0 \
                 and later can): update it",
                reached.runtime
            )));
        }
        Ok(reached)
    }

    /// `files.write`: the whole file, put in place once it has arrived
    /// and `expect` still holds.
    pub async fn files_write(
        &self,
        params: FilesWriteParams,
    ) -> Result<FilesWriteResult, EngineError> {
        use sha2::{Digest as _, Sha256};

        let data = base64::engine::general_purpose::STANDARD
            .decode(params.data.as_bytes())
            .map_err(|error| FilesError::Invalid(format!("data is not base64: {error}")))?;
        if data.len() as u64 > FILES_WRITE_MAX_BYTES {
            return Err(FilesError::Invalid(format!(
                "a file written at once holds at most {} MiB",
                FILES_WRITE_MAX_BYTES / (1024 * 1024)
            ))
            .into());
        }
        let reached = self
            .files_manager(
                params.machine.as_ref(),
                params.runtime.as_ref(),
                params.session,
            )
            .await?;
        let client = &reached.client;
        let prepared = client
            .fs_prepare_path(&params.path, FsDirection::Write)
            .await
            .map_err(FilesError::Failed)?;
        if prepared.kind == Some(FsKind::Folder) {
            client.fs_close(prepared.route).await;
            return Err(FilesError::Failed(format!("{} is a folder", prepared.path)).into());
        }
        let expect = params.expect.map(|expect| FsExpect {
            sha256: expect.sha256,
            absent: expect.absent,
        });
        let overwrite = expect.is_none();
        let handle = match client
            .fs_write_open_expecting(
                prepared.route,
                FsKind::File,
                overwrite,
                Some(data.len() as u64),
                expect,
            )
            .await
        {
            Ok(handle) => handle,
            Err(fault) => {
                client.fs_close(prepared.route).await;
                return Err(FilesError::from(fault).into());
            }
        };
        let digest = Sha256::digest(&data)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let mut offset = 0;
        for chunk in data.chunks(MAX_FS_CHUNK_BYTES as usize) {
            if let Err(error) = client
                .fs_write_chunk(
                    handle,
                    offset,
                    base64::engine::general_purpose::STANDARD.encode(chunk),
                )
                .await
            {
                client.fs_close(handle).await;
                return Err(FilesError::Failed(error).into());
            }
            offset += chunk.len() as u64;
        }
        let written = client
            .fs_write_commit_coded(handle, digest.clone())
            .await
            .map_err(FilesError::from)?;
        let modified = match client
            .fs_prepare_path(&written.path, FsDirection::Read)
            .await
        {
            Ok(prepared) => {
                client.fs_close(prepared.route).await;
                prepared.modified
            }
            Err(_) => None,
        };
        eprintln!(
            "cookie-agent: files: wrote {} on {} ({} bytes)",
            written.path,
            reached.runtime,
            data.len()
        );
        Ok(FilesWriteResult {
            path: written.path,
            sha256: digest,
            size: data.len() as u64,
            modified,
        })
    }

    /// `files.rename`: a new name in the same folder.
    pub async fn files_rename(
        &self,
        params: FilesRenameParams,
    ) -> Result<FilesRenameResult, EngineError> {
        let name = params.name.trim();
        if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', '\0']) {
            return Err(FilesError::Invalid(format!(
                "{name:?} is not a name: no `/`, and not `.` or `..`"
            ))
            .into());
        }
        let reached = self
            .files_manager(
                params.machine.as_ref(),
                params.runtime.as_ref(),
                params.session,
            )
            .await?;
        let from = params.path.trim_end_matches('/');
        let Some((folder, _)) = from.rsplit_once('/') else {
            return Err(FilesError::Invalid(format!("{from} names no file or folder")).into());
        };
        let to = format!("{folder}/{name}");
        let renamed = reached
            .client
            .fs_rename(from, &to, false)
            .await
            .map_err(FilesError::from)?;
        eprintln!(
            "cookie-agent: files: renamed {from} to {} on {}",
            renamed.path, reached.runtime
        );
        Ok(FilesRenameResult { path: renamed.path })
    }

    /// `files.remove`: each path permanently, what can go going.
    pub async fn files_remove(
        &self,
        params: FilesRemoveParams,
    ) -> Result<FilesRemoveResult, EngineError> {
        let reached = self
            .files_manager(
                params.machine.as_ref(),
                params.runtime.as_ref(),
                params.session,
            )
            .await?;
        let mut removed = Vec::new();
        let mut failed = Vec::new();
        for path in params.paths {
            match reached.client.fs_remove(&path).await {
                Ok(done) => {
                    eprintln!(
                        "cookie-agent: files: removed {} on {}",
                        done.path, reached.runtime
                    );
                    removed.push(done.path);
                }
                Err(fault) => {
                    eprintln!(
                        "cookie-agent: files: could not remove {path} on {}: {fault}",
                        reached.runtime
                    );
                    failed.push(FilesRemoveFailure {
                        path,
                        error: fault.to_string(),
                    });
                }
            }
        }
        Ok(FilesRemoveResult { removed, failed })
    }

    /// `files.save_asset`: the file or folder at `path` saved as an asset of
    /// the session's tree, or of its project. The user's own action: no
    /// rule is checked.
    pub async fn files_save_asset(
        &self,
        params: FilesSaveAssetParams,
    ) -> Result<FilesSaveAssetResult, EngineError> {
        use crate::assets::{AssetContent, AssetError, AssetWrite};

        let reached = self
            .files_runtime(
                params.machine.as_ref(),
                params.runtime.as_ref(),
                Some(params.session),
            )
            .await?;
        let client = reached.client;
        let prepared = client
            .fs_prepare_path(&params.path, FsDirection::Read)
            .await
            .map_err(FilesError::Failed)?;
        let filename = Path::new(prepared.path.trim_end_matches(['/', '\\']))
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty());
        enum Read {
            File(AssetContent),
            Folder(std::fs::File),
        }
        let read = if prepared.kind == Some(FsKind::Folder) {
            Read::Folder(
                crate::folders::read_tar(&client, prepared.route)
                    .await
                    .map_err(FilesError::Failed)?,
            )
        } else {
            let bytes = crate::asset_tools::read_route(&client, prepared.route)
                .await
                .map_err(FilesError::Failed)?;
            let media_type =
                crate::assets::media_type(filename.as_deref().unwrap_or_default(), &bytes);
            Read::File(AssetContent::File {
                media_type: media_type.to_owned(),
                bytes,
            })
        };
        let session = params.session;
        let scope = params.scope;
        let title = params.title.or_else(|| filename.clone());
        let stamp = cookie_agent_protocol::AssetStamp {
            at: jiff::Timestamp::now(),
            session,
            agent: None,
        };
        let asset = self
            .assets_blocking(move |engine, stores| {
                let target = engine.session_asset_stores(session).of(scope).clone();
                let content = match read {
                    Read::File(content) => content,
                    Read::Folder(tar) => {
                        let manifest = crate::folders::unpack(tar, None, |bytes| {
                            stores
                                .stage_blob(&target, bytes)
                                .map_err(|error| error.to_string())
                        })
                        .map_err(|error| AssetError::InvalidRequest(error.describe("`main`")))?;
                        AssetContent::Folder(manifest)
                    }
                };
                let write = AssetWrite {
                    replace: None,
                    title,
                    filename,
                    content,
                    stamp,
                };
                let (asset, _) = stores.write(&target, write, &std::collections::HashSet::new())?;
                Ok(asset)
            })
            .await?;
        Ok(FilesSaveAssetResult { asset })
    }

    /// Whether runtime `runtime` can be browsed now, for the `/m/` route
    /// and `files.urls`.
    pub async fn files_runtime_id(
        &self,
        machine: Option<&MachineName>,
        runtime: Option<&RuntimeId>,
        session: Option<SessionId>,
    ) -> Result<(RuntimeId, Option<String>), EngineError> {
        let reached = self.files_runtime(machine, runtime, session).await?;
        Ok((reached.runtime, reached.client.home()))
    }

    /// Opens the file at `path` on `runtime` for the `/m/` route: `part`
    /// picks from its size the first byte to read and how many (the rest
    /// when `None`).
    pub async fn files_open(
        &self,
        runtime: &RuntimeId,
        session: Option<SessionId>,
        path: &str,
        part: impl FnOnce(u64) -> (u64, Option<u64>) + Send,
    ) -> Result<FileStream, EngineError> {
        let client = self.browse_client(runtime.as_str(), session).await?;
        Ok(FileStream::open(client, runtime.as_str(), path, part).await?)
    }
}

/// A file being read from a runtime, a chunk at a time; dropping it before
/// its end releases the runtime's handle.
pub struct FileStream {
    client: RuntimeClient,
    handle: Option<u64>,
    /// The whole file's size.
    pub size: u64,
    /// RFC 3339 in UTC.
    pub modified: Option<String>,
    pub media_type: String,
    /// The whole file's SHA-256, when asked for and the runtime gave it.
    pub sha256: Option<String>,
    /// The first chunk, read to tell the media type; [`Self::take_first`]
    /// hands it out.
    first: Option<Vec<u8>>,
}

impl FileStream {
    async fn open(
        client: RuntimeClient,
        runtime: &str,
        path: &str,
        part: impl FnOnce(u64) -> (u64, Option<u64>) + Send,
    ) -> Result<Self, FilesError> {
        Self::open_digest(client, runtime, path, false, part).await
    }

    async fn open_digest(
        client: RuntimeClient,
        runtime: &str,
        path: &str,
        digest: bool,
        part: impl FnOnce(u64) -> (u64, Option<u64>) + Send,
    ) -> Result<Self, FilesError> {
        let prepared = client
            .fs_prepare_path_digest(path, FsDirection::Read, digest && client.manages_files())
            .await
            .map_err(FilesError::Failed)?;
        if prepared.kind != Some(FsKind::File) {
            client.fs_close(prepared.route).await;
            return Err(FilesError::Failed(format!(
                "{} is a folder, not a file",
                prepared.path
            )));
        }
        let size = prepared.size.unwrap_or(0);
        let modified = prepared.modified.clone();
        let (offset, length) = part(size);
        let opened = client
            .fs_read_open_range(prepared.route, Some(offset), length)
            .await
            .map_err(FilesError::Failed)?;
        let mut stream = Self {
            client,
            handle: Some(opened.handle),
            size,
            modified,
            media_type: String::new(),
            sha256: prepared.sha256.clone(),
            first: None,
        };
        let first = stream.next().await?.unwrap_or_default();
        let key = (runtime.to_owned(), prepared.path.clone());
        let known = MEDIA_TYPES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .filter(|(seen_size, seen_modified, _)| {
                *seen_size == size && *seen_modified == stream.modified
            })
            .map(|(_, _, media_type)| media_type.clone());
        stream.media_type = match known {
            Some(media_type) => media_type,
            None => {
                let head = if offset == 0 {
                    first[..first.len().min(MEDIA_HEAD_BYTES as usize)].to_vec()
                } else {
                    head_of(&stream.client, &prepared.path).await?
                };
                let media_type = media_type_of(&prepared.path, &head, size);
                let mut kept = MEDIA_TYPES
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if kept.len() >= MEDIA_TYPES_KEPT {
                    kept.clear();
                }
                kept.insert(key, (size, stream.modified.clone(), media_type.clone()));
                media_type
            }
        };
        stream.first = Some(first);
        Ok(stream)
    }

    /// The first chunk, once.
    pub fn take_first(&mut self) -> Option<Vec<u8>> {
        self.first.take()
    }

    /// The next bytes, or `None` at the end.
    pub async fn next(&mut self) -> Result<Option<Vec<u8>>, FilesError> {
        let Some(handle) = self.handle else {
            return Ok(None);
        };
        let chunk = self
            .client
            .fs_read_chunk(handle, MAX_FS_CHUNK_BYTES)
            .await
            .map_err(FilesError::Failed)?;
        if chunk.eof {
            self.handle = None;
            self.client.fs_close(handle).await;
        }
        let data = base64::engine::general_purpose::STANDARD
            .decode(chunk.data)
            .map_err(|error| FilesError::Failed(format!("the runtime sent bad bytes: {error}")))?;
        Ok((!data.is_empty() || !chunk.eof).then_some(data))
    }
}

impl Drop for FileStream {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let client = self.client.clone();
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move { client.fs_close(handle).await });
            }
        }
    }
}

/// The first bytes of the file at `path`.
async fn head_of(client: &RuntimeClient, path: &str) -> Result<Vec<u8>, FilesError> {
    let prepared = client
        .fs_prepare_path(path, FsDirection::Read)
        .await
        .map_err(FilesError::Failed)?;
    let opened = client
        .fs_read_open_range(prepared.route, Some(0), Some(MEDIA_HEAD_BYTES))
        .await
        .map_err(FilesError::Failed)?;
    let chunk = client.fs_read_chunk(opened.handle, MEDIA_HEAD_BYTES).await;
    client.fs_close(opened.handle).await;
    let chunk = chunk.map_err(FilesError::Failed)?;
    base64::engine::general_purpose::STANDARD
        .decode(chunk.data)
        .map_err(|error| FilesError::Failed(format!("the runtime sent bad bytes: {error}")))
}

/// The media type of a file named `path` whose first bytes are `head` and
/// which is `size` bytes long: what its content starts like, then, for text,
/// what its extension says, as assets tell theirs, with the types a page's
/// scripts, styles, and data must be served as.
fn media_type_of(path: &str, head: &[u8], size: u64) -> String {
    if let Some(media_type) = cookie_agent_protocol::media_sniff::recognize_media_type(head, size) {
        return media_type.to_owned();
    }
    if head.starts_with(b"\0asm") {
        return "application/wasm".to_owned();
    }
    // A head cut inside a character is still text.
    let text = match std::str::from_utf8(head) {
        Ok(text) => Some(text),
        Err(error) if error.error_len().is_none() => {
            std::str::from_utf8(&head[..error.valid_up_to()]).ok()
        }
        Err(_) => None,
    };
    let Some(text) = text.filter(|text| !text.contains('\0')) else {
        return "application/octet-stream".to_owned();
    };
    let extension = Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match extension.as_str() {
        "js" | "mjs" | "cjs" => "text/javascript",
        "css" => "text/css",
        "json" | "map" => "application/json",
        "csv" => "text/csv",
        "xml" => "application/xml",
        _ => crate::assets::media_type(path, text.as_bytes()),
    }
    .to_owned()
}

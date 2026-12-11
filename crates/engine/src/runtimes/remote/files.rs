//! The daemon's side of transfers' `fs/*` requests (runtime protocol
//! 1.13.0, `docs/site/specs/machines-on-demand.md` section 6.3), made of a
//! runtime that reported `files`.

use std::time::Duration;

use cookie_agent_protocol::runtime_protocol::{
    FsCopyParams, FsDirection, FsExpect, FsHandle, FsKind, FsListParams, FsListResult,
    FsMkdirParams, FsMkdirResult, FsPathResult, FsPrepareParams, FsPreparePathParams,
    FsPrepareResult, FsReadChunkParams, FsReadChunkResult, FsReadHttpParams, FsReadOpenParams,
    FsReadOpenResult, FsRemoveParams, FsRenameParams, FsStreamSummary, FsWriteChunkParams,
    FsWriteCommitParams, FsWriteHttpParams, FsWriteHttpResult, FsWriteOpenParams, FsWritten,
    method,
};

use cookie_agent_runtime_api::rpc::RpcError;

use super::{InstanceConnection, RuntimeClient};

/// How long one `fs/*` request may take: a chunk, an open, or a commit,
/// which may sync a large file or move a large folder into place.
const FS_REQUEST_DEADLINE: Duration = Duration::from_secs(120);

impl RuntimeClient {
    /// Whether the runtime takes part in transfers.
    pub(crate) fn files(&self) -> bool {
        self.inner.files.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Whether this connection negotiated streaming file transfers.
    pub(crate) fn fs_http_transfer(&self) -> bool {
        self.inner
            .fs_http_transfer
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Whether the user may browse the runtime's files (runtime protocol
    /// 1.20.0).
    pub(crate) fn browse(&self) -> bool {
        self.inner.browse.load(std::sync::atomic::Ordering::Acquire)
    }

    /// With `browse`, the ID of the files the runtime sees.
    pub(crate) fn filesystem(&self) -> Option<String> {
        self.inner.filesystem.get().cloned()
    }

    /// The runtime's protocol version, once it initialized.
    pub(crate) fn protocol_version(&self) -> Option<cookie_agent_protocol::SemVer> {
        self.inner.protocol_version.get().copied()
    }

    async fn fs<P, R>(&self, method: &str, params: &P) -> Result<R, String>
    where
        P: serde::Serialize + Sync,
        R: serde::de::DeserializeOwned,
    {
        self.inner
            .request_within(method, params, FS_REQUEST_DEADLINE)
            .await
            .map_err(|error| fs_failure(&self.inner.runtime_id, &error))
    }

    pub(crate) async fn fs_read_open(&self, route: u64) -> Result<FsReadOpenResult, String> {
        self.fs_read_open_range(route, None, None).await
    }

    /// Opens `length` bytes (the rest when `None`) of a file from `offset`.
    pub(crate) async fn fs_read_open_range(
        &self,
        route: u64,
        offset: Option<u64>,
        length: Option<u64>,
    ) -> Result<FsReadOpenResult, String> {
        self.fs(
            method::FS_READ_OPEN,
            &FsReadOpenParams {
                route,
                offset,
                length,
            },
        )
        .await
    }

    /// `fs/prepare` of an absolute or `~` path, outside any instance, for
    /// browsing.
    pub(crate) async fn fs_prepare_path(
        &self,
        path: &str,
        direction: FsDirection,
    ) -> Result<FsPrepareResult, String> {
        self.fs_prepare_path_digest(path, direction, false).await
    }

    /// [`Self::fs_prepare_path`], with a file's SHA-256 when `digest` and
    /// the runtime reports it (runtime protocol 1.21.0).
    pub(crate) async fn fs_prepare_path_digest(
        &self,
        path: &str,
        direction: FsDirection,
        digest: bool,
    ) -> Result<FsPrepareResult, String> {
        self.fs(
            method::FS_PREPARE_PATH,
            &FsPreparePathParams {
                path: path.to_owned(),
                direction,
                digest,
            },
        )
        .await
    }

    /// Whether the runtime renames, removes, and checks a write's
    /// `expect` (runtime protocol 1.21.0).
    pub(crate) fn manages_files(&self) -> bool {
        self.browse()
            && self.protocol_version().is_some_and(|version| {
                version
                    .shared_minor(cookie_agent_protocol::RUNTIME_PROTOCOL_VERSION)
                    .is_some_and(|minor| minor >= 21)
            })
    }

    /// `fs/*` with the runtime's coded failures told apart.
    async fn fs_coded<P, R>(&self, method: &str, params: &P) -> Result<R, FsFault>
    where
        P: serde::Serialize + Sync,
        R: serde::de::DeserializeOwned,
    {
        self.inner
            .request_within(method, params, FS_REQUEST_DEADLINE)
            .await
            .map_err(|error| fs_fault(&self.inner.runtime_id, &error))
    }

    /// Opens a prepared route to write what `expect` says must be there.
    pub(crate) async fn fs_write_open_expecting(
        &self,
        route: u64,
        kind: FsKind,
        overwrite: bool,
        size: Option<u64>,
        expect: Option<FsExpect>,
    ) -> Result<u64, FsFault> {
        let opened: FsHandle = self
            .fs_coded(
                method::FS_WRITE_OPEN,
                &FsWriteOpenParams {
                    route,
                    kind,
                    overwrite,
                    size,
                    expect,
                },
            )
            .await?;
        Ok(opened.handle)
    }

    /// `fs/write_commit` with a conflict told apart.
    pub(crate) async fn fs_write_commit_coded(
        &self,
        handle: u64,
        sha256: String,
    ) -> Result<FsWritten, FsFault> {
        self.fs_coded(
            method::FS_WRITE_COMMIT,
            &FsWriteCommitParams { handle, sha256 },
        )
        .await
    }

    /// Renames or moves `from` to `to` on the runtime (runtime protocol
    /// 1.21.0).
    pub(crate) async fn fs_rename(
        &self,
        from: &str,
        to: &str,
        replace: bool,
    ) -> Result<FsPathResult, FsFault> {
        self.fs_coded(
            method::FS_RENAME,
            &FsRenameParams {
                from: from.to_owned(),
                to: to.to_owned(),
                replace,
            },
        )
        .await
    }

    /// Removes `path` permanently (runtime protocol 1.21.0). A large
    /// folder takes long: no deadline.
    pub(crate) async fn fs_remove(&self, path: &str) -> Result<FsPathResult, FsFault> {
        self.inner
            .peer
            .request(
                method::FS_REMOVE,
                &FsRemoveParams {
                    path: path.to_owned(),
                },
            )
            .await
            .map_err(|error| fs_fault(&self.inner.runtime_id, &error))
    }

    /// One folder's entries.
    pub(crate) async fn fs_list(&self, params: &FsListParams) -> Result<FsListResult, String> {
        self.fs(method::FS_LIST, params).await
    }

    /// Makes one folder.
    pub(crate) async fn fs_mkdir(&self, path: &str) -> Result<FsMkdirResult, String> {
        self.fs(
            method::FS_MKDIR,
            &FsMkdirParams {
                path: path.to_owned(),
            },
        )
        .await
    }

    pub(crate) async fn fs_read_chunk(
        &self,
        handle: u64,
        max_bytes: u64,
    ) -> Result<FsReadChunkResult, String> {
        self.fs(
            method::FS_READ_CHUNK,
            &FsReadChunkParams { handle, max_bytes },
        )
        .await
    }

    /// Streams a read handle to the HTTP relay (PUT), returning the source
    /// summary. The relay supervises the body; the chunk deadline does not
    /// apply to this whole-file request.
    pub(crate) async fn fs_read_http(
        &self,
        handle: u64,
        ticket: String,
    ) -> Result<FsStreamSummary, FsHttpFault> {
        let params = FsReadHttpParams { handle, ticket };
        self.fs_http(method::FS_READ_HTTP, &params, &params.ticket)
            .await
    }

    /// Streams the relay's HTTP response (GET) into an open write handle.
    /// This does not verify or publish the destination.
    pub(crate) async fn fs_write_http(
        &self,
        handle: u64,
        ticket: String,
    ) -> Result<FsWriteHttpResult, FsHttpFault> {
        let params = FsWriteHttpParams { handle, ticket };
        self.fs_http(method::FS_WRITE_HTTP, &params, &params.ticket)
            .await
    }

    async fn fs_http<P, R>(&self, method: &str, params: &P, ticket: &str) -> Result<R, FsHttpFault>
    where
        P: serde::Serialize + Sync,
        R: serde::de::DeserializeOwned,
    {
        if !self.fs_http_transfer() {
            return Err(FsHttpFault::Unavailable(format!(
                "runtime `{}` did not negotiate HTTP transfers",
                self.runtime_id()
            )));
        }
        self.inner
            .peer
            .request(method, params)
            .await
            .map_err(|error| fs_http_fault(self.runtime_id(), &error, ticket))
    }

    pub(crate) async fn fs_write_open(
        &self,
        route: u64,
        kind: FsKind,
        overwrite: bool,
        size: Option<u64>,
    ) -> Result<u64, String> {
        let opened: FsHandle = self
            .fs(
                method::FS_WRITE_OPEN,
                &FsWriteOpenParams {
                    route,
                    kind,
                    overwrite,
                    size,
                    expect: None,
                },
            )
            .await?;
        Ok(opened.handle)
    }

    pub(crate) async fn fs_write_chunk(
        &self,
        handle: u64,
        offset: u64,
        data: String,
    ) -> Result<(), String> {
        let _: cookie_agent_protocol::runtime_protocol::Empty = self
            .fs(
                method::FS_WRITE_CHUNK,
                &FsWriteChunkParams {
                    handle,
                    offset,
                    data,
                },
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn fs_write_commit(
        &self,
        handle: u64,
        sha256: String,
    ) -> Result<FsWritten, String> {
        self.fs_write_commit_rpc(handle, sha256)
            .await
            .map_err(|error| fs_failure(self.runtime_id(), &error))
    }

    /// Commits a write handle, preserving the difference between a remote
    /// error and an uncertain outcome after loss of the reply.
    pub(crate) async fn fs_write_commit_rpc(
        &self,
        handle: u64,
        sha256: String,
    ) -> Result<FsWritten, RpcError> {
        self.inner
            .request_within(
                method::FS_WRITE_COMMIT,
                &FsWriteCommitParams { handle, sha256 },
                FS_REQUEST_DEADLINE,
            )
            .await
    }

    /// Releases a route or handle; a runtime that is gone has released it.
    pub(crate) async fn fs_close(&self, handle: u64) {
        let _: Result<cookie_agent_protocol::runtime_protocol::Empty, String> =
            self.fs(method::FS_CLOSE, &FsHandle { handle }).await;
    }

    /// Copies one route to another on the runtime's own machine. It has no
    /// deadline: a large folder takes long. Closing `to` stops it.
    pub(crate) async fn fs_copy(
        &self,
        from: u64,
        to: u64,
        overwrite: bool,
    ) -> Result<FsWritten, String> {
        self.inner
            .peer
            .request(
                method::FS_COPY,
                &FsCopyParams {
                    from,
                    to,
                    overwrite,
                },
            )
            .await
            .map_err(|error| fs_failure(&self.inner.runtime_id, &error))
    }
}

impl InstanceConnection {
    /// `fs/prepare` of `path` on the instance, for `direction`.
    pub(crate) async fn fs_prepare(
        &self,
        path: &str,
        direction: FsDirection,
    ) -> Result<FsPrepareResult, String> {
        let instance = self
            .instance
            .clone()
            .ok_or_else(|| "a plugin takes no transfers".to_owned())?;
        self.client
            .fs(
                method::FS_PREPARE,
                &FsPrepareParams {
                    instance,
                    path: path.to_owned(),
                    direction,
                },
            )
            .await
    }
}

/// A failed `fs/*` request, its runtime's coded failures told apart.
#[derive(Clone, Debug)]
pub(crate) enum FsFault {
    /// `fs_conflict`: what is at the path now.
    Conflict {
        detail: String,
        sha256: Option<String>,
        modified: Option<String>,
    },
    /// `fs_cross_device`.
    CrossDevice(String),
    Other(String),
}

impl std::fmt::Display for FsFault {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict { detail, .. } | Self::CrossDevice(detail) | Self::Other(detail) => {
                formatter.write_str(detail)
            }
        }
    }
}

impl From<FsFault> for String {
    fn from(fault: FsFault) -> Self {
        fault.to_string()
    }
}

fn fs_fault(runtime_id: &str, error: &cookie_agent_runtime_api::rpc::RpcError) -> FsFault {
    let detail = fs_failure(runtime_id, error);
    let cookie_agent_runtime_api::rpc::RpcError::Remote {
        data: Some(data), ..
    } = error
    else {
        return FsFault::Other(detail);
    };
    let text = |name: &str| {
        data.get(name)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    match data.get("code").and_then(serde_json::Value::as_str) {
        Some("fs_conflict") => FsFault::Conflict {
            detail,
            sha256: text("sha256"),
            modified: text("modified"),
        },
        Some("fs_cross_device") => FsFault::CrossDevice(detail),
        _ => FsFault::Other(detail),
    }
}

/// What a whole-file HTTP leg failed with. An unavailable route is a
/// fallback candidate only when the relay independently confirms that no
/// bytes flowed and both handles can still be used.
#[derive(Debug, thiserror::Error)]
pub(crate) enum FsHttpFault {
    #[error("{0}")]
    Unavailable(String),
    #[error("{0}")]
    Other(String),
}

fn fs_http_fault(runtime_id: &str, error: &RpcError, ticket: &str) -> FsHttpFault {
    let detail = fs_failure(runtime_id, error);
    let detail = if ticket.is_empty() {
        detail
    } else {
        detail.replace(ticket, "<redacted>")
    };
    if matches!(error, RpcError::Remote { data: Some(data), .. }
        if data.get("code").and_then(serde_json::Value::as_str)
            == Some(cookie_agent_protocol::errors::FS_HTTP_UNAVAILABLE.code))
    {
        FsHttpFault::Unavailable(detail)
    } else {
        FsHttpFault::Other(detail)
    }
}

/// What the model reads of a failed `fs/*` request: the runtime's detail
/// when it gave one.
fn fs_failure(runtime_id: &str, error: &cookie_agent_runtime_api::rpc::RpcError) -> String {
    match error {
        cookie_agent_runtime_api::rpc::RpcError::Remote { message, data, .. } => data
            .as_ref()
            .and_then(|data| data.get("detail"))
            .and_then(serde_json::Value::as_str)
            .map_or_else(|| message.clone(), str::to_owned),
        other => format!("runtime `{runtime_id}`: {other}"),
    }
}

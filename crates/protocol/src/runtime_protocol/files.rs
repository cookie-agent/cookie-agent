//! The `fs/*` requests of a transfer (runtime protocol 1.13.0,
//! `docs/site/specs/machines-on-demand.md` section 6.3). The daemon makes
//! them of a runtime that reported `files` in its `runtime/initialize`
//! result and relays the bytes between two runtimes a chunk at a time,
//! storing none of them. When both peers negotiate [`FS_HTTP_TRANSFER`]
//! (1.24.0), files can instead move in two concurrent HTTP bodies.
//!
//! A path is prepared once (`fs/prepare`): the runtime normalizes it as the
//! file tools do and resolves its route, which later requests use, so a link
//! retargeted after approval does not redirect the transfer. A folder moves
//! as a tar stream: regular files, folders, and symbolic links, with mode
//! bits and modification times and no owners.
//!
//! A runtime that also reports `browse` (runtime protocol 1.20.0,
//! `docs/site/specs/file-browsing.md` section 4) lists folders
//! (`fs/list`), makes them (`fs/mkdir`), prepares an absolute or `~` path
//! without an instance (`fs/prepare_path`), and reads a range of a file.

use serde::{Deserialize, Serialize};

/// An initialize feature (runtime protocol 1.24.0). The daemon offers it
/// on connections whose listener serves the HTTP relay. A runtime with
/// `files` echoes it only if it can derive the relay endpoint from its
/// WebSocket connection, and the shared protocol supports the feature.
pub const FS_HTTP_TRANSFER: &str = "fs_http_transfer";

/// First runtime protocol version with [`FS_HTTP_TRANSFER`].
pub const FS_HTTP_TRANSFER_SINCE: crate::SemVer = crate::SemVer::new(1, 24, 0);

/// The HTTP relay path, appended to the daemon's configured base path.
/// The runtime derives the origin and base path locally from its
/// WebSocket connection, never from an `fs/*` request or HTTP redirect.
pub const FS_HTTP_TRANSFER_PATH: &str = "/_cookie/transfer";

/// The most bytes one `fs/read_chunk` returns, and one `fs/write_chunk`
/// takes.
pub const MAX_FS_CHUNK_BYTES: u64 = 1024 * 1024;

/// What a transfer does with a prepared path.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FsDirection {
    /// The source: the path must exist.
    Read,
    /// The destination: the path may exist, and its parents need not.
    Write,
}

/// A file, or a folder moved with everything below it.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FsKind {
    File,
    Folder,
}

impl FsKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Folder => "folder",
        }
    }
}

/// `fs/prepare`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub struct FsPrepareParams {
    /// The open instance whose workspace a relative path resolves against.
    pub instance: String,
    /// As the model wrote it; a leading `~` is the runtime's home.
    pub path: String,
    pub direction: FsDirection,
}

/// `fs/prepare_path` (runtime protocol 1.20.0, a runtime that reports
/// `browse`): `fs/prepare` of a path outside any instance, for browsing.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub struct FsPreparePathParams {
    /// Absolute, or starting with `~`, the runtime's home; a relative path
    /// fails.
    pub path: String,
    pub direction: FsDirection,
    /// Also report a file's [`FsPrepareResult::sha256`], when it is at
    /// most [`MAX_FS_DIGEST_BYTES`] (runtime protocol 1.21.0).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub digest: bool,
}

/// The largest file whose SHA-256 `fs/prepare_path` reports with
/// `digest`: as large as `file.write` writes.
pub const MAX_FS_DIGEST_BYTES: u64 = 8 * 1024 * 1024;

/// What `fs/prepare` resolved.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub struct FsPrepareResult {
    /// The route, until `fs/close` or an open consumes it.
    pub route: u64,
    /// The path made absolute and normalized lexically, as a result shows
    /// it.
    pub path: String,
    /// The path as a `read` or `write` rule matches it: as written,
    /// normalized lexically against the workspace, never resolved through
    /// symbolic links.
    pub label: String,
    /// Identifies the location the route resolved to, for approval
    /// bindings.
    pub binding: String,
    /// What is at the path: the source's kind, or what already exists at
    /// the destination (absent when nothing does).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<FsKind>,
    /// A file's size in bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// When what is at the path was last modified, RFC 3339 in UTC
    /// (runtime protocol 1.20.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified: Option<String>,
    /// A file's SHA-256, lowercase hex, with `fs/prepare_path`'s `digest`
    /// (runtime protocol 1.21.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// `fs/read_open`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub struct FsReadOpenParams {
    /// A route `fs/prepare` returned for reading; opening consumes it.
    pub route: u64,
    /// For a file: the first byte to read (runtime protocol 1.20.0). Past
    /// the end reads nothing. Refused for a folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    /// For a file: the most bytes to read from `offset`; the rest of the
    /// file when absent. Refused for a folder. The stream's summary then
    /// describes the range read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length: Option<u64>,
}

/// What `fs/read_open` opened.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub struct FsReadOpenResult {
    pub handle: u64,
    pub kind: FsKind,
    /// A file's size in bytes; a folder's is known at its end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

/// `fs/read_chunk`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub struct FsReadChunkParams {
    pub handle: u64,
    /// At most [`MAX_FS_CHUNK_BYTES`].
    pub max_bytes: u64,
}

/// The next bytes of a read handle.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub struct FsReadChunkResult {
    /// Standard base64; empty at the end.
    pub data: String,
    /// No bytes follow these.
    pub eof: bool,
    /// At the end: what the stream held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<FsStreamSummary>,
}

/// What a read stream held, at its end.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub struct FsStreamSummary {
    /// SHA-256 of the stream, lowercase hex: a file's own digest, or the
    /// tar stream's for a folder.
    pub sha256: String,
    /// The file's bytes, or the folder's files' bytes together.
    pub bytes: u64,
    /// Files in it: 1 for a file.
    pub files: u64,
    /// Entries of a folder left out: devices, sockets, and FIFOs.
    #[serde(default)]
    pub skipped: u64,
}

/// `fs/read_http`: stream a regular file to the relay in one PUT request.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FsReadHttpParams {
    /// An open regular-file read handle, not a route or a path.
    pub handle: u64,
    /// Single-use upload ticket; send as `Authorization: Bearer`, never in
    /// the URL.
    pub ticket: String,
}

impl std::fmt::Debug for FsReadHttpParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FsReadHttpParams")
            .field("handle", &self.handle)
            .field("ticket", &"<redacted>")
            .finish()
    }
}

/// `fs/write_http`: stream the relay's GET body into a temporary file.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FsWriteHttpParams {
    /// An open regular-file write handle, not a route or a path.
    pub handle: u64,
    /// Single-use download ticket; send as `Authorization: Bearer`, never in
    /// the URL.
    pub ticket: String,
}

impl std::fmt::Debug for FsWriteHttpParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FsWriteHttpParams")
            .field("handle", &self.handle)
            .field("ticket", &"<redacted>")
            .finish()
    }
}

/// What `fs/write_http` received. The handle is not committed; only
/// `fs/write_commit` verifies the digest and publishes the file.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub struct FsWriteHttpResult {
    /// The number of bytes written into the open handle.
    pub bytes: u64,
}

/// `fs/write_open`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub struct FsWriteOpenParams {
    /// A route `fs/prepare` returned for writing; opening consumes it.
    pub route: u64,
    pub kind: FsKind,
    /// Replace an existing file, or merge into an existing folder; without
    /// it an existing destination fails the open.
    #[serde(default)]
    pub overwrite: bool,
    /// The bytes to come, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// What must be at the destination, checked at the open and again at
    /// the commit, just before the file is put in place; a mismatch fails
    /// with `fs_conflict` (runtime protocol 1.21.0). `sha256` replaces the
    /// file without `overwrite`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect: Option<FsExpect>,
}

/// What a write expects at its destination (runtime protocol 1.21.0).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub struct FsExpect {
    /// The file must still hold this content: its SHA-256, lowercase hex.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// Nothing may be at the path.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub absent: bool,
}

/// `fs/close`, and the result of `fs/write_open`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub struct FsHandle {
    /// A route or an open handle.
    pub handle: u64,
}

/// `fs/write_chunk`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub struct FsWriteChunkParams {
    pub handle: u64,
    /// Bytes the handle has taken before these: chunks come in order.
    pub offset: u64,
    /// Standard base64, at most [`MAX_FS_CHUNK_BYTES`] decoded.
    pub data: String,
}

/// `fs/write_commit`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub struct FsWriteCommitParams {
    pub handle: u64,
    /// The source's [`FsStreamSummary::sha256`]; a mismatch fails the
    /// commit and removes what was written.
    pub sha256: String,
}

/// What a commit or a copy put in place.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub struct FsWritten {
    /// The destination, as the runtime spells it.
    pub path: String,
    /// The file's bytes, or the folder's files' bytes together.
    pub bytes: u64,
    /// Files written: 1 for a file.
    pub files: u64,
    /// The stream's SHA-256, lowercase hex.
    pub sha256: String,
    /// Entries of a folder left out: links that may lead outside it, and,
    /// for `fs/copy`, the source's devices, sockets, and FIFOs.
    #[serde(default)]
    pub skipped: u64,
}

/// `fs/copy`: both routes of one runtime.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub struct FsCopyParams {
    /// A route prepared for reading.
    pub from: u64,
    /// A route prepared for writing.
    pub to: u64,
    #[serde(default)]
    pub overwrite: bool,
}

/// The most entries one `fs/list` returns.
pub const MAX_FS_LIST_ENTRIES: u32 = 5000;

/// `fs/list` (runtime protocol 1.20.0): one folder's entries.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub struct FsListParams {
    /// Absolute, or starting with `~`, the runtime's home.
    pub path: String,
    /// List names that start with `.`.
    #[serde(default)]
    pub hidden: bool,
    /// Keep the names that contain it, any case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<String>,
    /// The most entries to return, at most [`MAX_FS_LIST_ENTRIES`], which
    /// is also the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// List folders and links to folders only; `total` still counts the
    /// rest.
    #[serde(default)]
    pub folders_only: bool,
    /// Say of each folder whether it holds `.git` or `AGENTS.md`.
    #[serde(default)]
    pub marks: bool,
}

/// What `fs/list` found.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub struct FsListResult {
    /// The folder, absolute and normalized lexically.
    pub path: String,
    /// Folders and links to folders first, then the rest, each by name in
    /// byte order.
    pub entries: Vec<FsEntry>,
    /// Entries that matched `hidden` and `filter`, before `limit` and
    /// `folders_only`.
    pub total: u64,
    /// Entries were left out at `limit`.
    #[serde(default)]
    pub truncated: bool,
}

/// What an entry of a folder is.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FsEntryKind {
    File,
    Folder,
    /// A symbolic link; [`FsEntry::target_kind`] says what it leads to.
    Link,
    /// A device, socket, or FIFO, or an entry that could not be read.
    Other,
}

/// What marks a folder as a project root.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FsMark {
    /// It holds `.git`.
    Git,
    /// It holds `AGENTS.md`.
    Agents,
}

/// One entry of a folder.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub struct FsEntry {
    pub name: String,
    pub kind: FsEntryKind,
    /// A file's size in bytes, or a link to a file's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// RFC 3339 in UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified: Option<String>,
    /// For a link: what it leads to; absent when it leads nowhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_kind: Option<FsKind>,
    /// For a link: its target, as written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// With `marks`, for a folder or a link to one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub marks: Vec<FsMark>,
}

/// `fs/mkdir` (runtime protocol 1.20.0): one new folder, whose parent
/// exists and whose path nothing holds yet.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub struct FsMkdirParams {
    /// Absolute, or starting with `~`.
    pub path: String,
}

/// The folder `fs/mkdir` made.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub struct FsMkdirResult {
    /// Absolute and normalized lexically.
    pub path: String,
}

/// `fs/rename` (runtime protocol 1.21.0): renames or moves a file, folder,
/// or link within the runtime's files with one `rename(2)`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub struct FsRenameParams {
    /// Absolute, or starting with `~`.
    pub from: String,
    /// Absolute, or starting with `~`; its folder must exist.
    pub to: String,
    /// Replace what is at `to`; without it an existing `to` fails with
    /// `fs_conflict`. Across devices it fails with `fs_cross_device`.
    #[serde(default)]
    pub replace: bool,
}

/// `fs/rename`'s and `fs/remove`'s answer.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub struct FsPathResult {
    /// The path renamed to, or removed, absolute and normalized lexically.
    pub path: String,
}

/// `fs/remove` (runtime protocol 1.21.0): removes a file or link, or a
/// folder with everything below it, permanently. A link is removed, never
/// what it leads to.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub struct FsRemoveParams {
    /// Absolute, or starting with `~`.
    pub path: String,
}

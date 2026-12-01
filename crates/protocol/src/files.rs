//! Browsing a machine's files (client protocol 1.112.0,
//! `docs/site/specs/file-browsing.md` section 5): `files.list`,
//! `files.read`, `files.urls`, `files.mkdir`, and (1.113.0)
//! `files.save_asset`, for owner connections only. Each names where to act
//! by a machine, which the daemon serves through a runtime of it that
//! reports `browse`, or by one runtime; with `session` (1.113.0), a runtime
//! the session's tree reaches, a temporary runtime's own container
//! included. With 1.114.0 it also changes them: `files.write`,
//! `files.rename`, and `files.remove`; with 1.115.0 it copies, moves, and
//! uploads them as operations that run in the daemon (`files.copy`,
//! `files.move`, `files.upload.*`, `files.ops`, `files.op.*`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::runtime_protocol::{FsEntry, FsEntryKind, FsKind, FsMark};
use crate::{MachineName, RuntimeId};

pub const FILES_LIST_METHOD: &str = "files.list";
pub const FILES_READ_METHOD: &str = "files.read";
pub const FILES_URLS_METHOD: &str = "files.urls";
pub const FILES_MKDIR_METHOD: &str = "files.mkdir";
pub const FILES_SAVE_ASSET_METHOD: &str = "files.save_asset";
pub const FILES_WRITE_METHOD: &str = "files.write";
pub const FILES_RENAME_METHOD: &str = "files.rename";
pub const FILES_REMOVE_METHOD: &str = "files.remove";
pub const FILES_COPY_METHOD: &str = "files.copy";
pub const FILES_MOVE_METHOD: &str = "files.move";
pub const FILES_UPLOAD_BEGIN_METHOD: &str = "files.upload.begin";
pub const FILES_UPLOAD_CHUNK_METHOD: &str = "files.upload.chunk";
pub const FILES_UPLOAD_FINISH_METHOD: &str = "files.upload.finish";
pub const FILES_OP_RESOLVE_METHOD: &str = "files.op.resolve";
pub const FILES_OP_CANCEL_METHOD: &str = "files.op.cancel";
pub const FILES_OPS_METHOD: &str = "files.ops";
/// daemon → client: an operation changed (its whole state).
pub const FILES_OP_CHANGED_METHOD: &str = "files.op.changed";
/// The most bytes one `files.write` writes, decoded.
pub const FILES_WRITE_MAX_BYTES: u64 = 8 * 1024 * 1024;
/// The most bytes one `files.read` returns.
pub const FILES_READ_MAX_BYTES: u64 = 1024 * 1024;
/// The most items one `files.urls` names.
pub const FILES_URLS_MAX: usize = 64;

/// `files.list`: one folder's entries.
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilesListParams {
    /// The machine, when its runtimes see the same files; give `runtime`
    /// otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<MachineName>,
    /// One runtime: for a machine whose runtimes do not share files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeId>,
    /// The session whose tree reaches `runtime`, for a runtime that runs
    /// one process per session tree (client protocol 1.113.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<crate::SessionId>,
    /// Absolute, or starting with `~`, the runtime's home.
    pub path: String,
    /// List names that start with `.`.
    #[serde(default)]
    pub hidden: bool,
    /// Keep the names that contain it, any case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<String>,
    /// Folders and links to folders only; `total` still counts the rest.
    #[serde(default)]
    pub folders_only: bool,
    /// Mark folders that hold `.git` or `AGENTS.md`.
    #[serde(default)]
    pub marks: bool,
}

/// What `files.list` found.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct FilesListResult {
    /// The machine the runtime belongs to, when the daemon can tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<MachineName>,
    /// The runtime that listed it.
    pub runtime: RuntimeId,
    /// The folder, absolute and normalized lexically.
    pub path: String,
    /// The runtime's home, for showing paths as `~/…`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
    /// The folder above, absent at the root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Folders and links to folders first, then the rest, by name.
    pub entries: Vec<FileEntry>,
    /// Entries that matched `hidden` and `filter`.
    pub total: u64,
    /// Entries were left out: the runtime lists at most 5000.
    #[serde(default)]
    pub truncated: bool,
}

/// What an entry of a folder is.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FileEntryKind {
    File,
    Folder,
    /// A symbolic link; `target_kind` says what it leads to.
    Link,
    /// A device, socket, or FIFO, or an entry that could not be read.
    Other,
}

/// What a link leads to.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    File,
    Folder,
}

/// What marks a folder as a project root.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FileMark {
    /// It holds `.git`.
    Git,
    /// It holds `AGENTS.md`.
    Agents,
}

/// One entry of a folder.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct FileEntry {
    pub name: String,
    pub kind: FileEntryKind,
    /// A file's size in bytes, or a link to a file's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// RFC 3339 in UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified: Option<String>,
    /// For a link: what it leads to; absent when it leads nowhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_kind: Option<FileKind>,
    /// For a link: its target, as written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// With `marks`, for a folder or a link to one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub marks: Vec<FileMark>,
}

impl From<FsEntry> for FileEntry {
    fn from(entry: FsEntry) -> Self {
        let kind_of = |kind: FsKind| match kind {
            FsKind::File => FileKind::File,
            FsKind::Folder => FileKind::Folder,
        };
        Self {
            name: entry.name,
            kind: match entry.kind {
                FsEntryKind::File => FileEntryKind::File,
                FsEntryKind::Folder => FileEntryKind::Folder,
                FsEntryKind::Link => FileEntryKind::Link,
                FsEntryKind::Other => FileEntryKind::Other,
            },
            size: entry.size,
            modified: entry.modified,
            target_kind: entry.target_kind.map(kind_of),
            target: entry.target,
            marks: entry
                .marks
                .into_iter()
                .map(|mark| match mark {
                    FsMark::Git => FileMark::Git,
                    FsMark::Agents => FileMark::Agents,
                })
                .collect(),
        }
    }
}

/// `files.read`: bytes of a file.
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilesReadParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<MachineName>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeId>,
    /// The session whose tree reaches `runtime`, for a runtime that runs
    /// one process per session tree (client protocol 1.113.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<crate::SessionId>,
    /// Absolute, or starting with `~`.
    pub path: String,
    /// The first byte to read.
    #[serde(default)]
    pub offset: u64,
    /// At most [`FILES_READ_MAX_BYTES`], which is also the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
    /// Also report the whole file's SHA-256, for a file of at most
    /// [`FILES_WRITE_MAX_BYTES`], which a later `files.write` expects
    /// (client protocol 1.114.0).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub digest: bool,
}

/// The bytes `files.read` read.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct FilesReadResult {
    /// Standard base64.
    pub data: String,
    /// The whole file's size in bytes.
    pub size: u64,
    /// RFC 3339 in UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified: Option<String>,
    /// From the file's first bytes, then its name's extension.
    pub media_type: String,
    /// No bytes of the file follow these.
    pub eof: bool,
    /// With `digest`: the whole file's SHA-256, lowercase hex.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// `files.urls`: HTTP addresses of files, under `/m/`.
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilesUrlsParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<MachineName>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeId>,
    /// The session whose tree reaches `runtime`, for a runtime that runs
    /// one process per session tree (client protocol 1.113.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<crate::SessionId>,
    #[schemars(length(max = FILES_URLS_MAX))]
    pub items: Vec<FilesUrlItem>,
}

/// One file to make an address of.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilesUrlItem {
    /// Absolute, or starting with `~`.
    pub path: String,
    #[serde(default)]
    pub scope: FilesUrlScope,
}

/// What a URL reaches.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FilesUrlScope {
    /// The file and nothing else.
    #[default]
    File,
    /// Every file below the file's folder: for an HTML page that loads the
    /// files beside it. The runtime's home and `/` are never given this
    /// scope; such a page gets `file`.
    Folder,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct FilesUrlsResult {
    /// One per item, in order; `None` for one the daemon cannot serve.
    pub urls: Vec<Option<FilesUrl>>,
}

/// Where a file is served.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct FilesUrl {
    /// From the daemon's root, without a leading `/`: the file's URL.
    pub path: String,
    /// For `folder` scope: the folder's URL, ending in `/`, for a page's
    /// `<base>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// When the URL stops working; ask again before.
    pub expires_at: jiff::Timestamp,
}

/// `files.mkdir`: one new folder, whose parent exists.
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilesMkdirParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<MachineName>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeId>,
    /// The session whose tree reaches `runtime`, for a runtime that runs
    /// one process per session tree (client protocol 1.113.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<crate::SessionId>,
    /// Absolute, or starting with `~`.
    pub path: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct FilesMkdirResult {
    /// The new folder, absolute.
    pub path: String,
}

/// `files.save_asset` (client protocol 1.113.0): a file or folder of a
/// machine saved as an asset of `session`'s tree, or of its project.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilesSaveAssetParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<MachineName>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeId>,
    /// The session whose assets get it; it also reaches a runtime that runs
    /// one process per session tree.
    pub session: crate::SessionId,
    /// Absolute, or starting with `~`.
    pub path: String,
    /// The session tree's own (the default), or the project's.
    #[serde(default)]
    pub scope: crate::AssetScope,
    /// The asset's title; the file's name when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct FilesSaveAssetResult {
    pub asset: crate::Asset,
}

/// What a `files.write` expects at its path (client protocol 1.114.0).
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilesExpect {
    /// The file must still hold this content: the SHA-256 `files.read`
    /// reported, lowercase hex.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// Nothing may be at the path: a new file.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub absent: bool,
}

/// `files.write`: a whole file, written in place once it has all arrived.
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilesWriteParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<MachineName>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<crate::SessionId>,
    /// Absolute, or starting with `~`.
    pub path: String,
    /// The whole file, standard base64, at most [`FILES_WRITE_MAX_BYTES`]
    /// decoded.
    pub data: String,
    /// Checked just before the file is put in place; a mismatch answers
    /// `fs_conflict` with what is there now. Without it the file is
    /// replaced whatever it holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect: Option<FilesExpect>,
}

/// What `files.write` put in place.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct FilesWriteResult {
    /// Absolute and normalized lexically.
    pub path: String,
    /// Its SHA-256, lowercase hex, which the next write expects.
    pub sha256: String,
    pub size: u64,
    /// RFC 3339 in UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified: Option<String>,
}

/// `files.rename`: a new name in the same folder.
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilesRenameParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<MachineName>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<crate::SessionId>,
    /// Absolute, or starting with `~`.
    pub path: String,
    /// The new name: no `/`, not `.` or `..`. Something already named so
    /// answers `fs_conflict`.
    pub name: String,
}

/// What `files.rename` renamed to.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct FilesRenameResult {
    /// Absolute and normalized lexically.
    pub path: String,
}

/// `files.remove`: files and folders, with everything below them,
/// permanently.
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilesRemoveParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<MachineName>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<crate::SessionId>,
    /// Each absolute, or starting with `~`.
    #[schemars(length(min = 1, max = FILES_URLS_MAX))]
    pub paths: Vec<String>,
}

/// What `files.remove` removed, and what it could not.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct FilesRemoveResult {
    pub removed: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed: Vec<FilesRemoveFailure>,
}

/// A path `files.remove` could not remove, or not all of.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct FilesRemoveFailure {
    pub path: String,
    /// The system's reason, naming the first path that stayed.
    pub error: String,
}

/// Where a copy, move, or upload acts: a machine or runtime, and the
/// session whose tree reaches it (client protocol 1.115.0).
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilesSources {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<MachineName>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<crate::SessionId>,
    /// Files and folders, each absolute or starting with `~`.
    #[schemars(length(min = 1, max = FILES_URLS_MAX))]
    pub paths: Vec<String>,
}

/// The folder a copy, move, or upload puts its items in.
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilesDestination {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<MachineName>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<crate::SessionId>,
    /// A folder, absolute or starting with `~`.
    pub path: String,
}

/// `files.copy` and `files.move`: each source into the destination folder
/// under its own name.
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilesCopyParams {
    pub from: FilesSources,
    pub to: FilesDestination,
}

/// The operation `files.copy`, `files.move`, or `files.upload.begin`
/// started.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct FilesOpResult {
    pub op: FilesOp,
}

/// One file of an upload.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilesUploadItem {
    /// Relative to the destination folder, `/`-separated, so a dropped
    /// folder keeps its tree; no `..`.
    pub path: String,
    pub size: u64,
}

/// `files.upload.begin`: files from the client, into a folder.
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilesUploadBeginParams {
    pub to: FilesDestination,
    #[schemars(length(min = 1, max = FILES_UPLOAD_MAX_ITEMS))]
    pub items: Vec<FilesUploadItem>,
}

/// The most files one upload sends.
pub const FILES_UPLOAD_MAX_ITEMS: usize = 10_000;

/// The upload, and where each item's bytes go over HTTP.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct FilesUploadBeginResult {
    pub op: FilesOp,
    /// One per item, in order: the path from the daemon's root, without a
    /// leading `/`, to `PUT` its bytes to.
    pub urls: Vec<String>,
}

/// `files.upload.chunk`: an item's next bytes, when HTTP does not work.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilesUploadChunkParams {
    pub op: String,
    /// The item's index in `files.upload.begin`'s `items`.
    pub item: u32,
    /// The bytes of the item sent before these; `0` starts it.
    pub offset: u64,
    /// Standard base64, at most 1 MiB decoded.
    pub data: String,
}

/// `files.upload.finish`: puts one item in place once all its bytes came.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilesUploadFinishParams {
    pub op: String,
    pub item: u32,
}

/// Where an uploaded item went, or that it was skipped.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct FilesUploadItemResult {
    /// Absent when the item was skipped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// What a conflict is answered with.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FilesConflictChoice {
    /// Replace the file there, or merge into the folder there.
    Replace,
    /// Put the new item beside it as `name (2).ext`.
    KeepBoth,
    /// Leave this item out.
    Skip,
}

/// `files.op.resolve`: the answer to the conflict an operation waits on.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilesOpResolveParams {
    pub op: String,
    pub choice: FilesConflictChoice,
    /// The same answer for every later conflict of the operation.
    #[serde(default)]
    pub all: bool,
}

/// `files.op.cancel`.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilesOpRef {
    pub op: String,
}

/// `files.ops`: the operations running, and those that ended in the last
/// hour.
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilesOpsParams {}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct FilesOpsResult {
    /// Newest first.
    pub ops: Vec<FilesOp>,
}

/// What an operation does.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FilesOpKind {
    Copy,
    Move,
    Upload,
}

/// Where an operation is.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FilesOpState {
    Running,
    /// Waiting on `files.op.resolve` for [`FilesOp::conflict`].
    Conflict,
    /// Every item is in place, skipped, or failed.
    Done,
    /// It stopped: a failure no item could go on after, or an upload whose
    /// connection closed.
    Failed,
    Cancelled,
}

/// One side of an operation, as clients show it.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct FilesOpPlace {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<MachineName>,
    pub runtime: RuntimeId,
    /// The destination folder, or for a copy or move the sources' first
    /// path.
    pub path: String,
}

/// An item whose destination exists.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct FilesOpConflict {
    /// The source item: a path, or an upload's relative path.
    pub item: String,
    /// What is at the destination.
    pub path: String,
    pub kind: FileKind,
}

/// An item that failed.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct FilesOpFailure {
    pub item: String,
    pub error: String,
}

/// A copy, move, or upload, as `files.ops` lists it and
/// `files.op.changed` announces it.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct FilesOp {
    /// `fop_` and 12 hex digits.
    pub op: String,
    pub kind: FilesOpKind,
    pub state: FilesOpState,
    /// Absent for an upload, whose items come from the client.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<FilesOpPlace>,
    pub to: FilesOpPlace,
    pub items_total: u64,
    /// Items in place, skipped, or failed.
    pub items_done: u64,
    /// Absent while a folder's size is unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_total: Option<u64>,
    pub bytes_done: u64,
    /// The item being worked on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict: Option<FilesOpConflict>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<FilesOpFailure>,
    /// Items left out by a `skip`.
    #[serde(default)]
    pub skipped: u64,
    pub started_at: jiff::Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<jiff::Timestamp>,
}

/// The answer to `files.upload.chunk`, `files.op.resolve`, and
/// `files.op.cancel`.
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct FilesAck {}

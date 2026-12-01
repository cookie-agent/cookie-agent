//! Copies, moves, and uploads of a machine's files
//! (`docs/site/specs/file-browsing.md` sections 5 and 6.4): operations
//! that take time, run in the daemon, and outlive the connection that
//! started them, except an upload, whose bytes come from its page. Each
//! item goes into the destination folder under its own name; one whose
//! name is taken there pauses the operation until `files.op.resolve`
//! answers.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use base64::Engine as _;
use cookie_agent_protocol::{
    FileKind, FilesConflictChoice, FilesCopyParams, FilesDestination, FilesOp, FilesOpConflict,
    FilesOpFailure, FilesOpKind, FilesOpPlace, FilesOpResolveParams, FilesOpResult, FilesOpState,
    FilesOpsResult, FilesUploadBeginParams, FilesUploadItemResult,
    runtime_protocol::{FsDirection, FsKind, MAX_FS_CHUNK_BYTES},
};
use sha2::{Digest as _, Sha256};
use tokio_util::sync::CancellationToken;

use super::files_api::{FilesError, FilesRuntime};
use super::{Engine, EngineError};
use crate::runtimes::{FsFault, RuntimeClient};

/// How long an ended operation stays in `files.ops`.
const ENDED_KEPT: Duration = Duration::from_secs(60 * 60);
/// The least time between two progress notices of one operation; a change
/// of state is announced at once.
const NOTICE_EVERY: Duration = Duration::from_millis(250);

/// The daemon's operations, and the channel their changes go out on.
pub(crate) struct FilesOps {
    ops: Mutex<HashMap<String, Arc<OpSlot>>>,
    changed: tokio::sync::broadcast::Sender<FilesOp>,
}

impl Default for FilesOps {
    fn default() -> Self {
        Self {
            ops: Mutex::default(),
            changed: tokio::sync::broadcast::channel(256).0,
        }
    }
}

/// One operation.
struct OpSlot {
    state: Mutex<OpState>,
    /// Woken when a conflict is answered.
    answered: tokio::sync::Notify,
    cancel: CancellationToken,
}

struct OpState {
    op: FilesOp,
    ended: Option<Instant>,
    noticed: Option<Instant>,
    /// The answer to the conflict waited on, until it is taken.
    answer: Option<FilesConflictChoice>,
    /// The answer for every later conflict.
    always: Option<FilesConflictChoice>,
    /// An upload's: the connection its bytes come from, where its items
    /// go, and each item.
    upload: Option<Upload>,
}

struct Upload {
    connection: u64,
    to: Arc<FilesRuntime>,
    folder: String,
    items: Vec<UploadItem>,
}

struct UploadItem {
    path: String,
    size: u64,
    /// The answer to its conflict, once given.
    choice: Option<FilesConflictChoice>,
    done: bool,
    /// The writer `files.upload.chunk` fills.
    writer: Option<Arc<tokio::sync::Mutex<ItemWriter>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl OpSlot {
    fn snapshot(&self) -> FilesOp {
        lock(&self.state).op.clone()
    }
}

impl FilesOps {
    fn insert(&self, op: FilesOp, upload: Option<Upload>) -> Arc<OpSlot> {
        let slot = Arc::new(OpSlot {
            state: Mutex::new(OpState {
                op: op.clone(),
                ended: None,
                noticed: Some(Instant::now()),
                answer: None,
                always: None,
                upload,
            }),
            answered: tokio::sync::Notify::new(),
            cancel: CancellationToken::new(),
        });
        let mut ops = lock(&self.ops);
        ops.retain(|_, slot| {
            lock(&slot.state)
                .ended
                .is_none_or(|ended| ended.elapsed() < ENDED_KEPT)
        });
        ops.insert(op.op.clone(), Arc::clone(&slot));
        drop(ops);
        let _ = self.changed.send(op);
        slot
    }

    fn get(&self, op: &str) -> Result<Arc<OpSlot>, FilesError> {
        lock(&self.ops)
            .get(op)
            .cloned()
            .ok_or_else(|| FilesError::Invalid(format!("there is no operation {op}")))
    }

    /// Changes `slot`'s operation and announces it: at once when `now`,
    /// else at most every [`NOTICE_EVERY`].
    fn update(&self, slot: &OpSlot, now: bool, change: impl FnOnce(&mut FilesOp)) {
        let mut state = lock(&slot.state);
        let before = state.op.state;
        change(&mut state.op);
        let ending = matches!(
            state.op.state,
            FilesOpState::Done | FilesOpState::Failed | FilesOpState::Cancelled
        );
        if ending && state.ended.is_none() {
            state.ended = Some(Instant::now());
            state.op.ended_at = Some(jiff::Timestamp::now());
            state.op.current = None;
            state.op.conflict = None;
        }
        let due = now
            || state.op.state != before
            || state
                .noticed
                .is_none_or(|noticed| noticed.elapsed() >= NOTICE_EVERY);
        if due {
            state.noticed = Some(Instant::now());
            let op = state.op.clone();
            drop(state);
            let _ = self.changed.send(op);
        }
    }

    /// Ends `slot`'s operation as its items left it, unless it ended.
    fn finish(&self, slot: &OpSlot) {
        let cancelled = slot.cancel.is_cancelled();
        self.update(slot, true, |op| {
            if matches!(op.state, FilesOpState::Running | FilesOpState::Conflict) {
                op.state = if cancelled {
                    FilesOpState::Cancelled
                } else {
                    FilesOpState::Done
                };
            }
        });
    }

    /// Waits for the answer to a conflict at `path`, or takes the one given
    /// for every conflict; `None` when the operation was cancelled.
    async fn ask(
        &self,
        slot: &OpSlot,
        item: &str,
        path: &str,
        kind: FsKind,
    ) -> Option<FilesConflictChoice> {
        let always = lock(&slot.state).always;
        if let Some(always) = always {
            return Some(always);
        }
        let conflict = FilesOpConflict {
            item: item.to_owned(),
            path: path.to_owned(),
            kind: file_kind(kind),
        };
        self.update(slot, true, |op| {
            op.state = FilesOpState::Conflict;
            op.conflict = Some(conflict);
        });
        loop {
            let answered = slot.answered.notified();
            let answer = lock(&slot.state).answer.take();
            if let Some(answer) = answer {
                self.update(slot, true, |op| {
                    op.state = FilesOpState::Running;
                    op.conflict = None;
                });
                return Some(answer);
            }
            tokio::select! {
                () = answered => {}
                () = slot.cancel.cancelled() => return None,
            }
        }
    }
}

fn file_kind(kind: FsKind) -> FileKind {
    match kind {
        FsKind::File => FileKind::File,
        FsKind::Folder => FileKind::Folder,
    }
}

/// A new operation's ID: `fop_` and 12 hex digits.
fn new_op_id() -> String {
    // The last digits of a v7 UUID are random; its first are a time.
    let digits = uuid::Uuid::now_v7().simple().to_string();
    format!("fop_{}", &digits[digits.len() - 12..])
}

/// The last segment of `path`.
fn name_of(path: &str) -> &str {
    let path = path.trim_end_matches('/');
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

fn join(folder: &str, name: &str) -> String {
    if folder.ends_with('/') {
        format!("{folder}{name}")
    } else {
        format!("{folder}/{name}")
    }
}

/// `name` as the `n`th of its kind: `report (2).pdf`, `figs (2)`.
fn numbered(name: &str, n: u32, folder: bool) -> String {
    match name.rsplit_once('.') {
        Some((stem, extension)) if !folder && !stem.is_empty() => {
            format!("{stem} ({n}).{extension}")
        }
        _ => format!("{name} ({n})"),
    }
}

fn decoded_length(data: &str) -> u64 {
    let padding = data.bytes().rev().take_while(|byte| *byte == b'=').count();
    (data.len() / 4 * 3).saturating_sub(padding) as u64
}

/// A route or handle on a runtime, closed when dropped unspent.
struct Held {
    client: RuntimeClient,
    id: Option<u64>,
}

impl Held {
    fn new(client: &RuntimeClient, id: u64) -> Self {
        Self {
            client: client.clone(),
            id: Some(id),
        }
    }

    fn id(&self) -> u64 {
        self.id.unwrap_or_default()
    }

    fn spend(&mut self) -> u64 {
        self.id.take().unwrap_or_default()
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(id) = self.id.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let client = self.client.clone();
            runtime.spawn(async move { client.fs_close(id).await });
        }
    }
}

/// How one item ended.
enum ItemEnd {
    Written,
    Skipped,
}

/// A copy or move's two ends.
struct Ends {
    from: FilesRuntime,
    to: FilesRuntime,
    /// Both ends are one runtime: a copy is `fs/copy` and a move a rename.
    same: bool,
    moving: bool,
    folder: String,
}

impl Engine {
    /// Announces every operation change.
    pub fn subscribe_files_ops(&self) -> tokio::sync::broadcast::Receiver<FilesOp> {
        self.inner.files_ops.changed.subscribe()
    }

    /// `files.ops`.
    pub fn files_ops(&self) -> FilesOpsResult {
        let ops = lock(&self.inner.files_ops.ops);
        let mut listed = ops
            .values()
            .filter(|slot| {
                lock(&slot.state)
                    .ended
                    .is_none_or(|ended| ended.elapsed() < ENDED_KEPT)
            })
            .map(|slot| slot.snapshot())
            .collect::<Vec<_>>();
        listed.sort_by_key(|op| std::cmp::Reverse(op.started_at));
        FilesOpsResult { ops: listed }
    }

    /// `files.op.cancel`.
    pub fn files_op_cancel(&self, op: &str) -> Result<(), EngineError> {
        let slot = self.inner.files_ops.get(op)?;
        slot.cancel.cancel();
        // An upload has no task of its own to end it.
        let upload = lock(&slot.state).upload.is_some();
        if upload {
            self.inner.files_ops.update(&slot, true, |op| {
                if matches!(op.state, FilesOpState::Running | FilesOpState::Conflict) {
                    op.state = FilesOpState::Cancelled;
                }
            });
            eprintln!("cookie-agent: files: upload {op} cancelled");
        }
        Ok(())
    }

    /// `files.op.resolve`.
    pub fn files_op_resolve(&self, params: FilesOpResolveParams) -> Result<(), EngineError> {
        let slot = self.inner.files_ops.get(&params.op)?;
        let mut state = lock(&slot.state);
        let Some(conflict) = state.op.conflict.clone() else {
            return Err(FilesError::Invalid(format!("{} waits on no conflict", params.op)).into());
        };
        if params.all {
            state.always = Some(params.choice);
        }
        if let Some(upload) = state.upload.as_mut() {
            // An upload's item waits for its page to send it again.
            if let Some(item) = upload
                .items
                .iter_mut()
                .find(|item| item.path == conflict.item)
            {
                item.choice = Some(params.choice);
            }
            drop(state);
            self.inner.files_ops.update(&slot, true, |op| {
                op.state = FilesOpState::Running;
                op.conflict = None;
            });
            return Ok(());
        }
        state.answer = Some(params.choice);
        drop(state);
        slot.answered.notify_waiters();
        Ok(())
    }

    /// `files.copy` and `files.move`: the operation starts, and its items
    /// go one at a time.
    pub async fn files_copy(
        &self,
        params: FilesCopyParams,
        moving: bool,
    ) -> Result<FilesOpResult, EngineError> {
        if params.from.paths.is_empty() {
            return Err(FilesError::Invalid("name something to copy".into()).into());
        }
        let from = self
            .files_reach(
                params.from.machine.as_ref(),
                params.from.runtime.as_ref(),
                params.from.session,
                moving,
            )
            .await?;
        let to = self
            .files_reach(
                params.to.machine.as_ref(),
                params.to.runtime.as_ref(),
                params.to.session,
                true,
            )
            .await?;
        let folder = to
            .client
            .fs_prepare_path(&params.to.path, FsDirection::Read)
            .await
            .map_err(FilesError::Failed)?;
        to.client.fs_close(folder.route).await;
        if folder.kind != Some(FsKind::Folder) {
            return Err(FilesError::Invalid(format!("{} is not a folder", folder.path)).into());
        }
        let op = FilesOp {
            op: new_op_id(),
            kind: if moving {
                FilesOpKind::Move
            } else {
                FilesOpKind::Copy
            },
            state: FilesOpState::Running,
            from: Some(FilesOpPlace {
                machine: from.machine.clone(),
                runtime: from.runtime.clone(),
                path: params.from.paths[0].clone(),
            }),
            to: FilesOpPlace {
                machine: to.machine.clone(),
                runtime: to.runtime.clone(),
                path: folder.path.clone(),
            },
            items_total: params.from.paths.len() as u64,
            items_done: 0,
            bytes_total: None,
            bytes_done: 0,
            current: None,
            conflict: None,
            failures: Vec::new(),
            skipped: 0,
            started_at: jiff::Timestamp::now(),
            ended_at: None,
        };
        eprintln!(
            "cookie-agent: files: {} {} of {} on {} to {} on {} ({})",
            if moving { "moving" } else { "copying" },
            params.from.paths.len(),
            if params.from.paths.len() == 1 {
                params.from.paths[0].as_str()
            } else {
                "the items"
            },
            from.runtime,
            folder.path,
            to.runtime,
            op.op
        );
        let slot = self.inner.files_ops.insert(op.clone(), None);
        let same = from.runtime == to.runtime;
        let ends = Ends {
            from,
            to,
            same,
            moving,
            folder: folder.path,
        };
        let engine = self.clone();
        let paths = params.from.paths;
        tokio::spawn(async move {
            engine.run_copy(&slot, &ends, paths).await;
        });
        Ok(FilesOpResult { op })
    }

    /// The runtime a side names, able to change files when `changing`.
    async fn files_reach(
        &self,
        machine: Option<&cookie_agent_protocol::MachineName>,
        runtime: Option<&cookie_agent_protocol::RuntimeId>,
        session: Option<cookie_agent_protocol::SessionId>,
        changing: bool,
    ) -> Result<FilesRuntime, FilesError> {
        let reached = self.files_runtime(machine, runtime, session).await?;
        if changing && !reached.client.manages_files() {
            return Err(FilesError::Unavailable(format!(
                "runtime `{}` can list files but not change them (runtime protocol 1.21.0 \
                 and later can): update it",
                reached.runtime
            )));
        }
        Ok(reached)
    }

    async fn run_copy(&self, slot: &Arc<OpSlot>, ends: &Ends, paths: Vec<String>) {
        let ops = &self.inner.files_ops;
        for path in paths {
            if slot.cancel.is_cancelled() {
                break;
            }
            ops.update(slot, true, |op| op.current = Some(path.clone()));
            let ended = self.copy_item(slot, ends, &path).await;
            let cancelled = slot.cancel.is_cancelled();
            ops.update(slot, true, |op| {
                op.items_done += 1;
                match &ended {
                    Ok(ItemEnd::Written) => {}
                    Ok(ItemEnd::Skipped) => op.skipped += 1,
                    Err(_) if cancelled => {}
                    Err(error) => op.failures.push(FilesOpFailure {
                        item: path.clone(),
                        error: error.clone(),
                    }),
                }
            });
            match &ended {
                Err(error) if !cancelled => eprintln!(
                    "cookie-agent: files: {} could not {} {path}: {error}",
                    slot.snapshot().op,
                    if ends.moving { "move" } else { "copy" }
                ),
                _ => {}
            }
        }
        ops.finish(slot);
        let op = slot.snapshot();
        eprintln!(
            "cookie-agent: files: {} ended {:?}: {} of {} items, {} skipped, {} failed",
            op.op,
            op.state,
            op.items_done as usize - op.failures.len() - op.skipped as usize,
            op.items_total,
            op.skipped,
            op.failures.len()
        );
    }

    /// One item of a copy or move, into the destination folder.
    async fn copy_item(
        &self,
        slot: &Arc<OpSlot>,
        ends: &Ends,
        path: &str,
    ) -> Result<ItemEnd, String> {
        let ops = &self.inner.files_ops;
        let source = ends
            .from
            .client
            .fs_prepare_path(path, FsDirection::Read)
            .await?;
        let mut source_route = Held::new(&ends.from.client, source.route);
        let kind = source
            .kind
            .ok_or_else(|| format!("{} is gone", source.path))?;
        let name = name_of(&source.path).to_owned();
        if name.is_empty() {
            return Err("`/` is never copied".into());
        }
        let mut target = join(&ends.folder, &name);
        if ends.same && target == source.path {
            if ends.moving {
                // A move into the folder it is in: nothing to do.
                return Ok(ItemEnd::Skipped);
            }
        } else if ends.same
            && kind == FsKind::Folder
            && target.starts_with(&format!("{}/", source.path))
        {
            return Err(format!("{} cannot go into itself", source.path));
        }
        if let Some(size) = source.size {
            ops.update(slot, false, |op| {
                if op.items_total == 1 && op.bytes_total.is_none() {
                    op.bytes_total = Some(size);
                }
            });
        }
        let mut destination = ends
            .to
            .client
            .fs_prepare_path(&target, FsDirection::Write)
            .await?;
        let mut overwrite = false;
        if let Some(existing) = destination.kind {
            ends.to.client.fs_close(destination.route).await;
            let choice = ops
                .ask(slot, path, &destination.path, existing)
                .await
                .ok_or_else(|| "cancelled".to_owned())?;
            match choice {
                FilesConflictChoice::Skip => return Ok(ItemEnd::Skipped),
                FilesConflictChoice::Replace => {
                    if existing != kind {
                        return Err(format!(
                            "{} is a {}, and {} a {}",
                            destination.path,
                            existing.as_str(),
                            source.path,
                            kind.as_str()
                        ));
                    }
                    overwrite = true;
                }
                FilesConflictChoice::KeepBoth => {
                    target = self
                        .free_name(&ends.to.client, &ends.folder, &name, kind)
                        .await?;
                }
            }
            destination = ends
                .to
                .client
                .fs_prepare_path(&target, FsDirection::Write)
                .await?;
        }
        let mut destination_route = Held::new(&ends.to.client, destination.route);
        if ends.same && ends.moving && !(overwrite && kind == FsKind::Folder) {
            drop(source_route);
            drop(destination_route);
            match ends
                .from
                .client
                .fs_rename(&source.path, &target, overwrite)
                .await
            {
                Ok(_) => {
                    eprintln!(
                        "cookie-agent: files: moved {} to {target} on {}",
                        source.path, ends.from.runtime
                    );
                    return Ok(ItemEnd::Written);
                }
                Err(FsFault::CrossDevice(_)) => {
                    // Another device: copy, then remove.
                    let source = ends
                        .from
                        .client
                        .fs_prepare_path(&source.path, FsDirection::Read)
                        .await?;
                    source_route = Held::new(&ends.from.client, source.route);
                    let destination = ends
                        .to
                        .client
                        .fs_prepare_path(&target, FsDirection::Write)
                        .await?;
                    destination_route = Held::new(&ends.to.client, destination.route);
                }
                Err(fault) => return Err(fault.to_string()),
            }
        }
        if ends.same {
            let to = destination_route.id();
            let from = source_route.spend();
            let copied = tokio::select! {
                copied = ends.to.client.fs_copy(from, to, overwrite) => copied,
                () = slot.cancel.cancelled() => {
                    ends.to.client.fs_close(to).await;
                    Err("cancelled".into())
                }
            };
            destination_route.spend();
            let written = copied?;
            ops.update(slot, false, |op| op.bytes_done += written.bytes);
        } else {
            self.relay(
                slot,
                ends,
                &mut source_route,
                &mut destination_route,
                kind,
                overwrite,
            )
            .await?;
        }
        if ends.moving {
            ends.from
                .client
                .fs_remove(&source.path)
                .await
                .map_err(|fault| format!("copied, but the source stays: {fault}"))?;
        }
        eprintln!(
            "cookie-agent: files: {} {} on {} to {target} on {}",
            if ends.moving { "moved" } else { "copied" },
            source.path,
            ends.from.runtime,
            ends.to.runtime
        );
        Ok(ItemEnd::Written)
    }

    /// A name in `folder` that nothing holds: `name (2)`, `name (3)`, …
    async fn free_name(
        &self,
        client: &RuntimeClient,
        folder: &str,
        name: &str,
        kind: FsKind,
    ) -> Result<String, String> {
        for n in 2..1000 {
            let candidate = join(folder, &numbered(name, n, kind == FsKind::Folder));
            let prepared = client
                .fs_prepare_path(&candidate, FsDirection::Write)
                .await?;
            client.fs_close(prepared.route).await;
            if prepared.kind.is_none() {
                return Ok(candidate);
            }
        }
        Err(format!("no free name for {name} in {folder}"))
    }

    /// Relays one item between two runtimes, a chunk at a time.
    async fn relay(
        &self,
        slot: &Arc<OpSlot>,
        ends: &Ends,
        source: &mut Held,
        destination: &mut Held,
        kind: FsKind,
        overwrite: bool,
    ) -> Result<(), String> {
        let ops = &self.inner.files_ops;
        let opened = ends.from.client.fs_read_open(source.spend()).await?;
        let reader = Held::new(&ends.from.client, opened.handle);
        let writer = ends
            .to
            .client
            .fs_write_open(destination.spend(), kind, overwrite, opened.size)
            .await?;
        let mut writer = Held::new(&ends.to.client, writer);
        let mut offset = 0;
        let summary = loop {
            if slot.cancel.is_cancelled() {
                return Err("cancelled".into());
            }
            let chunk = ends
                .from
                .client
                .fs_read_chunk(reader.id(), MAX_FS_CHUNK_BYTES)
                .await?;
            let length = decoded_length(&chunk.data);
            if length > 0 {
                ends.to
                    .client
                    .fs_write_chunk(writer.id(), offset, chunk.data)
                    .await?;
                offset += length;
                ops.update(slot, false, |op| op.bytes_done += length);
            }
            if let Some(summary) = chunk.summary {
                break summary;
            }
            if chunk.eof {
                return Err("the source ended without its summary".into());
            }
        };
        drop(reader);
        ends.to
            .client
            .fs_write_commit(writer.spend(), summary.sha256)
            .await?;
        Ok(())
    }

    // --- uploads -----------------------------------------------------------

    /// `files.upload.begin`: the operation, for `connection`; the server
    /// makes the items' URLs.
    pub async fn files_upload_begin(
        &self,
        params: FilesUploadBeginParams,
        connection: u64,
    ) -> Result<FilesOp, EngineError> {
        for item in &params.items {
            let bad = item.path.is_empty()
                || item.path.starts_with('/')
                || item.path.contains('\\')
                || item.path.contains('\0')
                || item
                    .path
                    .split('/')
                    .any(|segment| segment.is_empty() || segment == "." || segment == "..");
            if bad {
                return Err(FilesError::Invalid(format!(
                    "{:?} is not a relative path inside the folder",
                    item.path
                ))
                .into());
            }
        }
        let FilesDestination {
            machine,
            runtime,
            session,
            path,
        } = params.to;
        let to = self
            .files_reach(machine.as_ref(), runtime.as_ref(), session, true)
            .await?;
        let folder = to
            .client
            .fs_prepare_path(&path, FsDirection::Read)
            .await
            .map_err(FilesError::Failed)?;
        to.client.fs_close(folder.route).await;
        if folder.kind != Some(FsKind::Folder) {
            return Err(FilesError::Invalid(format!("{} is not a folder", folder.path)).into());
        }
        let op = FilesOp {
            op: new_op_id(),
            kind: FilesOpKind::Upload,
            state: FilesOpState::Running,
            from: None,
            to: FilesOpPlace {
                machine: to.machine.clone(),
                runtime: to.runtime.clone(),
                path: folder.path.clone(),
            },
            items_total: params.items.len() as u64,
            items_done: 0,
            bytes_total: Some(params.items.iter().map(|item| item.size).sum()),
            bytes_done: 0,
            current: None,
            conflict: None,
            failures: Vec::new(),
            skipped: 0,
            started_at: jiff::Timestamp::now(),
            ended_at: None,
        };
        eprintln!(
            "cookie-agent: files: uploading {} items to {} on {} ({})",
            params.items.len(),
            folder.path,
            to.runtime,
            op.op
        );
        let upload = Upload {
            connection,
            to: Arc::new(to),
            folder: folder.path,
            items: params
                .items
                .into_iter()
                .map(|item| UploadItem {
                    path: item.path,
                    size: item.size,
                    choice: None,
                    done: false,
                    writer: None,
                })
                .collect(),
        };
        self.inner.files_ops.insert(op.clone(), Some(upload));
        Ok(op)
    }

    /// Opens item `item` of upload `op` to write: `Ok(None)` when it is
    /// skipped, a conflict when its destination exists and nobody has
    /// said what to do.
    pub async fn files_upload_open(
        &self,
        op: &str,
        item: u32,
    ) -> Result<Option<ItemWriter>, EngineError> {
        let slot = self.inner.files_ops.get(op)?;
        let (to, folder, path, size, choice, always) = {
            let state = lock(&slot.state);
            if !matches!(
                state.op.state,
                FilesOpState::Running | FilesOpState::Conflict
            ) {
                return Err(FilesError::Invalid(format!("{op} has ended")).into());
            }
            let upload = state
                .upload
                .as_ref()
                .ok_or_else(|| FilesError::Invalid(format!("{op} is no upload")))?;
            let entry = upload
                .items
                .get(item as usize)
                .ok_or_else(|| FilesError::Invalid(format!("{op} has no item {item}")))?;
            if entry.done {
                return Err(FilesError::Invalid(format!("item {item} of {op} is done")).into());
            }
            (
                Arc::clone(&upload.to),
                upload.folder.clone(),
                entry.path.clone(),
                entry.size,
                entry.choice,
                state.always,
            )
        };
        let mut target = join(&folder, &path);
        let client = &to.client;
        let prepared = client
            .fs_prepare_path(&target, FsDirection::Write)
            .await
            .map_err(FilesError::Failed)?;
        let mut route = Held::new(client, prepared.route);
        let mut overwrite = false;
        if let Some(existing) = prepared.kind {
            match choice.or(always) {
                None => {
                    drop(route);
                    let conflict = FilesOpConflict {
                        item: path.clone(),
                        path: prepared.path.clone(),
                        kind: file_kind(existing),
                    };
                    self.inner.files_ops.update(&slot, true, |op| {
                        op.state = FilesOpState::Conflict;
                        op.conflict = Some(conflict);
                    });
                    return Err(FilesError::Conflict {
                        detail: format!("{} exists already", prepared.path),
                        sha256: None,
                        modified: prepared.modified,
                    }
                    .into());
                }
                Some(FilesConflictChoice::Skip) => {
                    drop(route);
                    self.upload_item_done(&slot, item, true, None);
                    return Ok(None);
                }
                Some(FilesConflictChoice::Replace) => {
                    if existing == FsKind::Folder {
                        return Err(
                            FilesError::Failed(format!("{} is a folder", prepared.path)).into()
                        );
                    }
                    overwrite = true;
                }
                Some(FilesConflictChoice::KeepBoth) => {
                    drop(route);
                    let (parent, name) = target
                        .rsplit_once('/')
                        .map(|(parent, name)| (parent.to_owned(), name.to_owned()))
                        .unwrap_or_default();
                    target = self
                        .free_name(client, &parent, &name, FsKind::File)
                        .await
                        .map_err(FilesError::Failed)?;
                    let prepared = client
                        .fs_prepare_path(&target, FsDirection::Write)
                        .await
                        .map_err(FilesError::Failed)?;
                    route = Held::new(client, prepared.route);
                }
            }
        }
        let handle = client
            .fs_write_open(route.spend(), FsKind::File, overwrite, Some(size))
            .await
            .map_err(FilesError::Failed)?;
        self.inner
            .files_ops
            .update(&slot, true, |op| op.current = Some(path.clone()));
        Ok(Some(ItemWriter {
            engine: self.clone(),
            slot,
            item,
            client: client.clone(),
            handle: Held::new(client, handle),
            buffer: Vec::new(),
            written: 0,
            hasher: Sha256::new(),
        }))
    }

    fn upload_item_done(
        &self,
        slot: &Arc<OpSlot>,
        item: u32,
        skipped: bool,
        failure: Option<String>,
    ) {
        let all_done = {
            let mut state = lock(&slot.state);
            let Some(upload) = state.upload.as_mut() else {
                return;
            };
            if let Some(entry) = upload.items.get_mut(item as usize) {
                entry.done = true;
                entry.writer = None;
            }
            upload.items.iter().all(|entry| entry.done)
        };
        let path = lock(&slot.state)
            .upload
            .as_ref()
            .and_then(|upload| upload.items.get(item as usize))
            .map(|entry| entry.path.clone())
            .unwrap_or_default();
        self.inner.files_ops.update(slot, true, |op| {
            op.items_done += 1;
            if skipped {
                op.skipped += 1;
            }
            if let Some(error) = failure {
                op.failures.push(FilesOpFailure { item: path, error });
            }
            if all_done {
                op.state = FilesOpState::Done;
            }
        });
        if all_done {
            let op = slot.snapshot();
            eprintln!(
                "cookie-agent: files: upload {} ended: {} items, {} skipped, {} failed",
                op.op,
                op.items_total,
                op.skipped,
                op.failures.len()
            );
        }
    }

    /// `files.upload.chunk`: the item's next bytes.
    pub async fn files_upload_chunk(
        &self,
        op: &str,
        item: u32,
        offset: u64,
        data: &str,
    ) -> Result<(), EngineError> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data.as_bytes())
            .map_err(|error| FilesError::Invalid(format!("data is not base64: {error}")))?;
        if bytes.len() as u64 > MAX_FS_CHUNK_BYTES {
            return Err(FilesError::Invalid("a chunk holds at most 1 MiB".into()).into());
        }
        let slot = self.inner.files_ops.get(op)?;
        let existing = lock(&slot.state)
            .upload
            .as_ref()
            .and_then(|upload| upload.items.get(item as usize))
            .and_then(|entry| entry.writer.clone());
        let writer = match (existing, offset) {
            (Some(writer), _) if offset > 0 => writer,
            (_, 0) => {
                let Some(writer) = self.files_upload_open(op, item).await? else {
                    return Ok(());
                };
                let writer = Arc::new(tokio::sync::Mutex::new(writer));
                if let Some(entry) = lock(&slot.state)
                    .upload
                    .as_mut()
                    .and_then(|upload| upload.items.get_mut(item as usize))
                {
                    entry.writer = Some(Arc::clone(&writer));
                }
                writer
            }
            _ => {
                return Err(
                    FilesError::Invalid(format!("item {item} of {op} has not started")).into(),
                );
            }
        };
        let mut writer = writer.lock().await;
        if writer.received() != offset {
            return Err(FilesError::Invalid(format!(
                "the chunk starts at {offset}, but {} bytes came before it",
                writer.received()
            ))
            .into());
        }
        writer.write(&bytes).await?;
        Ok(())
    }

    /// `files.upload.finish`: puts the item `files.upload.chunk` filled in
    /// place.
    pub async fn files_upload_finish(
        &self,
        op: &str,
        item: u32,
    ) -> Result<FilesUploadItemResult, EngineError> {
        let slot = self.inner.files_ops.get(op)?;
        let (writer, done) = {
            let mut state = lock(&slot.state);
            let entry = state
                .upload
                .as_mut()
                .and_then(|upload| upload.items.get_mut(item as usize))
                .ok_or_else(|| FilesError::Invalid(format!("{op} has no item {item}")))?;
            (entry.writer.take(), entry.done)
        };
        let Some(writer) = writer else {
            if done {
                // Skipped, or an empty item already finished.
                return Ok(FilesUploadItemResult { path: None });
            }
            // An empty item: nothing came.
            let Some(writer) = self.files_upload_open(op, item).await? else {
                return Ok(FilesUploadItemResult { path: None });
            };
            return Ok(FilesUploadItemResult {
                path: Some(writer.finish().await?),
            });
        };
        let writer = Arc::try_unwrap(writer)
            .map_err(|_| FilesError::Invalid(format!("item {item} of {op} is being written")))?
            .into_inner();
        Ok(FilesUploadItemResult {
            path: Some(writer.finish().await?),
        })
    }

    /// The connection `connection` closed: its uploads fail, keeping what
    /// they put in place.
    pub fn drop_connection_file_uploads(&self, connection: u64) {
        let slots = lock(&self.inner.files_ops.ops)
            .values()
            .filter(|slot| {
                let state = lock(&slot.state);
                state
                    .upload
                    .as_ref()
                    .is_some_and(|upload| upload.connection == connection)
                    && matches!(
                        state.op.state,
                        FilesOpState::Running | FilesOpState::Conflict
                    )
            })
            .cloned()
            .collect::<Vec<_>>();
        for slot in slots {
            slot.cancel.cancel();
            if let Some(upload) = lock(&slot.state).upload.as_mut() {
                for entry in &mut upload.items {
                    entry.writer = None;
                }
            }
            self.inner.files_ops.update(&slot, true, |op| {
                op.state = FilesOpState::Failed;
                op.failures.push(FilesOpFailure {
                    item: String::new(),
                    error: "the page that sent it closed".into(),
                });
            });
            eprintln!(
                "cookie-agent: files: upload {} failed: its page closed",
                slot.snapshot().op
            );
        }
    }
}

/// An uploaded item on its way to its runtime; dropping it unfinished
/// removes what was written.
pub struct ItemWriter {
    engine: Engine,
    slot: Arc<OpSlot>,
    item: u32,
    client: RuntimeClient,
    handle: Held,
    buffer: Vec<u8>,
    written: u64,
    hasher: Sha256,
}

impl ItemWriter {
    /// The bytes it has taken.
    pub fn received(&self) -> u64 {
        self.written + self.buffer.len() as u64
    }

    /// Takes the next bytes, sending each full chunk on.
    pub async fn write(&mut self, mut bytes: &[u8]) -> Result<(), FilesError> {
        if self.slot.cancel.is_cancelled() {
            return Err(FilesError::Failed("the upload was cancelled".into()));
        }
        self.hasher.update(bytes);
        let chunk = MAX_FS_CHUNK_BYTES as usize;
        while !bytes.is_empty() {
            let room = chunk - self.buffer.len();
            let (now, rest) = bytes.split_at(room.min(bytes.len()));
            self.buffer.extend_from_slice(now);
            bytes = rest;
            if self.buffer.len() == chunk {
                self.send().await?;
            }
        }
        Ok(())
    }

    async fn send(&mut self) -> Result<(), FilesError> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let data = base64::engine::general_purpose::STANDARD.encode(&self.buffer);
        let length = self.buffer.len() as u64;
        self.client
            .fs_write_chunk(self.handle.id(), self.written, data)
            .await
            .map_err(FilesError::Failed)?;
        self.written += length;
        self.buffer.clear();
        self.engine
            .inner
            .files_ops
            .update(&self.slot, false, |op| op.bytes_done += length);
        Ok(())
    }

    /// Puts the item in place: its path.
    pub async fn finish(mut self) -> Result<String, FilesError> {
        let result = async {
            self.send().await?;
            let digest = std::mem::take(&mut self.hasher)
                .finalize()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>();
            self.client
                .fs_write_commit(self.handle.spend(), digest)
                .await
                .map_err(FilesError::Failed)
        }
        .await;
        match result {
            Ok(written) => {
                self.engine
                    .upload_item_done(&self.slot, self.item, false, None);
                eprintln!(
                    "cookie-agent: files: uploaded {} ({} bytes)",
                    written.path, self.written
                );
                Ok(written.path)
            }
            Err(error) => {
                self.engine
                    .upload_item_done(&self.slot, self.item, false, Some(error.to_string()));
                Err(error)
            }
        }
    }
}

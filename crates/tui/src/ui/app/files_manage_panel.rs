//! Changing files in `/files` (`docs/site/specs/file-browsing.md`
//! section 8, client protocol 1.115.0): Space marks rows, `e` edits a text
//! file in `$VISUAL` / `$EDITOR` and saves it with the content it was
//! opened with expected, `R` renames, `n` and `N` make a folder or a file,
//! `D` deletes after a confirm, `c` / `x` / `p` copy, cut, and paste into
//! the folder shown (another place's too), and `U` uploads from this
//! computer. Operations and their conflicts show on the panel's last line.

use std::path::{Path, PathBuf};

use base64::Engine as _;
use cookie_agent_client_state::{
    files::{FilesPlace, join},
    memory::message_of,
};
use cookie_agent_protocol::{
    FILES_READ_MAX_BYTES, FILES_WRITE_MAX_BYTES, FilesConflictChoice, FilesCopyParams,
    FilesDestination, FilesExpect, FilesOp, FilesOpKind, FilesOpResolveParams, FilesOpState,
    FilesOpsParams, FilesReadParams, FilesRemoveParams, FilesRenameParams, FilesSources,
    FilesUploadBeginParams, FilesUploadChunkParams, FilesUploadFinishParams, FilesUploadItem,
    FilesWriteParams, MachineName, RuntimeId, SessionId,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::{App, Modal, RpcUpdate, files_panel::FilesPrompt};

/// What the page's clipboard of the TUI holds: items of one folder of one
/// place.
#[derive(Clone, Debug)]
pub(in crate::ui) struct FilesClip {
    pub(in crate::ui) place: FilesPlace,
    pub(in crate::ui) folder: String,
    pub(in crate::ui) names: Vec<String>,
    pub(in crate::ui) cut: bool,
}

/// A file opened in the editor: what it held, and how to write it back.
#[derive(Clone, Debug)]
pub(in crate::ui) struct FileEditRequest {
    pub(in crate::ui) place: FilesPlace,
    pub(in crate::ui) path: String,
    /// What it holds, as the editor gets it.
    pub(in crate::ui) text: String,
    /// The SHA-256 it was opened with.
    pub(in crate::ui) sha256: String,
}

/// A save that found the file changed on disk: the edited text, and the
/// SHA-256 there now when known.
#[derive(Clone, Debug)]
pub(in crate::ui) struct FileEditConflict {
    pub(in crate::ui) request: FileEditRequest,
    pub(in crate::ui) edited: String,
    pub(in crate::ui) now: Option<String>,
}

/// The `machine`, `runtime`, and `session` a place's requests name.
fn names(place: &FilesPlace) -> (Option<MachineName>, Option<RuntimeId>, Option<SessionId>) {
    match &place.runtime {
        Some(runtime) => (None, Some(runtime.clone()), place.session),
        None => (Some(place.machine.clone()), None, None),
    }
}

fn ended(op: &FilesOp) -> bool {
    matches!(
        op.state,
        FilesOpState::Done | FilesOpState::Failed | FilesOpState::Cancelled
    )
}

/// What the last line says of an operation.
pub(in crate::ui) fn op_line(op: &FilesOp) -> String {
    let verb = match (op.kind, ended(op)) {
        (FilesOpKind::Copy, false) => "Copying",
        (FilesOpKind::Copy, true) => "Copied",
        (FilesOpKind::Move, false) => "Moving",
        (FilesOpKind::Move, true) => "Moved",
        (FilesOpKind::Upload, false) => "Uploading",
        (FilesOpKind::Upload, true) => "Uploaded",
    };
    let items = if op.items_total == 1 {
        "1 item".to_owned()
    } else {
        format!("{} items", op.items_total)
    };
    let progress = match op.bytes_total {
        Some(total) if total > 0 && !ended(op) => {
            format!(" · {}%", op.bytes_done.saturating_mul(100) / total)
        }
        _ if !ended(op) => format!(" · {} of {}", op.items_done, op.items_total),
        _ => String::new(),
    };
    let failed = if op.failures.is_empty() {
        String::new()
    } else {
        format!(
            " · {} failed: {}",
            op.failures.len(),
            op.failures
                .first()
                .map(|failure| failure.error.clone())
                .unwrap_or_default()
        )
    };
    let state = match op.state {
        FilesOpState::Cancelled => " (cancelled)",
        FilesOpState::Failed => " (failed)",
        _ => "",
    };
    format!("{verb} {items} to {}{progress}{failed}{state}", op.to.path)
}

/// How many files a folder upload holds before it asks first.
pub(in crate::ui) const UPLOAD_CONFIRM_FILES: usize = 10_000;
/// How many bytes a folder upload holds before it asks first.
pub(in crate::ui) const UPLOAD_CONFIRM_BYTES: u64 = 1 << 30;
/// How often a folder upload's walk says how far it got.
const UPLOAD_SCAN_PROGRESS: std::time::Duration = std::time::Duration::from_millis(250);

/// The files of a local file or folder to upload, or how far a walk got
/// before passing its limit.
#[derive(Debug, Eq, PartialEq)]
pub(in crate::ui) enum LocalFiles {
    /// Each file with its path relative to the upload's parent: a file
    /// alone, or a folder's files below its own name, sorted by that path.
    Found(Vec<(PathBuf, String, u64)>),
    /// The walk stopped once the files found passed a limit.
    Large { files: usize, bytes: u64 },
}

/// The files of `local` ([`LocalFiles::Found`]); with `limit`, the walk
/// stops at the first file past `limit`'s count or bytes. `progress` hears
/// the files and bytes found so far, now and then.
pub(in crate::ui) fn local_files(
    local: &Path,
    limit: Option<(usize, u64)>,
    progress: &mut dyn FnMut(usize, u64),
) -> Result<LocalFiles, String> {
    let metadata =
        std::fs::metadata(local).map_err(|error| format!("{}: {error}", local.display()))?;
    let name = local
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| format!("{} names no file", local.display()))?;
    if metadata.is_file() {
        return Ok(LocalFiles::Found(vec![(
            local.to_owned(),
            name,
            metadata.len(),
        )]));
    }
    let mut found = Vec::new();
    let mut bytes = 0_u64;
    let mut told = std::time::Instant::now();
    let mut stack = vec![(local.to_owned(), name)];
    while let Some((folder, under)) = stack.pop() {
        let entries =
            std::fs::read_dir(&folder).map_err(|error| format!("{}: {error}", folder.display()))?;
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = format!("{under}/{}", entry.file_name().to_string_lossy());
            if kind.is_dir() {
                stack.push((entry.path(), path));
            } else if kind.is_file() {
                let size = entry.metadata().map(|metadata| metadata.len()).unwrap_or(0);
                found.push((entry.path(), path, size));
                bytes = bytes.saturating_add(size);
                if let Some((files, most)) = limit
                    && (found.len() > files || bytes > most)
                {
                    return Ok(LocalFiles::Large {
                        files: found.len(),
                        bytes,
                    });
                }
            }
        }
        if told.elapsed() >= UPLOAD_SCAN_PROGRESS {
            progress(found.len(), bytes);
            told = std::time::Instant::now();
        }
    }
    found.sort_by(|left, right| left.1.cmp(&right.1));
    Ok(LocalFiles::Found(found))
}

/// A folder upload past the limits, waiting on `y`.
#[derive(Clone, Debug)]
pub(in crate::ui) struct LargeUpload {
    pub local: PathBuf,
    pub files: usize,
    pub bytes: u64,
}

impl LargeUpload {
    /// The question the panel's last line asks.
    pub(in crate::ui) fn question(&self) -> String {
        format!(
            "{} holds over {} files or {}: y uploads it all, anything else keeps it.",
            self.local.display(),
            self.files.min(UPLOAD_CONFIRM_FILES),
            byte_size(self.bytes.min(UPLOAD_CONFIRM_BYTES)),
        )
    }
}

/// `bytes` in the largest unit that keeps it at least 1.
fn byte_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

impl App {
    /// A `file.op.changed`: kept for the last line, and the folder shown
    /// read again once an operation that wrote into it ends.
    pub(in crate::ui) fn install_files_op(&mut self, op: FilesOp) {
        let was_running = self
            .files_panel
            .ops
            .iter()
            .any(|known| known.op == op.op && !ended(known));
        let refresh = ended(&op)
            && was_running
            && self.modal == Modal::Files
            && op.to.path == self.files_panel_folder();
        match self
            .files_panel
            .ops
            .iter_mut()
            .find(|known| known.op == op.op)
        {
            Some(known) => *known = op,
            None => self.files_panel.ops.insert(0, op),
        }
        self.files_panel.ops.truncate(10);
        if refresh {
            self.files_refresh();
        }
    }

    /// The operation waiting on a conflict.
    pub(in crate::ui) fn files_conflict(&self) -> Option<&FilesOp> {
        self.files_panel
            .ops
            .iter()
            .find(|op| op.state == FilesOpState::Conflict && op.conflict.is_some())
    }

    fn files_panel_folder(&self) -> String {
        match &self.files_panel.listing {
            Some(Ok(listing)) => listing.path.clone(),
            _ => self.files_panel.path.clone(),
        }
    }

    /// The rows an action acts on: the marked ones, else the highlighted.
    fn files_targets(&self) -> Vec<String> {
        if !self.files_panel.marked.is_empty() {
            return self.files_panel.marked.clone();
        }
        self.files_highlighted_name().into_iter().collect()
    }

    /// The keys that change files, in the browsing panel; whether one was
    /// taken.
    pub(super) fn handle_files_change_key(&mut self, key: KeyEvent) -> bool {
        if self.files_panel.pick.is_some() {
            return false;
        }
        // A large upload waits on its confirm: `y` uploads, anything else
        // keeps.
        if let Some(large) = self.files_panel.confirm_upload.take() {
            if key.code == KeyCode::Char('y') {
                self.files_upload_path(large.local, None);
            } else {
                self.status = "Kept it.".into();
            }
            return true;
        }
        // A delete waits on its confirm: `y` deletes, anything else keeps.
        if let Some(names) = self.files_panel.confirm_delete.take() {
            if key.code == KeyCode::Char('y') {
                self.files_delete(names);
            } else {
                self.status = "Kept them.".into();
            }
            return true;
        }
        // A file saved over a change on disk: reload, overwrite, or keep.
        if let Some(conflict) = self.files_panel.edit_conflict.take() {
            match key.code {
                KeyCode::Char('r') => {
                    self.files_edit(conflict.request.place, conflict.request.path)
                }
                KeyCode::Char('o') => {
                    let expect = conflict.now.clone();
                    self.files_save_edit(conflict.request, conflict.edited, Some(expect));
                }
                KeyCode::Char('k') => self.files_keep_copy(&conflict),
                _ => self.files_panel.edit_conflict = Some(conflict),
            }
            return true;
        }
        // An operation waits on a conflict: r, k, s, upper case for all.
        if let Some(op) = self.files_conflict().map(|op| op.op.clone()) {
            let choice = match key.code {
                KeyCode::Char('r' | 'R') => Some(FilesConflictChoice::Replace),
                KeyCode::Char('k' | 'K') => Some(FilesConflictChoice::KeepBoth),
                KeyCode::Char('s' | 'S') => Some(FilesConflictChoice::Skip),
                _ => None,
            };
            if let Some(choice) = choice {
                let all = matches!(key.code, KeyCode::Char('R' | 'K' | 'S'));
                self.files_resolve(op, choice, all);
                return true;
            }
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return false;
        }
        match key.code {
            KeyCode::Char(' ') => {
                if let Some(name) = self.files_highlighted_name() {
                    match self
                        .files_panel
                        .marked
                        .iter()
                        .position(|marked| *marked == name)
                    {
                        Some(at) => {
                            self.files_panel.marked.remove(at);
                        }
                        None => self.files_panel.marked.push(name),
                    }
                    self.files_step_down();
                }
            }
            KeyCode::Char('e') => {
                if let (Some(name), Some(place)) = (
                    self.files_highlighted_file(),
                    self.files_panel.place.clone(),
                ) {
                    let path = join(&self.files_panel_folder(), &name);
                    self.files_edit(place, path);
                }
            }
            KeyCode::Char('R') => {
                if let Some(name) = self.files_highlighted_name() {
                    self.files_panel.renaming = Some(name.clone());
                    self.begin_files_prompt_with(FilesPrompt::Rename, name);
                }
            }
            KeyCode::Char('n') => {
                self.begin_files_prompt_with(FilesPrompt::NewFolder, String::new())
            }
            KeyCode::Char('N') => self.begin_files_prompt_with(FilesPrompt::NewFile, String::new()),
            KeyCode::Char('U') => self.begin_files_prompt_with(FilesPrompt::Upload, String::new()),
            KeyCode::Char('D') | KeyCode::Delete => {
                let names = self.files_targets();
                if !names.is_empty() {
                    let what = if names.len() == 1 {
                        names[0].clone()
                    } else {
                        format!("{} items", names.len())
                    };
                    let place = self
                        .files_panel
                        .place
                        .as_ref()
                        .map(FilesPlace::label)
                        .unwrap_or_default();
                    self.status = format!(
                        "Delete {what} from {place} {}? It cannot be undone: y deletes, anything else keeps.",
                        self.files_panel_folder()
                    );
                    self.files_panel.confirm_delete = Some(names);
                }
            }
            KeyCode::Char('c' | 'x') => {
                let names = self.files_targets();
                if let (false, Some(place)) = (names.is_empty(), self.files_panel.place.clone()) {
                    let cut = key.code == KeyCode::Char('x');
                    self.status = format!(
                        "{} {} {}: p pastes into the folder shown",
                        if cut { "Cut" } else { "Copied" },
                        names.len(),
                        if names.len() == 1 { "item" } else { "items" }
                    );
                    self.files_panel.clipboard = Some(FilesClip {
                        place,
                        folder: self.files_panel_folder(),
                        names,
                        cut,
                    });
                    self.files_panel.marked.clear();
                }
            }
            KeyCode::Char('p') => self.files_paste(),
            _ => return false,
        }
        true
    }

    /// A prompt of the changing keys answered.
    pub(super) fn submit_files_change_prompt(&mut self, prompt: FilesPrompt, text: &str) {
        let text = text.trim().to_owned();
        if text.is_empty() {
            return;
        }
        match prompt {
            FilesPrompt::Rename => {
                if let Some(old) = self.files_panel.renaming.take() {
                    self.files_rename(old, text);
                }
            }
            FilesPrompt::NewFile => self.files_new_file(text),
            FilesPrompt::Upload => self.files_upload(text),
            _ => {}
        }
    }

    fn files_step_down(&mut self) {
        let count = self.files_panel_row_count();
        if count > 0 {
            self.files_panel.selected = (self.files_panel.selected + 1).min(count - 1);
        }
    }

    fn files_refresh(&mut self) {
        let path = self.files_panel_folder();
        self.files_panel.reveal = self.files_highlighted_name();
        self.files_list_again(path);
    }

    fn files_rename(&mut self, old: String, name: String) {
        let Some(place) = self.files_panel.place.clone() else {
            return;
        };
        let (machine, runtime, session) = names(&place);
        let path = join(&self.files_panel_folder(), &old);
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        let reveal = name.clone();
        self.spawn_rpc(async move {
            let result = client
                .files_rename(FilesRenameParams {
                    machine,
                    runtime,
                    session,
                    path,
                    name,
                })
                .await
                .map(|renamed| format!("Renamed to {}", renamed.path))
                .map_err(|error| message_of(&error));
            let _ = updates.send(RpcUpdate::FilesChanged {
                result,
                reveal: Some(reveal),
            });
        });
    }

    fn files_new_file(&mut self, name: String) {
        let Some(place) = self.files_panel.place.clone() else {
            return;
        };
        let (machine, runtime, session) = names(&place);
        let path = join(&self.files_panel_folder(), &name);
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let result = client
                .files_write(FilesWriteParams {
                    machine,
                    runtime,
                    session,
                    path,
                    data: String::new(),
                    expect: Some(FilesExpect {
                        sha256: None,
                        absent: true,
                    }),
                })
                .await
                .map(|written| format!("Made {}", written.path))
                .map_err(|error| message_of(&error));
            let _ = updates.send(RpcUpdate::FilesChanged {
                result,
                reveal: Some(name),
            });
        });
    }

    fn files_delete(&mut self, names_to_delete: Vec<String>) {
        let Some(place) = self.files_panel.place.clone() else {
            return;
        };
        let (machine, runtime, session) = names(&place);
        let folder = self.files_panel_folder();
        let paths = names_to_delete
            .iter()
            .map(|name| join(&folder, name))
            .collect();
        self.files_panel.marked.clear();
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let result = client
                .files_remove(FilesRemoveParams {
                    machine,
                    runtime,
                    session,
                    paths,
                })
                .await
                .map_err(|error| message_of(&error))
                .and_then(|removed| match removed.failed.first() {
                    None => Ok(format!(
                        "Deleted {} {}",
                        removed.removed.len(),
                        if removed.removed.len() == 1 {
                            "item"
                        } else {
                            "items"
                        }
                    )),
                    Some(failure) => Err(format!(
                        "{} could not be deleted: {}",
                        failure.path, failure.error
                    )),
                });
            let _ = updates.send(RpcUpdate::FilesChanged {
                result,
                reveal: None,
            });
        });
    }

    /// A change landed: what it did, and the folder read again.
    pub(in crate::ui) fn install_files_changed(
        &mut self,
        result: Result<String, String>,
        reveal: Option<String>,
    ) {
        self.status = match result {
            Ok(done) => done,
            Err(error) => error,
        };
        if self.modal == Modal::Files {
            let path = self.files_panel_folder();
            self.files_panel.reveal = reveal;
            self.files_list_again(path);
        }
    }

    fn files_paste(&mut self) {
        let Some(clip) = self.files_panel.clipboard.clone() else {
            self.status = "Nothing to paste: c copies, x cuts.".into();
            return;
        };
        let Some(place) = self.files_panel.place.clone() else {
            return;
        };
        let folder = self.files_panel_folder();
        let paths = clip
            .names
            .iter()
            .map(|name| join(&clip.folder, name))
            .collect::<Vec<_>>();
        let same = clip.place.key() == place.key() && clip.place.session == place.session;
        if same
            && paths
                .iter()
                .any(|path| folder == *path || folder.starts_with(&format!("{path}/")))
        {
            self.status = "A folder cannot go into itself or a folder below it.".into();
            return;
        }
        if clip.cut {
            self.files_panel.clipboard = None;
        }
        let (machine, runtime, session) = names(&clip.place);
        let (to_machine, to_runtime, to_session) = names(&place);
        let params = FilesCopyParams {
            from: FilesSources {
                machine,
                runtime,
                session,
                paths,
            },
            to: FilesDestination {
                machine: to_machine,
                runtime: to_runtime,
                session: to_session,
                path: folder,
            },
        };
        let moving = clip.cut;
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let started = if moving {
                client.files_move(params).await
            } else {
                client.files_copy(params).await
            };
            let update = match started {
                Ok(started) => RpcUpdate::FilesOpStarted {
                    op: Box::new(started.op),
                },
                Err(error) => RpcUpdate::Notice(message_of(&error)),
            };
            let _ = updates.send(update);
        });
    }

    fn files_resolve(&mut self, op: String, choice: FilesConflictChoice, all: bool) {
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            if let Err(error) = client
                .files_op_resolve(FilesOpResolveParams { op, choice, all })
                .await
            {
                let _ = updates.send(RpcUpdate::Notice(message_of(&error)));
            }
        });
    }

    /// Opens `path` of `place` in the editor: read whole, then handed to
    /// `$VISUAL` / `$EDITOR`.
    fn files_edit(&mut self, place: FilesPlace, path: String) {
        let (machine, runtime, session) = names(&place);
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.status = format!("Reading {path} to edit…");
        self.spawn_rpc(async move {
            let read = |offset: u64, digest: bool| {
                let client = client.clone();
                let (machine, runtime, path) = (machine.clone(), runtime.clone(), path.clone());
                async move {
                    client
                        .files_read(FilesReadParams {
                            machine,
                            runtime,
                            session,
                            path,
                            offset,
                            max_bytes: Some(FILES_READ_MAX_BYTES),
                            digest,
                        })
                        .await
                        .map_err(|error| message_of(&error))
                }
            };
            let result = async {
                let first = read(0, true).await?;
                if first.size > FILES_WRITE_MAX_BYTES {
                    return Err(format!("{path} is larger than the 8 MiB the editor opens"));
                }
                let sha256 = first
                    .sha256
                    .clone()
                    .ok_or_else(|| "the machine did not say the file's SHA-256".to_owned())?;
                let mut bytes = base64::engine::general_purpose::STANDARD
                    .decode(first.data.as_bytes())
                    .map_err(|error| error.to_string())?;
                let mut eof = first.eof;
                while !eof {
                    let next = read(bytes.len() as u64, false).await?;
                    let more = base64::engine::general_purpose::STANDARD
                        .decode(next.data.as_bytes())
                        .map_err(|error| error.to_string())?;
                    if more.is_empty() {
                        break;
                    }
                    bytes.extend_from_slice(&more);
                    eof = next.eof;
                }
                if bytes.contains(&0) {
                    return Err(format!("{path} is not text: the editor does not open it"));
                }
                let text = String::from_utf8(bytes).map_err(|_| {
                    format!("{path} is not UTF-8 text: the editor does not open it")
                })?;
                Ok(Box::new(FileEditRequest {
                    place: place.clone(),
                    path: path.clone(),
                    text,
                    sha256,
                }))
            }
            .await;
            let _ = updates.send(RpcUpdate::FileEditLoaded { result });
        });
    }

    pub(in crate::ui) fn install_file_edit_loaded(
        &mut self,
        result: Result<Box<FileEditRequest>, String>,
    ) {
        match result {
            Ok(request) => {
                self.status = format!("editing {}", request.path);
                self.pending_file_editor = Some(request);
            }
            Err(error) => self.show_error(error),
        }
    }

    /// What the editor left: saved when changed, expecting what was
    /// opened.
    pub(in crate::ui) fn finish_file_edit(
        &mut self,
        request: FileEditRequest,
        edited: Result<String, String>,
    ) {
        let edited = match edited {
            Ok(edited) => edited,
            Err(error) => {
                self.show_error(format!("The editor failed: {error}"));
                return;
            }
        };
        if edited == request.text {
            self.status = format!("{} is unchanged.", request.path);
            return;
        }
        self.files_save_edit(request, edited, None);
    }

    /// Writes `edited` over the file: expecting what was opened, or with
    /// `over` what is there now.
    fn files_save_edit(
        &mut self,
        request: FileEditRequest,
        edited: String,
        over: Option<Option<String>>,
    ) {
        let (machine, runtime, session) = names(&request.place);
        let expect = match &over {
            None => Some(FilesExpect {
                sha256: Some(request.sha256.clone()),
                absent: false,
            }),
            Some(Some(now)) => Some(FilesExpect {
                sha256: Some(now.clone()),
                absent: false,
            }),
            Some(None) => None,
        };
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        let data = base64::engine::general_purpose::STANDARD.encode(edited.as_bytes());
        self.spawn_rpc(async move {
            let saved = client
                .files_write(FilesWriteParams {
                    machine,
                    runtime,
                    session,
                    path: request.path.clone(),
                    data,
                    expect,
                })
                .await;
            let update = match saved {
                Ok(written) => RpcUpdate::FilesChanged {
                    result: Ok(format!("Saved {}", written.path)),
                    reveal: None,
                },
                Err(error) if error.error_code() == Some("fs_conflict") => {
                    let now = error
                        .error_data()
                        .and_then(|data| data.fields.get("sha256").cloned())
                        .and_then(|sha| sha.as_str().map(str::to_owned));
                    RpcUpdate::FileEditConflicted {
                        conflict: Box::new(FileEditConflict {
                            request,
                            edited,
                            now,
                        }),
                    }
                }
                Err(error) => RpcUpdate::Notice(message_of(&error)),
            };
            let _ = updates.send(update);
        });
    }

    pub(in crate::ui) fn install_file_edit_conflict(&mut self, conflict: Box<FileEditConflict>) {
        self.status = format!(
            "{} changed on disk since you opened it: r reload (drops yours) · o overwrite · k keep my copy",
            conflict.request.path
        );
        self.files_panel.edit_conflict = Some(conflict);
    }

    /// Keeps the edited text in a file of this computer and says where.
    fn files_keep_copy(&mut self, conflict: &FileEditConflict) {
        let name = Path::new(&conflict.request.path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".to_owned());
        let kept = tempfile::Builder::new()
            .prefix("cookie-kept-")
            .suffix(&format!("-{name}"))
            .tempfile()
            .and_then(|file| {
                std::fs::write(file.path(), conflict.edited.as_bytes())?;
                file.keep().map_err(|error| error.error)
            });
        self.status = match kept {
            Ok((_, path)) => format!("Your copy is in {}", path.display()),
            Err(error) => format!("Could not keep your copy: {error}"),
        };
    }

    /// `U`: uploads the file or folder `local` of this computer into the
    /// folder shown, over the connection.
    fn files_upload(&mut self, local: String) {
        let local = match local.strip_prefix("~/") {
            Some(rest) => std::env::var_os("HOME").map_or_else(
                || PathBuf::from(&local),
                |home| PathBuf::from(home).join(rest),
            ),
            None => PathBuf::from(&local),
        };
        self.files_upload_path(local, Some((UPLOAD_CONFIRM_FILES, UPLOAD_CONFIRM_BYTES)));
    }

    /// A large folder upload's question, once its walk passed `limit`.
    pub(in crate::ui) fn install_large_upload(&mut self, large: LargeUpload) {
        self.status = large.question();
        self.files_panel.confirm_upload = Some(large);
    }

    /// Uploads `local` into the folder shown. The walk of a folder runs off
    /// the UI thread and reports how far it got; past `limit` it stops and
    /// asks first.
    fn files_upload_path(&mut self, local: PathBuf, limit: Option<(usize, u64)>) {
        let Some(place) = self.files_panel.place.clone() else {
            return;
        };
        let (machine, runtime, session) = names(&place);
        let folder = self.files_panel_folder();
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.status = format!("Reading {}…", local.display());
        self.spawn_rpc(async move {
            let walked = {
                let local = local.clone();
                let updates = updates.clone();
                tokio::task::spawn_blocking(move || {
                    local_files(&local, limit, &mut |files, bytes| {
                        let _ = updates.send(RpcUpdate::Notice(format!(
                            "Reading {}: {files} files, {}…",
                            local.display(),
                            byte_size(bytes)
                        )));
                    })
                })
                .await
            };
            let files = match walked {
                Ok(Ok(LocalFiles::Found(files))) if !files.is_empty() => files,
                Ok(Ok(LocalFiles::Found(_))) => {
                    let _ = updates.send(RpcUpdate::Notice(format!(
                        "{} holds no files",
                        local.display()
                    )));
                    return;
                }
                Ok(Ok(LocalFiles::Large { files, bytes })) => {
                    let _ = updates.send(RpcUpdate::FilesUploadLarge {
                        large: LargeUpload {
                            local,
                            files,
                            bytes,
                        },
                    });
                    return;
                }
                Ok(Err(error)) => {
                    let _ = updates.send(RpcUpdate::Status(error));
                    return;
                }
                Err(error) => {
                    let _ =
                        updates.send(RpcUpdate::Status(format!("{}: {error}", local.display())));
                    return;
                }
            };
            let begun = client
                .files_upload_begin(FilesUploadBeginParams {
                    to: FilesDestination {
                        machine,
                        runtime,
                        session,
                        path: folder,
                    },
                    items: files
                        .iter()
                        .map(|(_, path, size)| FilesUploadItem {
                            path: path.clone(),
                            size: *size,
                        })
                        .collect(),
                })
                .await;
            let begun = match begun {
                Ok(begun) => begun,
                Err(error) => {
                    let _ = updates.send(RpcUpdate::Notice(message_of(&error)));
                    return;
                }
            };
            let op = begun.op.op.clone();
            let _ = updates.send(RpcUpdate::FilesOpStarted {
                op: Box::new(begun.op),
            });
            for (index, (local, path, _)) in files.iter().enumerate() {
                let item = u32::try_from(index).unwrap_or(u32::MAX);
                loop {
                    let sent = send_item(&client, &op, item, local).await;
                    match sent {
                        Ok(()) => break,
                        Err(error) if error.as_deref() == Some("fs_conflict") => {
                            // Answered on the last line, then sent again.
                            if !wait_resolved(&client, &op).await {
                                return;
                            }
                        }
                        Err(error) => {
                            let _ = updates.send(RpcUpdate::Notice(format!(
                                "{path}: {}",
                                error.unwrap_or_default()
                            )));
                            break;
                        }
                    }
                }
            }
        });
    }
}

/// Sends one item of an upload in chunks; a conflict is `Some("fs_conflict")`.
async fn send_item(
    client: &cookie_agent_protocol_transport::Client,
    op: &str,
    item: u32,
    local: &Path,
) -> Result<(), Option<String>> {
    use tokio::io::AsyncReadExt as _;
    let mut file = tokio::fs::File::open(local)
        .await
        .map_err(|error| Some(format!("{}: {error}", local.display())))?;
    let mut offset = 0_u64;
    let mut buffer = vec![0_u8; 1024 * 1024];
    let conflict = |error: cookie_agent_protocol_transport::ClientError| {
        if error.error_code() == Some("fs_conflict") {
            Some("fs_conflict".to_owned())
        } else {
            Some(message_of(&error))
        }
    };
    loop {
        let read = file
            .read(&mut buffer)
            .await
            .map_err(|error| Some(format!("{}: {error}", local.display())))?;
        if read == 0 {
            break;
        }
        client
            .files_upload_chunk(FilesUploadChunkParams {
                op: op.to_owned(),
                item,
                offset,
                data: base64::engine::general_purpose::STANDARD.encode(&buffer[..read]),
            })
            .await
            .map_err(conflict)?;
        offset += read as u64;
    }
    client
        .files_upload_finish(FilesUploadFinishParams {
            op: op.to_owned(),
            item,
        })
        .await
        .map(|_| ())
        .map_err(conflict)
}

/// Waits for upload `op` to leave its conflict: whether it goes on.
async fn wait_resolved(client: &cookie_agent_protocol_transport::Client, op: &str) -> bool {
    loop {
        let state = client
            .files_ops(FilesOpsParams {})
            .await
            .ok()
            .and_then(|listed| listed.ops.into_iter().find(|known| known.op == op))
            .map(|known| known.state);
        match state {
            Some(FilesOpState::Running) => return true,
            Some(FilesOpState::Conflict) => {
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            }
            _ => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{LocalFiles, local_files};

    #[test]
    fn a_folder_walk_stops_past_its_limits() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("up");
        std::fs::create_dir_all(folder.join("deep")).unwrap();
        std::fs::write(folder.join("a.txt"), "aaaa").unwrap();
        std::fs::write(folder.join("deep/b.txt"), "bb").unwrap();
        std::fs::write(folder.join("deep/c.txt"), "c").unwrap();
        let mut quiet = |_: usize, _: u64| {};

        let Ok(LocalFiles::Found(found)) = local_files(&folder, None, &mut quiet) else {
            panic!("every file");
        };
        let paths = found
            .iter()
            .map(|(_, path, _)| path.as_str())
            .collect::<Vec<_>>();
        assert_eq!(paths, ["up/a.txt", "up/deep/b.txt", "up/deep/c.txt"]);
        assert!(matches!(
            local_files(&folder, Some((3, 7)), &mut quiet),
            Ok(LocalFiles::Found(_))
        ));
        assert!(matches!(
            local_files(&folder, Some((2, 1 << 20)), &mut quiet),
            Ok(LocalFiles::Large { files: 3, .. })
        ));
        assert!(matches!(
            local_files(&folder, Some((100, 6)), &mut quiet),
            Ok(LocalFiles::Large { bytes: 7, .. })
        ));
    }
}

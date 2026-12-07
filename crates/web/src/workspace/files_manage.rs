//! Changing a machine's files from the Files view
//! (`docs/site/specs/file-browsing.md` sections 7.7 to 7.10, client
//! protocol 1.114.0 and 1.115.0): rename, delete, new file and folder, the
//! page's clipboard and paste, uploads, and the operations the daemon runs
//! with their conflicts. The views are `crate::views::files_manage`.

use cookie_agent_client_state::files::{FilesPlace, join};
use cookie_agent_protocol::{
    FileEntry, FilesConflictChoice, FilesCopyParams, FilesDestination, FilesExpect, FilesOp,
    FilesOpRef, FilesOpResolveParams, FilesOpState, FilesOpsParams, FilesRemoveParams,
    FilesRenameParams, FilesSources, FilesUploadBeginParams, FilesUploadChunkParams,
    FilesUploadFinishParams, FilesUploadItem, FilesWriteParams,
};
use leptos::{prelude::*, task::spawn_local};
use wasm_bindgen::{JsCast as _, JsValue};
use wasm_bindgen_futures::JsFuture;

use super::{FilesState, Workspace, files::names};

/// What the page's clipboard holds: items of one folder of one place.
#[derive(Clone, Debug, PartialEq)]
pub struct FilesClip {
    pub place: FilesPlace,
    pub folder: String,
    pub names: Vec<String>,
    /// A paste moves them.
    pub cut: bool,
}

/// A name being typed in the listing.
#[derive(Clone, Debug, PartialEq)]
pub enum Naming {
    /// A new name for the entry of this name.
    Rename(String),
    NewFolder,
    NewFile,
}

/// A file to upload, and where under the destination it goes.
#[derive(Clone)]
pub struct UploadFile {
    pub file: web_sys::File,
    /// Relative to the destination folder, `/`-separated.
    pub path: String,
}

/// Whether `name` is one path segment, or why not.
pub fn name_problem(name: &str) -> Option<&'static str> {
    let name = name.trim();
    if name.is_empty() {
        Some("Give it a name")
    } else if name == "." || name == ".." {
        Some("A name cannot be . or ..")
    } else if name.contains('/') || name.contains('\\') {
        Some("A name cannot hold / or \\")
    } else {
        None
    }
}

/// Whether `op` has ended.
pub fn op_ended(op: &FilesOp) -> bool {
    matches!(
        op.state,
        FilesOpState::Done | FilesOpState::Failed | FilesOpState::Cancelled
    )
}

impl Workspace {
    /// Whether the daemon changes files (client protocol 1.115.0).
    pub fn changes_files(self) -> bool {
        self.files_change.get()
    }

    /// Installs a `file.op.changed`.
    pub fn install_files_op(self, op: FilesOp) {
        let ended = op_ended(&op);
        let folder = op.to.path.clone();
        let source_folder = op.from.as_ref().map(|from| {
            from.path
                .rsplit_once('/')
                .map_or("/", |(folder, _)| folder)
                .to_owned()
        });
        let moving = op.kind == cookie_agent_protocol::FilesOpKind::Move;
        let was_running = self.files_ops.with_untracked(|ops| {
            ops.iter()
                .any(|known| known.op == op.op && !op_ended(known))
        });
        self.files_ops.update(|ops| {
            match ops.iter_mut().find(|known| known.op == op.op) {
                Some(known) => *known = op,
                None => ops.insert(0, op),
            }
            ops.truncate(30);
        });
        if ended && was_running {
            // The folders it changed show what it did.
            for state in [self.files, self.session_files] {
                let shown = state.path.get_untracked();
                let touched = shown.as_deref() == Some(folder.as_str())
                    || (moving && shown.as_deref() == source_folder.as_deref());
                if touched {
                    self.list_files_in(state);
                }
            }
        }
    }

    /// Reads `file.op.list`, on connect.
    pub fn poll_files_ops(self) {
        if !self.changes_files() {
            return;
        }
        let Some(client) = self.client() else {
            return;
        };
        spawn_local(async move {
            if let Ok(listed) = client.files_ops(FilesOpsParams {}).await {
                self.files_ops.set(listed.ops);
            }
        });
    }

    /// The operation waiting on a conflict, first come first.
    pub fn files_conflict(self) -> Option<FilesOp> {
        self.files_ops.with(|ops| {
            ops.iter()
                .rev()
                .find(|op| op.state == FilesOpState::Conflict && op.conflict.is_some())
                .cloned()
        })
    }

    /// Answers the conflict of operation `op`.
    pub fn files_resolve(self, op: String, choice: FilesConflictChoice, all: bool) {
        let Some(client) = self.client() else {
            return;
        };
        spawn_local(async move {
            if let Err(error) = client
                .files_op_resolve(FilesOpResolveParams { op, choice, all })
                .await
            {
                self.status.set(crate::errors::describe_full(&error));
            }
        });
    }

    /// Stops operation `op`.
    pub fn files_cancel(self, op: String) {
        let Some(client) = self.client() else {
            return;
        };
        spawn_local(async move {
            if let Err(error) = client.files_op_cancel(FilesOpRef { op }).await {
                self.status.set(crate::errors::describe_full(&error));
            }
        });
    }

    /// The entries of `state`'s listing named `names`.
    pub fn files_entries(state: FilesState, names: &[String]) -> Vec<FileEntry> {
        state.listing.with_untracked(|listing| {
            listing
                .as_ref()
                .and_then(|listing| listing.as_ref().ok())
                .map(|listing| {
                    listing
                        .entries
                        .iter()
                        .filter(|entry| names.contains(&entry.name))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default()
        })
    }

    /// What an action acts on: the marked entries, or the one named.
    pub fn files_targets(state: FilesState, name: Option<&str>) -> Vec<String> {
        let marked = state.marked.get_untracked();
        match name {
            Some(name) if !marked.iter().any(|marked| marked == name) => vec![name.to_owned()],
            _ if !marked.is_empty() => marked,
            Some(name) => vec![name.to_owned()],
            None => state.selected.get_untracked().into_iter().collect(),
        }
    }

    /// Puts `names` of `state`'s folder on the page's clipboard.
    pub fn files_clip(self, state: FilesState, names: Vec<String>, cut: bool) {
        let (Some(place), Some(folder)) = (self.files_place_of(state), state.path.get_untracked())
        else {
            return;
        };
        if names.is_empty() {
            return;
        }
        self.files_clipboard.set(Some(FilesClip {
            place,
            folder,
            names,
            cut,
        }));
    }

    /// Pastes the clipboard into `state`'s folder.
    pub fn files_paste(self, state: FilesState) {
        let Some(clip) = self.files_clipboard.get_untracked() else {
            return;
        };
        let (Some(place), Some(folder)) = (self.files_place_of(state), state.path.get_untracked())
        else {
            return;
        };
        let paths = clip
            .names
            .iter()
            .map(|name| join(&clip.folder, name))
            .collect::<Vec<_>>();
        if same_files(&clip.place, &place)
            && paths
                .iter()
                .any(|path| folder == *path || folder.starts_with(&format!("{path}/")))
        {
            self.status
                .set("A folder cannot go into itself or a folder below it".to_owned());
            return;
        }
        if clip.cut && same_files(&clip.place, &place) && clip.folder == folder {
            self.status
                .set("They are in this folder already".to_owned());
            return;
        }
        if clip.cut {
            self.files_clipboard.set(None);
        }
        self.files_transfer(clip.place, paths, place, folder, clip.cut);
    }

    /// Copies or moves `paths` of `from` into `folder` of `to`.
    pub fn files_transfer(
        self,
        from: FilesPlace,
        paths: Vec<String>,
        to: FilesPlace,
        folder: String,
        moving: bool,
    ) {
        let Some(client) = self.client() else {
            return;
        };
        let (machine, runtime, session) = names(&from);
        let (to_machine, to_runtime, to_session) = names(&to);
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
        self.files_tray.set(true);
        spawn_local(async move {
            let started = if moving {
                client.files_move(params).await
            } else {
                client.files_copy(params).await
            };
            match started {
                Ok(started) => self.install_files_op(started.op),
                Err(error) => self.status.set(crate::errors::describe_full(&error)),
            }
        });
    }

    /// Gives `name` of `state`'s folder the name `new`.
    pub async fn files_rename(
        self,
        state: FilesState,
        name: String,
        new: String,
    ) -> Result<(), String> {
        let client = self.client().ok_or_else(|| "not connected".to_owned())?;
        let place = self
            .files_place_of(state)
            .ok_or_else(|| "nothing is browsed".to_owned())?;
        let folder = state
            .path
            .get_untracked()
            .ok_or_else(|| "no folder is shown".to_owned())?;
        let (machine, runtime, session) = names(&place);
        client
            .files_rename(FilesRenameParams {
                machine,
                runtime,
                session,
                path: join(&folder, &name),
                name: new.trim().to_owned(),
            })
            .await
            .map_err(|error| crate::errors::describe_full(&error))?;
        if state.selected.get_untracked().as_deref() == Some(name.as_str()) {
            state.selected.set(Some(new.trim().to_owned()));
        }
        state.marked.set(Vec::new());
        self.list_files_in(state);
        Ok(())
    }

    /// Makes `name` in `state`'s folder: a folder, or an empty file.
    pub async fn files_create(
        self,
        state: FilesState,
        name: String,
        folder_kind: bool,
    ) -> Result<(), String> {
        let place = self
            .files_place_of(state)
            .ok_or_else(|| "nothing is browsed".to_owned())?;
        let folder = state
            .path
            .get_untracked()
            .ok_or_else(|| "no folder is shown".to_owned())?;
        let path = join(&folder, name.trim());
        if folder_kind {
            self.files_mkdir(&place, path).await?;
        } else {
            let client = self.client().ok_or_else(|| "not connected".to_owned())?;
            let (machine, runtime, session) = names(&place);
            client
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
                .map_err(|error| crate::errors::describe_full(&error))?;
        }
        state.cursor.set(Some(name.trim().to_owned()));
        self.list_files_in(state);
        if !folder_kind {
            // A new text file opens in the editor.
            self.files_edit(state, name.trim().to_owned());
        }
        Ok(())
    }

    /// Removes `names` of `state`'s folder permanently: the ones that
    /// failed, with why.
    pub async fn files_remove(
        self,
        state: FilesState,
        names_to_remove: Vec<String>,
    ) -> Result<Vec<(String, String)>, String> {
        let client = self.client().ok_or_else(|| "not connected".to_owned())?;
        let place = self
            .files_place_of(state)
            .ok_or_else(|| "nothing is browsed".to_owned())?;
        let folder = state
            .path
            .get_untracked()
            .ok_or_else(|| "no folder is shown".to_owned())?;
        let (machine, runtime, session) = names(&place);
        let removed = client
            .files_remove(FilesRemoveParams {
                machine,
                runtime,
                session,
                paths: names_to_remove
                    .iter()
                    .map(|name| join(&folder, name))
                    .collect(),
            })
            .await
            .map_err(|error| crate::errors::describe_full(&error))?;
        if state
            .selected
            .get_untracked()
            .is_some_and(|selected| names_to_remove.contains(&selected))
        {
            state.selected.set(None);
        }
        state.marked.set(Vec::new());
        self.list_files_in(state);
        Ok(removed
            .failed
            .into_iter()
            .map(|failure| {
                let name = failure
                    .path
                    .rsplit_once('/')
                    .map_or(failure.path.as_str(), |(_, name)| name)
                    .to_owned();
                (name, failure.error)
            })
            .collect())
    }

    /// Uploads `files` into `folder` of `state`'s place: one operation,
    /// each item over HTTP, or in chunks when HTTP fails.
    pub fn files_upload(self, state: FilesState, folder: Option<String>, files: Vec<UploadFile>) {
        let Some(client) = self.client() else {
            return;
        };
        if files.is_empty() {
            return;
        }
        let Some(place) = self.files_place_of(state) else {
            return;
        };
        let Some(folder) = folder.or_else(|| state.path.get_untracked()) else {
            return;
        };
        let (machine, runtime, session) = names(&place);
        let params = FilesUploadBeginParams {
            to: FilesDestination {
                machine,
                runtime,
                session,
                path: folder,
            },
            items: files
                .iter()
                .map(|upload| FilesUploadItem {
                    path: upload.path.clone(),
                    size: upload.file.size() as u64,
                })
                .collect(),
        };
        let base = self.share_page_base.get_untracked();
        self.files_tray.set(true);
        spawn_local(async move {
            let begun = match client.files_upload_begin(params).await {
                Ok(begun) => begun,
                Err(error) => {
                    self.status.set(crate::errors::describe_full(&error));
                    return;
                }
            };
            let op = begun.op.op.clone();
            self.install_files_op(begun.op);
            let mut http = !base.is_empty();
            for (index, (upload, url)) in files.iter().zip(begun.urls).enumerate() {
                let item = u32::try_from(index).unwrap_or(u32::MAX);
                if self.op_state(&op).is_some_and(|state| {
                    state != FilesOpState::Running && state != FilesOpState::Conflict
                }) {
                    return;
                }
                loop {
                    let sent = if http {
                        put_file(&format!("{base}{url}"), &upload.file).await
                    } else {
                        self.chunk_file(&op, item, &upload.file).await
                    };
                    match sent {
                        Sent::Done => break,
                        Sent::Conflict => {
                            // Wait until the conflict is answered, then
                            // send it again.
                            if !self.wait_resolved(&op).await {
                                return;
                            }
                        }
                        Sent::NoHttp if http => http = false,
                        Sent::NoHttp => return,
                        Sent::Failed(error) => {
                            self.status.set(format!("{}: {error}", upload.path));
                            break;
                        }
                    }
                }
            }
        });
    }

    fn op_state(self, op: &str) -> Option<FilesOpState> {
        self.files_ops.with_untracked(|ops| {
            ops.iter()
                .find(|known| known.op == op)
                .map(|known| known.state)
        })
    }

    /// Waits for operation `op` to leave its conflict: whether it goes on.
    async fn wait_resolved(self, op: &str) -> bool {
        loop {
            match self.op_state(op) {
                Some(FilesOpState::Running) => return true,
                Some(FilesOpState::Conflict) | None => {
                    gloo_timers::future::TimeoutFuture::new(200).await;
                }
                Some(_) => return false,
            }
        }
    }

    /// Sends `file` as item `item` of upload `op` over the WebSocket.
    async fn chunk_file(self, op: &str, item: u32, file: &web_sys::File) -> Sent {
        use base64::Engine as _;
        let Some(client) = self.client() else {
            return Sent::NoHttp;
        };
        let size = file.size() as u64;
        let chunk = 1024 * 1024_u64;
        let mut offset = 0;
        while offset < size {
            let end = (offset + chunk).min(size);
            #[allow(clippy::cast_precision_loss)]
            let piece = match file.slice_with_f64_and_f64(offset as f64, end as f64) {
                Ok(piece) => piece,
                Err(error) => return Sent::Failed(format!("{error:?}")),
            };
            let bytes = match JsFuture::from(piece.array_buffer()).await {
                Ok(buffer) => js_sys::Uint8Array::new(&buffer).to_vec(),
                Err(error) => return Sent::Failed(format!("{error:?}")),
            };
            let sent = client
                .files_upload_chunk(FilesUploadChunkParams {
                    op: op.to_owned(),
                    item,
                    offset,
                    data: base64::engine::general_purpose::STANDARD.encode(&bytes),
                })
                .await;
            match sent {
                Ok(_) => {}
                Err(error) if is_conflict(&error) => return Sent::Conflict,
                Err(error) => return Sent::Failed(crate::errors::describe_full(&error)),
            }
            offset = end;
        }
        match client
            .files_upload_finish(FilesUploadFinishParams {
                op: op.to_owned(),
                item,
            })
            .await
        {
            Ok(_) => Sent::Done,
            Err(error) if is_conflict(&error) => Sent::Conflict,
            Err(error) => Sent::Failed(crate::errors::describe_full(&error)),
        }
    }
}

/// Whether two places see the same files.
pub fn same_files(left: &FilesPlace, right: &FilesPlace) -> bool {
    left.key() == right.key() && left.session == right.session
}

fn is_conflict(error: &cookie_agent_protocol_transport::ClientError) -> bool {
    error.error_code() == Some("fs_conflict")
}

/// How sending one item went.
enum Sent {
    Done,
    /// Its name is taken and nobody has said what to do.
    Conflict,
    /// HTTP does not reach the daemon.
    NoHttp,
    Failed(String),
}

/// `PUT`s `file` to `url`.
async fn put_file(url: &str, file: &web_sys::File) -> Sent {
    let Some(window) = web_sys::window() else {
        return Sent::NoHttp;
    };
    let init = web_sys::RequestInit::new();
    init.set_method("PUT");
    init.set_body(file);
    let response = match JsFuture::from(window.fetch_with_str_and_init(url, &init)).await {
        Ok(response) => response,
        Err(_) => return Sent::NoHttp,
    };
    let Ok(response) = response.dyn_into::<web_sys::Response>() else {
        return Sent::NoHttp;
    };
    match response.status() {
        201 | 204 => Sent::Done,
        409 => Sent::Conflict,
        status => {
            let text = match response.text() {
                Ok(text) => JsFuture::from(text)
                    .await
                    .ok()
                    .and_then(|text| text.as_string())
                    .unwrap_or_default(),
                Err(_) => String::new(),
            };
            Sent::Failed(if text.is_empty() {
                format!("the daemon answered {status}")
            } else {
                text
            })
        }
    }
}

/// The files a drop carries, folders walked, each with its path relative
/// to the drop.
pub async fn dropped_files(transfer: &web_sys::DataTransfer) -> Vec<UploadFile> {
    let items = transfer.items();
    let mut entries = Vec::new();
    for index in 0..items.length() {
        if let Some(item) = items.get(index)
            && let Ok(Some(entry)) = item.webkit_get_as_entry()
        {
            entries.push(entry);
        }
    }
    if entries.is_empty() {
        // No entries API: the files alone.
        return crate::files::files_of(transfer.files())
            .into_iter()
            .map(|file| UploadFile {
                path: file.name(),
                file,
            })
            .collect();
    }
    let mut found = Vec::new();
    let mut stack = entries
        .into_iter()
        .map(|entry| (entry, String::new()))
        .collect::<Vec<_>>();
    while let Some((entry, under)) = stack.pop() {
        let path = if under.is_empty() {
            entry.name()
        } else {
            format!("{under}/{}", entry.name())
        };
        if entry.is_directory() {
            let folder: web_sys::FileSystemDirectoryEntry = entry.unchecked_into();
            let reader = folder.create_reader();
            loop {
                let batch = read_entries(&reader).await;
                if batch.is_empty() {
                    break;
                }
                for child in batch {
                    stack.push((child, path.clone()));
                }
            }
        } else if entry.is_file() {
            let file_entry: web_sys::FileSystemFileEntry = entry.unchecked_into();
            if let Some(file) = entry_file(&file_entry).await {
                found.push(UploadFile { file, path });
            }
        }
    }
    found.sort_by(|left, right| left.path.cmp(&right.path));
    found
}

/// The next entries of a folder reader; empty at the end.
async fn read_entries(
    reader: &web_sys::FileSystemDirectoryReader,
) -> Vec<web_sys::FileSystemEntry> {
    let promise = js_sys::Promise::new(&mut |resolve, reject| {
        let resolve = wasm_bindgen::closure::Closure::once_into_js(move |entries: JsValue| {
            let _ = resolve.call1(&JsValue::NULL, &entries);
        });
        let reject = wasm_bindgen::closure::Closure::once_into_js(move |error: JsValue| {
            let _ = reject.call1(&JsValue::NULL, &error);
        });
        if reader
            .read_entries_with_callback_and_callback(
                resolve.unchecked_ref(),
                reject.unchecked_ref(),
            )
            .is_err()
        {
            let _ = reject
                .unchecked_ref::<js_sys::Function>()
                .call0(&JsValue::NULL);
        }
    });
    match JsFuture::from(promise).await {
        Ok(entries) => js_sys::Array::from(&entries)
            .iter()
            .filter_map(|entry| entry.dyn_into::<web_sys::FileSystemEntry>().ok())
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// The file a file entry stands for.
async fn entry_file(entry: &web_sys::FileSystemFileEntry) -> Option<web_sys::File> {
    let promise = js_sys::Promise::new(&mut |resolve, reject| {
        let resolve = wasm_bindgen::closure::Closure::once_into_js(move |file: JsValue| {
            let _ = resolve.call1(&JsValue::NULL, &file);
        });
        let reject = wasm_bindgen::closure::Closure::once_into_js(move |error: JsValue| {
            let _ = reject.call1(&JsValue::NULL, &error);
        });
        entry.file_with_callback_and_callback(resolve.unchecked_ref(), reject.unchecked_ref());
    });
    JsFuture::from(promise).await.ok()?.dyn_into().ok()
}

/// The files a file input chose, each under its folder's relative path
/// when the input picks folders.
pub fn chosen_files(input: &web_sys::HtmlInputElement) -> Vec<UploadFile> {
    crate::files::files_of(input.files())
        .into_iter()
        .map(|file| {
            let relative = js_sys::Reflect::get(&file, &JsValue::from_str("webkitRelativePath"))
                .ok()
                .and_then(|path| path.as_string())
                .filter(|path| !path.is_empty());
            UploadFile {
                path: relative.unwrap_or_else(|| file.name()),
                file,
            }
        })
        .collect()
}

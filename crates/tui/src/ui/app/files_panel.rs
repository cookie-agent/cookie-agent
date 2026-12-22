//! `/files [path]` (`docs/site/specs/file-browsing.md` section 8): a
//! machine's folders with a preview of the highlighted file, on the
//! session's machine at its first workspace, or at the path given; the
//! paths call rows name open it at their file. The same listing is the
//! workspace field's folder picker (`Ctrl+O` in the *Attach* form), which
//! lists folders only and puts the folder chosen into the field.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use cookie_agent_client_state::{
    files::{
        FilesPlace, Preview, TUI_TEXT_PREVIEW_BYTES, files_fragment, join, place_reaching, places,
        resolve_path, session_places, split_path,
    },
    memory::message_of,
    paths::display_path,
};
use cookie_agent_protocol::{
    FileEntry, FileEntryKind, FileKind, FileMark, FilesListParams, FilesListResult,
    FilesMkdirParams, FilesReadParams, FilesReadResult, MachinesListResult, RuntimeId,
    RuntimeListing, RuntimesConnectParams,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    layout::{Position, Rect},
    text::{Line, Span},
    widgets::Paragraph,
};
use unicode_width::UnicodeWidthStr;

use super::{App, Modal, RpcUpdate, keys::edit_plain_input, paint_panel, truncate_with_ellipsis};
use crate::ui::input::InputState;

/// Two clicks on one row this close together open it.
const DOUBLE_CLICK: Duration = Duration::from_millis(500);

/// What the panel's bottom line asks for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::ui) enum FilesPrompt {
    /// `/`: keep the names that contain it.
    Filter,
    /// `g`: a folder to go to.
    Path,
    /// `n`: a new folder's name.
    NewFolder,
    /// `R`: the highlighted entry's new name (client protocol 1.115).
    Rename,
    /// `N`: a new file's name.
    NewFile,
    /// `U`: a file or folder of this computer to upload.
    Upload,
}

/// The folder picker's errand: the *Attach* form's workspace field gets
/// the folder chosen, and Esc returns to it unchanged.
#[derive(Clone, Debug)]
pub(in crate::ui) struct FilesPick;

/// A row of the listing.
#[derive(Clone, Debug)]
pub(in crate::ui) enum FilesRow {
    /// The folder picker's first row: the folder shown.
    UseThis,
    Entry(FileEntry),
}

/// What the preview shows of the highlighted file.
#[derive(Clone, Debug)]
pub(in crate::ui) enum FileShown {
    /// Its first bytes as text, highlighted.
    Text {
        lines: Arc<[Line<'static>]>,
        /// The file goes on past what was read.
        cut: bool,
    },
    /// Not text: its kind and size, and the web link.
    Info { media_type: String },
}

#[derive(Clone, Debug)]
pub(in crate::ui) struct FilePreview {
    pub(in crate::ui) path: String,
    pub(in crate::ui) size: Option<u64>,
    pub(in crate::ui) modified: Option<String>,
    pub(in crate::ui) shown: Result<FileShown, String>,
}

#[derive(Default)]
pub(in crate::ui) struct FilesPanelState {
    /// Where the listing is; `None` until one is known.
    pub(in crate::ui) place: Option<FilesPlace>,
    /// The session's workspaces, each a place with its folder.
    pub(in crate::ui) workspaces: Vec<(FilesPlace, String)>,
    /// `machine.list`, for the other places (`m`).
    pub(in crate::ui) machines: Option<Result<MachinesListResult, String>>,
    /// `runtime.list`, for the template runtimes a place connects.
    pub(in crate::ui) runtimes: Vec<RuntimeListing>,
    /// Connections still on their way, even after switching places.
    connecting: BTreeSet<RuntimeId>,
    /// The folder asked for; the listing names it normalized.
    pub(in crate::ui) path: String,
    pub(in crate::ui) listing: Option<Result<FilesListResult, String>>,
    pub(in crate::ui) loading: bool,
    /// The highlighted row, among [`App::files_rows`].
    pub(in crate::ui) selected: usize,
    /// The first row in view.
    pub(in crate::ui) scroll: usize,
    pub(in crate::ui) filter: String,
    pub(in crate::ui) hidden: bool,
    pub(in crate::ui) prompt: Option<(FilesPrompt, InputState)>,
    /// The highlighted file's preview, or the one on its way.
    pub(in crate::ui) preview: Option<FilePreview>,
    /// Arrows scroll the preview, after Enter on a file.
    pub(in crate::ui) preview_focus: bool,
    pub(in crate::ui) preview_scroll: usize,
    /// The places list (`m`) is up, with its highlighted row.
    pub(in crate::ui) choosing_place: Option<usize>,
    /// The panel is the workspace field's folder picker.
    pub(in crate::ui) pick: Option<FilesPick>,
    /// A name to highlight once the listing lands.
    pub(in crate::ui) reveal: Option<String>,
    /// Answers to an older request are dropped.
    pub(in crate::ui) generation: u64,
    pub(in crate::ui) last_click: Option<(usize, Instant)>,
    /// The rows Space marked, by name.
    pub(in crate::ui) marked: Vec<String>,
    /// The entry a rename prompt renames.
    pub(in crate::ui) renaming: Option<String>,
    /// The entries a delete waits on `y` for.
    pub(in crate::ui) confirm_delete: Option<Vec<String>>,
    /// A large folder upload waiting on `y`.
    pub(in crate::ui) confirm_upload: Option<super::files_manage_panel::LargeUpload>,
    /// What `c` or `x` took, kept while the panel is closed.
    pub(in crate::ui) clipboard: Option<super::files_manage_panel::FilesClip>,
    /// Copies, moves, and uploads, newest first, from `file.op.changed`.
    pub(in crate::ui) ops: Vec<cookie_agent_protocol::FilesOp>,
    /// An editor's save that found the file changed on disk.
    pub(in crate::ui) edit_conflict: Option<Box<super::files_manage_panel::FileEditConflict>>,
}

/// The panel's rows and regions this frame, which clicks and hovers use.
#[derive(Default)]
pub(in crate::ui) struct FilesHits {
    pub(in crate::ui) rows: Vec<(Rect, usize)>,
    pub(in crate::ui) places: Vec<(Rect, usize)>,
    pub(in crate::ui) list: Option<Rect>,
    pub(in crate::ui) preview: Option<Rect>,
}

impl FilesPanelState {
    fn rows(&self) -> Vec<FilesRow> {
        let mut rows = Vec::new();
        if self.pick.is_some() {
            rows.push(FilesRow::UseThis);
        }
        if let Some(Ok(listing)) = &self.listing {
            let filter = self.filter.to_lowercase();
            rows.extend(
                listing
                    .entries
                    .iter()
                    .filter(|entry| {
                        filter.is_empty() || entry.name.to_lowercase().contains(&filter)
                    })
                    .cloned()
                    .map(FilesRow::Entry),
            );
        }
        rows
    }

    /// The folder the listing shows.
    fn folder(&self) -> &str {
        match &self.listing {
            Some(Ok(listing)) => &listing.path,
            _ => &self.path,
        }
    }

    fn home(&self) -> Option<&str> {
        match &self.listing {
            Some(Ok(listing)) => listing.home.as_deref(),
            _ => None,
        }
    }

    /// A pending connection only holds up the place that asked for it.
    fn connecting(&self) -> Option<&RuntimeId> {
        let runtime = self.place.as_ref()?.connect.as_ref()?;
        self.connecting.contains(runtime).then_some(runtime)
    }

    /// The places `m` offers: the session's workspaces, then the machines.
    fn place_choices(&self) -> Vec<(FilesPlace, Option<String>)> {
        let mut choices = self
            .workspaces
            .iter()
            .map(|(place, workspace)| (place.clone(), Some(workspace.clone())))
            .collect::<Vec<_>>();
        if let Some(Ok(machines)) = &self.machines {
            choices.extend(
                places(machines, &self.runtimes)
                    .into_iter()
                    .map(|place| (place, None)),
            );
        }
        choices
    }
}

/// Whether `entry` opens as a folder.
fn is_folder(entry: &FileEntry) -> bool {
    entry.kind == FileEntryKind::Folder
        || (entry.kind == FileEntryKind::Link && entry.target_kind == Some(FileKind::Folder))
}

/// A size as people read it.
fn size_text(size: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if size < 1000 {
        return format!("{size} B");
    }
    #[allow(clippy::cast_precision_loss)]
    let mut value = size as f64 / 1000.0;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if value < 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
}

impl App {
    /// Whether `runtime` is connected and lists its folders, by the
    /// `/runtime` panel's machines.
    pub(in crate::ui) fn runtime_browses(&self, runtime: &RuntimeId) -> bool {
        matches!(&self.runtime_panel.machines, Some(Ok(machines)) if machines
                .machines
                .iter()
                .any(|machine| machine
                    .connected
                    .iter()
                    .any(|connected| &connected.runtime_id == runtime && connected.browse)))
    }

    /// The selected session's workspaces as places.
    fn session_file_places(&self) -> Vec<(FilesPlace, String)> {
        let Some(session) = self.selected.filter(|_| self.new_session_draft.is_none()) else {
            return Vec::new();
        };
        let Some(state) = self.store.sessions.get(&session) else {
            return Vec::new();
        };
        session_places(
            state.runtime_attachments.attachments(),
            session,
            |runtime| {
                self.runtime_machines.as_ref().map_or_else(
                    || runtime.to_string(),
                    |machines| machines.machine_name(runtime),
                )
            },
        )
    }

    /// Opens the panel fresh, on the session's places.
    fn begin_files_panel(&mut self, pick: Option<FilesPick>) -> bool {
        let machines = self.files_panel.machines.take();
        let runtimes = std::mem::take(&mut self.files_panel.runtimes);
        let clipboard = self.files_panel.clipboard.take();
        let ops = std::mem::take(&mut self.files_panel.ops);
        let workspaces = self.session_file_places();
        *self.files_panel = FilesPanelState {
            workspaces,
            machines,
            runtimes,
            connecting: std::mem::take(&mut self.files_panel.connecting),
            generation: self.files_panel.generation + 1,
            pick,
            clipboard,
            ops,
            ..FilesPanelState::default()
        };
        self.modal = Modal::Files;
        self.poll_files_machines();
        true
    }

    /// `/files [path]`: at `path`, else the session's first workspace.
    pub(in crate::ui) fn open_files_panel(&mut self, path: &str) {
        if !self.begin_files_panel(None) {
            return;
        }
        let first = self.files_panel.workspaces.first().cloned();
        match first {
            Some((place, workspace)) => {
                let path = path.trim();
                let target = if path.is_empty() {
                    workspace
                } else {
                    resolve_path(path, Some(&workspace))
                };
                self.files_panel.place = Some(place);
                self.list_files_at(target);
            }
            None => {
                // No workspace: the first machine that browses, once
                // `machine.list` answers.
                self.files_panel.path = match path.trim() {
                    "" => "~".to_owned(),
                    path => path.to_owned(),
                };
                self.files_panel.loading = true;
            }
        }
    }

    /// Opens the panel at file `path` that a call on `runtime` named: a
    /// relative path is under the session's workspace there.
    pub(in crate::ui) fn open_files_at(&mut self, runtime: &RuntimeId, path: &str) {
        if !self.begin_files_panel(None) {
            return;
        }
        let known = self
            .files_panel
            .workspaces
            .iter()
            .find(|(place, _)| place.runtime.as_ref() == Some(runtime))
            .cloned();
        let (place, workspace) = match known {
            Some((place, workspace)) => (place, Some(workspace)),
            None => {
                let machine = self.runtime_machines.as_ref().map_or_else(
                    || runtime.to_string(),
                    |machines| machines.machine_name(runtime),
                );
                let Ok(machine) = cookie_agent_protocol::MachineName::new(machine) else {
                    self.status = format!("{runtime} has no machine to browse.");
                    self.modal = Modal::None;
                    return;
                };
                (
                    FilesPlace {
                        machine,
                        runtime: Some(runtime.clone()),
                        unavailable: None,
                        session: self.selected,
                        connect: None,
                    },
                    None,
                )
            }
        };
        let path = resolve_path(path, workspace.as_deref());
        self.files_panel.place = Some(place);
        match split_path(&path) {
            Some((folder, name)) => {
                self.files_panel.reveal = Some(name);
                self.list_files_at(folder);
            }
            None => self.list_files_at(path),
        }
    }

    /// The folder picker of the *Attach* form's workspace field, on
    /// `runtime`, starting at the field's path, else the runtime's home.
    pub(in crate::ui) fn open_workspace_picker(&mut self, runtime: RuntimeId, field: &str) {
        let session = self.selected.filter(|_| self.new_session_draft.is_none());
        let machine = self.runtime_machines.as_ref().map_or_else(
            || runtime.to_string(),
            |machines| machines.machine_name(&runtime),
        );
        let Ok(machine) = cookie_agent_protocol::MachineName::new(machine)
            .or_else(|_| cookie_agent_protocol::MachineName::new(runtime.as_str()))
        else {
            return;
        };
        if !self.begin_files_panel(Some(FilesPick)) {
            return;
        }
        self.files_panel.place = Some(FilesPlace {
            machine,
            runtime: Some(runtime),
            unavailable: None,
            session,
            connect: None,
        });
        let start = match field.trim() {
            "" => "~".to_owned(),
            path => path.to_owned(),
        };
        self.list_files_at(start);
    }

    /// Fetches `machine.list` and `runtime.list` for the places.
    fn poll_files_machines(&mut self) {
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let (result, runtimes) = machines_and_runtimes(&client).await;
            let _ = updates.send(RpcUpdate::FilesMachines { result, runtimes });
        });
    }

    pub(in crate::ui) fn install_files_machines(
        &mut self,
        result: Result<MachinesListResult, String>,
        runtimes: Option<Vec<RuntimeListing>>,
    ) {
        self.files_panel.machines = Some(result);
        if let Some(runtimes) = runtimes {
            self.files_panel.runtimes = runtimes;
        }
        if self.modal != Modal::Files || self.files_panel.place.is_some() {
            return;
        }
        let first = match &self.files_panel.machines {
            Some(Ok(machines)) => places(machines, &self.files_panel.runtimes)
                .into_iter()
                .find(|place| place.unavailable.is_none()),
            _ => None,
        };
        match first {
            Some(place) => {
                self.files_panel.place = Some(place);
                let path = self.files_panel.path.clone();
                self.list_files_at(path);
            }
            None => {
                self.files_panel.loading = false;
                self.files_panel.listing = Some(Err(match &self.files_panel.machines {
                    Some(Err(error)) => error.clone(),
                    _ => "No machine can list its files now.".to_owned(),
                }));
            }
        }
    }

    /// Lists folder `path` of the place shown.
    fn list_files_at(&mut self, path: String) {
        if self.files_panel.connecting().is_some() {
            return;
        }
        let Some(place) = self.files_panel.place.clone() else {
            return;
        };
        self.files_panel.generation += 1;
        self.files_panel.path = path.clone();
        self.files_panel.loading = true;
        self.files_panel.preview = None;
        self.files_panel.preview_focus = false;
        self.files_panel.preview_scroll = 0;
        let generation = self.files_panel.generation;
        let picking = self.files_panel.pick.is_some();
        let params = FilesListParams {
            machine: place.runtime.is_none().then(|| place.machine.clone()),
            runtime: place.runtime.clone(),
            session: place.session,
            path,
            hidden: self.files_panel.hidden,
            filter: None,
            folders_only: picking,
            marks: picking,
        };
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let result = client
                .files_list(params)
                .await
                .map_err(|error| message_of(&error));
            let _ = updates.send(RpcUpdate::FilesListed { generation, result });
        });
    }

    pub(in crate::ui) fn install_files_listing(
        &mut self,
        generation: u64,
        result: Result<FilesListResult, String>,
    ) {
        if generation != self.files_panel.generation {
            return;
        }
        // A picker that starts at a path that is not there yet starts at
        // the nearest folder above it that is.
        if result.is_err()
            && self.files_panel.pick.is_some()
            && self.files_panel.listing.is_none()
            && let Some((parent, _)) = split_path(&self.files_panel.path)
        {
            self.list_files_at(parent);
            return;
        }
        self.files_panel.loading = false;
        self.files_panel.listing = Some(result);
        self.files_panel.scroll = 0;
        self.files_panel.selected = 0;
        if let Some(name) = self.files_panel.reveal.take()
            && let Some(index) = self
                .files_panel
                .rows()
                .iter()
                .position(|row| matches!(row, FilesRow::Entry(entry) if entry.name == name))
        {
            self.files_panel.selected = index;
        }
        self.preview_selected_file();
    }

    fn selected_files_row(&self) -> Option<FilesRow> {
        self.files_panel
            .rows()
            .into_iter()
            .nth(self.files_panel.selected)
    }

    /// The highlighted entry's path, or the folder shown.
    fn selected_files_path(&self) -> String {
        match self.selected_files_row() {
            Some(FilesRow::Entry(entry)) => join(self.files_panel.folder(), &entry.name),
            _ => self.files_panel.folder().to_owned(),
        }
    }

    /// Reads the highlighted file for the preview, unless it shows it.
    fn preview_selected_file(&mut self) {
        let Some(FilesRow::Entry(entry)) = self.selected_files_row() else {
            self.files_panel.preview = None;
            return;
        };
        if is_folder(&entry) || entry.kind == FileEntryKind::Other {
            self.files_panel.preview = None;
            return;
        }
        let path = join(self.files_panel.folder(), &entry.name);
        if self
            .files_panel
            .preview
            .as_ref()
            .is_some_and(|preview| preview.path == path)
        {
            return;
        }
        let Some(place) = self.files_panel.place.clone() else {
            return;
        };
        self.files_panel.preview_scroll = 0;
        self.files_panel.preview = Some(FilePreview {
            path: path.clone(),
            size: entry.size,
            modified: entry.modified.clone(),
            shown: Err("Reading…".into()),
        });
        let preview = Preview::of_name(&entry.name);
        if matches!(
            preview,
            Preview::Image | Preview::Video | Preview::Audio | Preview::Pdf | Preview::Other
        ) {
            self.files_panel.preview = Some(FilePreview {
                path,
                size: entry.size,
                modified: entry.modified,
                shown: Ok(FileShown::Info {
                    media_type: String::new(),
                }),
            });
            return;
        }
        let generation = self.files_panel.generation;
        let params = FilesReadParams {
            machine: place.runtime.is_none().then(|| place.machine.clone()),
            runtime: place.runtime.clone(),
            session: place.session,
            path: path.clone(),
            offset: 0,
            max_bytes: Some(TUI_TEXT_PREVIEW_BYTES),
            digest: false,
        };
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let result = client
                .files_read(params)
                .await
                .map_err(|error| message_of(&error));
            let _ = updates.send(RpcUpdate::FileRead {
                generation,
                path,
                result,
            });
        });
    }

    pub(in crate::ui) fn install_file_read(
        &mut self,
        generation: u64,
        path: String,
        result: Result<FilesReadResult, String>,
    ) {
        if generation != self.files_panel.generation
            || self
                .files_panel
                .preview
                .as_ref()
                .is_none_or(|preview| preview.path != path)
        {
            return;
        }
        let shown = result.and_then(|read| {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(read.data.as_bytes())
                .map_err(|error| error.to_string())?;
            let text = match Preview::of_media_type(&read.media_type) {
                Preview::Text | Preview::Markdown | Preview::Page | Preview::Unknown => {
                    text_of(&bytes)
                }
                _ => None,
            };
            Ok(match text {
                Some(text) => {
                    let extension = path
                        .rsplit_once('/')
                        .map_or(path.as_str(), |(_, name)| name)
                        .rsplit_once('.')
                        .map(|(_, extension)| extension.to_owned())
                        .unwrap_or_default();
                    FileShown::Text {
                        lines: self
                            .highlighter
                            .highlight_stable(&extension, &text, &self.theme),
                        cut: !read.eof,
                    }
                }
                None => FileShown::Info {
                    media_type: read.media_type,
                },
            })
        });
        if let Some(preview) = self.files_panel.preview.as_mut() {
            preview.shown = shown;
        }
    }

    /// Opens the highlighted row: a folder lists, a file's preview takes
    /// the arrows, and the picker's first row chooses the folder shown.
    fn open_files_row(&mut self) {
        match self.selected_files_row() {
            Some(FilesRow::UseThis) => {
                let folder = self.files_panel.folder().to_owned();
                self.choose_picked_folder(&folder);
            }
            Some(FilesRow::Entry(entry)) if is_folder(&entry) => {
                let path = join(self.files_panel.folder(), &entry.name);
                self.list_files_at(path);
            }
            Some(FilesRow::Entry(_)) if self.files_panel.preview.is_some() => {
                self.files_panel.preview_focus = true;
            }
            Some(FilesRow::Entry(_)) | None => {}
        }
    }

    fn files_parent(&mut self) {
        let parent = match &self.files_panel.listing {
            Some(Ok(listing)) => listing.parent.clone(),
            _ => split_path(&self.files_panel.path).map(|(parent, _)| parent),
        };
        if let Some(parent) = parent {
            let name = split_path(self.files_panel.folder()).map(|(_, name)| name);
            self.files_panel.reveal = name;
            self.list_files_at(parent);
        }
    }

    /// The picker chose `folder`: into the workspace field, in its `~/…`
    /// form, and back to the form.
    fn choose_picked_folder(&mut self, folder: &str) {
        let shown = display_path(folder, self.files_panel.home());
        self.files_panel.pick = None;
        self.modal = Modal::Runtimes;
        if let Some(form) = self.runtime_panel.form.as_mut() {
            form.workspace.set_buffer(shown);
        }
    }

    fn move_files_selection(&mut self, by: isize) {
        let count = self.files_panel.rows().len();
        if count == 0 {
            return;
        }
        let selected = self
            .files_panel
            .selected
            .saturating_add_signed(by)
            .min(count - 1);
        if selected != self.files_panel.selected {
            self.files_panel.selected = selected;
            self.preview_selected_file();
        }
    }

    /// The web page's address of the highlighted file, or the folder.
    fn files_page_link(&self) -> Option<String> {
        let page = self.page_url.as_deref()?;
        let page = page.split('#').next().unwrap_or(page);
        let place = self.files_panel.place.as_ref()?;
        let file = match self.selected_files_row() {
            Some(FilesRow::Entry(entry)) if !is_folder(&entry) => Some(entry.name),
            _ => None,
        };
        Some(format!(
            "{page}#{}",
            files_fragment(&place.key(), self.files_panel.folder(), file.as_deref())
        ))
    }

    fn open_files_in_web(&mut self) {
        let Some(link) = self.files_page_link() else {
            self.status = "The daemon names no web page ([server] page_url).".into();
            return;
        };
        self.status = match crate::ui::open_link::open(&link) {
            Ok(()) => "Opened it in the browser".to_owned(),
            Err(error) => format!("The browser did not open ({error}): {link}"),
        };
    }

    fn make_picked_folder(&mut self, name: &str) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        if name.contains('/') || name == "." || name == ".." {
            self.status = "A folder's name cannot hold `/` or be `.` or `..`.".into();
            return;
        }
        let Some(place) = self.files_panel.place.clone() else {
            return;
        };
        let path = join(self.files_panel.folder(), name);
        let params = FilesMkdirParams {
            machine: place.runtime.is_none().then(|| place.machine.clone()),
            runtime: place.runtime.clone(),
            session: place.session,
            path: path.clone(),
        };
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let result = client
                .files_mkdir(params)
                .await
                .map(|_| path)
                .map_err(|error| message_of(&error));
            let _ = updates.send(RpcUpdate::FolderMade { result });
        });
    }

    pub(in crate::ui) fn install_folder_made(&mut self, result: Result<String, String>) {
        match result {
            Ok(path) if self.modal == Modal::Files => self.list_files_at(path),
            Ok(_) => {}
            Err(error) => self.show_error(format!("No folder made: {error}")),
        }
    }

    pub(super) fn handle_files_key(&mut self, key: KeyEvent) {
        if let Some((prompt, mut input)) = self.files_panel.prompt.take() {
            match key.code {
                KeyCode::Esc => {
                    if prompt == FilesPrompt::Filter {
                        self.files_panel.filter.clear();
                        self.files_panel.selected = 0;
                    }
                }
                KeyCode::Enter => match prompt {
                    FilesPrompt::Filter => {}
                    FilesPrompt::Path => {
                        let path = input.as_str().trim().to_owned();
                        if !path.is_empty() {
                            self.list_files_at(path);
                        }
                    }
                    FilesPrompt::NewFolder => self.make_picked_folder(input.as_str()),
                    FilesPrompt::Rename | FilesPrompt::NewFile | FilesPrompt::Upload => {
                        self.submit_files_change_prompt(prompt, input.as_str());
                    }
                },
                _ => {
                    edit_plain_input(&mut input, key);
                    if prompt == FilesPrompt::Filter {
                        self.files_panel.filter = input.as_str().to_owned();
                        self.files_panel.selected = 0;
                        self.files_panel.scroll = 0;
                        self.preview_selected_file();
                    }
                    self.files_panel.prompt = Some((prompt, input));
                }
            }
            return;
        }
        if self.files_panel.choosing_place.is_none() && self.handle_files_change_key(key) {
            return;
        }
        if let Some(index) = self.files_panel.choosing_place {
            let choices = self.files_panel.place_choices();
            match key.code {
                KeyCode::Esc | KeyCode::Char('m') => self.files_panel.choosing_place = None,
                KeyCode::Up => self.files_panel.choosing_place = Some(index.saturating_sub(1)),
                KeyCode::Down if !choices.is_empty() => {
                    self.files_panel.choosing_place = Some((index + 1).min(choices.len() - 1));
                }
                KeyCode::Enter => self.choose_files_place(index),
                _ => {}
            }
            return;
        }
        if self.files_panel.preview_focus {
            match key.code {
                KeyCode::Esc | KeyCode::Left | KeyCode::Backspace | KeyCode::Enter => {
                    self.files_panel.preview_focus = false;
                }
                KeyCode::Up => {
                    self.files_panel.preview_scroll =
                        self.files_panel.preview_scroll.saturating_sub(1);
                }
                KeyCode::Down => self.files_panel.preview_scroll += 1,
                KeyCode::PageUp => {
                    self.files_panel.preview_scroll =
                        self.files_panel.preview_scroll.saturating_sub(20);
                }
                KeyCode::PageDown => self.files_panel.preview_scroll += 20,
                KeyCode::Home => self.files_panel.preview_scroll = 0,
                _ => self.handle_files_command(key),
            }
            return;
        }
        match key.code {
            KeyCode::Esc => {
                if self.files_panel.pick.take().is_some() {
                    self.modal = Modal::Runtimes;
                } else {
                    self.modal = Modal::None;
                }
            }
            KeyCode::Up => self.move_files_selection(-1),
            KeyCode::Down => self.move_files_selection(1),
            KeyCode::PageUp => self.move_files_selection(-20),
            KeyCode::PageDown => self.move_files_selection(20),
            KeyCode::Home => self.move_files_selection(isize::MIN / 2),
            KeyCode::End => self.move_files_selection(isize::MAX / 2),
            KeyCode::Enter | KeyCode::Right => self.open_files_row(),
            KeyCode::Backspace | KeyCode::Left => self.files_parent(),
            _ => self.handle_files_command(key),
        }
    }

    /// The letter keys, which the preview also takes.
    fn handle_files_command(&mut self, key: KeyEvent) {
        let picking = self.files_panel.pick.is_some();
        if key.code == KeyCode::Char('l') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.begin_files_prompt(FilesPrompt::Path);
            return;
        }
        match key.code {
            KeyCode::Char('/') => self.begin_files_prompt(FilesPrompt::Filter),
            KeyCode::Char('g') => self.begin_files_prompt(FilesPrompt::Path),
            KeyCode::Char('.') => {
                self.files_panel.hidden = !self.files_panel.hidden;
                let path = self.files_panel.folder().to_owned();
                self.list_files_at(path);
            }
            KeyCode::Char('r') => {
                let path = self.files_panel.folder().to_owned();
                self.files_panel.reveal = match self.selected_files_row() {
                    Some(FilesRow::Entry(entry)) => Some(entry.name),
                    _ => None,
                };
                self.list_files_at(path);
            }
            KeyCode::Char('m') if !picking => {
                let current = self
                    .files_panel
                    .place_choices()
                    .iter()
                    .position(|(place, _)| Some(place) == self.files_panel.place.as_ref());
                self.files_panel.choosing_place = Some(current.unwrap_or(0));
            }
            KeyCode::Char('y') => {
                let path = self.selected_files_path();
                self.copy_to_clipboard(path.clone());
                self.status = format!("Copied {path}");
            }
            KeyCode::Char('i') if !picking => {
                let path = display_path(&self.selected_files_path(), self.files_panel.home());
                self.input.insert_text(&path);
                self.modal = Modal::None;
                self.status = format!("Inserted {path}");
            }
            KeyCode::Char('o') if !picking => self.open_files_in_web(),
            KeyCode::Char('u') if picking => {
                if let Some(FilesRow::Entry(entry)) = self.selected_files_row()
                    && is_folder(&entry)
                {
                    let path = join(self.files_panel.folder(), &entry.name);
                    self.choose_picked_folder(&path);
                }
            }
            KeyCode::Char('n') if picking => self.begin_files_prompt(FilesPrompt::NewFolder),
            _ => {}
        }
    }

    fn begin_files_prompt(&mut self, prompt: FilesPrompt) {
        let mut input = InputState::default();
        match prompt {
            FilesPrompt::Filter => input.set_buffer(self.files_panel.filter.clone()),
            FilesPrompt::Path => input.set_buffer(display_path(
                self.files_panel.folder(),
                self.files_panel.home(),
            )),
            FilesPrompt::NewFolder
            | FilesPrompt::Rename
            | FilesPrompt::NewFile
            | FilesPrompt::Upload => {}
        }
        self.files_panel.prompt = Some((prompt, input));
    }

    /// Opens prompt `prompt` holding `initial`.
    pub(super) fn begin_files_prompt_with(&mut self, prompt: FilesPrompt, initial: String) {
        let mut input = InputState::default();
        input.set_buffer(initial);
        self.files_panel.prompt = Some((prompt, input));
    }

    /// The highlighted entry's name.
    pub(super) fn files_highlighted_name(&self) -> Option<String> {
        match self.selected_files_row() {
            Some(FilesRow::Entry(entry)) => Some(entry.name),
            _ => None,
        }
    }

    /// The highlighted entry's name, when it is a file.
    pub(super) fn files_highlighted_file(&self) -> Option<String> {
        match self.selected_files_row() {
            Some(FilesRow::Entry(entry)) if !is_folder(&entry) => Some(entry.name),
            _ => None,
        }
    }

    pub(super) fn files_panel_row_count(&self) -> usize {
        self.files_panel.rows().len()
    }

    /// Lists folder `path` again.
    pub(super) fn files_list_again(&mut self, path: String) {
        self.list_files_at(path);
    }

    fn choose_files_place(&mut self, index: usize) {
        let Some((place, workspace)) = self.files_panel.place_choices().into_iter().nth(index)
        else {
            return;
        };
        self.files_panel.choosing_place = None;
        if let Some(reason) = &place.unavailable
            && place.connect.is_none()
        {
            self.status = reason.clone();
            return;
        }
        let connect = place.connect.clone();
        self.files_panel.place = Some(place);
        self.files_panel.listing = None;
        match connect {
            Some(runtime) => self.connect_files_runtime(runtime),
            None => self.list_files_at(workspace.unwrap_or_else(|| "~".to_owned())),
        }
    }

    /// Connects template runtime `runtime` (`runtime.connect`), then
    /// browses the place that reaches it from its home.
    fn connect_files_runtime(&mut self, runtime: RuntimeId) {
        // Even returning to a pending connection supersedes the last listing.
        self.files_panel.generation += 1;
        self.files_panel.path = "~".to_owned();
        self.files_panel.loading = false;
        self.files_panel.preview = None;
        self.files_panel.preview_focus = false;
        if !self.files_panel.connecting.insert(runtime.clone()) {
            return;
        }
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let connected = client
                .connect_runtime(RuntimesConnectParams {
                    runtime: runtime.clone(),
                    session: None,
                })
                .await
                .map(drop)
                .map_err(|error| {
                    format!(
                        "runtime `{runtime}` did not connect: {}",
                        message_of(&error)
                    )
                });
            let (machines, runtimes) = machines_and_runtimes(&client).await;
            let _ = updates.send(RpcUpdate::FilesConnected {
                runtime,
                connected,
                machines,
                runtimes,
            });
        });
    }

    /// What connecting `runtime` came to, with the machines and runtimes
    /// afterwards.
    pub(in crate::ui) fn install_files_connected(
        &mut self,
        runtime: &RuntimeId,
        connected: Result<(), String>,
        machines: Result<MachinesListResult, String>,
        runtimes: Option<Vec<RuntimeListing>>,
    ) {
        let selected = self.files_panel.connecting() == Some(runtime);
        self.files_panel.connecting.remove(runtime);
        self.files_panel.machines = Some(machines);
        if let Some(runtimes) = runtimes {
            self.files_panel.runtimes = runtimes;
        }
        if !selected || self.modal != Modal::Files {
            return;
        }
        if let Err(error) = connected {
            self.files_panel.listing = Some(Err(error));
            return;
        }
        let reached = match &self.files_panel.machines {
            Some(Ok(machines)) => {
                let all = places(machines, &self.files_panel.runtimes);
                place_reaching(&all, machines, runtime).cloned()
            }
            _ => None,
        };
        match reached {
            Some(place) => {
                self.files_panel.place = Some(place);
                self.list_files_at("~".to_owned());
            }
            None => {
                self.files_panel.listing = Some(Err(format!(
                    "runtime `{runtime}` connected but cannot list files: update cookie there"
                )));
            }
        }
    }

    /// A click on row `index`: selects it, and a second click opens it.
    pub(in crate::ui) fn click_files_row(&mut self, index: usize) {
        let now = Instant::now();
        let again = self
            .files_panel
            .last_click
            .is_some_and(|(row, at)| row == index && now.duration_since(at) < DOUBLE_CLICK);
        self.files_panel.preview_focus = false;
        if index != self.files_panel.selected {
            self.files_panel.selected = index;
            self.preview_selected_file();
        }
        if again {
            self.files_panel.last_click = None;
            self.open_files_row();
        } else {
            self.files_panel.last_click = Some((index, now));
        }
    }

    pub(in crate::ui) fn click_files_place(&mut self, index: usize) {
        self.choose_files_place(index);
    }

    /// The wheel over the panel: the preview scrolls under it, the list
    /// moves elsewhere.
    pub(in crate::ui) fn scroll_files(&mut self, column: u16, row: u16, up: bool) {
        let over_preview = self
            .hit_map
            .files
            .preview
            .is_some_and(|rect| rect.contains(Position::new(column, row)));
        if over_preview {
            self.files_panel.preview_scroll = if up {
                self.files_panel.preview_scroll.saturating_sub(3)
            } else {
                self.files_panel.preview_scroll + 3
            };
        } else if let Some(index) = self.files_panel.choosing_place {
            let count = self.files_panel.place_choices().len();
            self.files_panel.choosing_place = Some(if up {
                index.saturating_sub(1)
            } else {
                (index + 1).min(count.saturating_sub(1))
            });
        } else {
            self.move_files_selection(if up { -3 } else { 3 });
        }
    }

    pub(super) fn render_files_panel(&mut self, frame: &mut ratatui::Frame) {
        self.hit_map.files = FilesHits::default();
        let frame_area = frame.area();
        if frame_area.width < 20 || frame_area.height < 8 {
            return;
        }
        let picking = self.files_panel.pick.is_some();
        let width = frame_area
            .width
            .saturating_sub(4)
            .min(if picking { 90 } else { 160 });
        let height = frame_area.height.saturating_sub(2);
        let area = Rect::new(
            frame_area.x + (frame_area.width - width) / 2,
            frame_area.y + (frame_area.height - height) / 2,
            width,
            height,
        );
        paint_panel(frame, area, &self.theme);
        let inner = Rect::new(
            area.x + 1,
            area.y + 1,
            area.width.saturating_sub(2),
            area.height.saturating_sub(2),
        );
        // Title: where, and the folder.
        let place_label = self
            .files_panel
            .place
            .as_ref()
            .map(FilesPlace::label)
            .unwrap_or_default();
        let folder = display_path(self.files_panel.folder(), self.files_panel.home());
        let title = if picking {
            format!("Choose a workspace folder · {place_label} · {folder}")
        } else {
            format!("Files · {place_label} · {folder}")
        };
        let hint = self.files_hint();
        frame.render_widget(
            Paragraph::new("").block(
                crate::ui::panel_block()
                    .border_style(self.theme.panel_border())
                    .title(crate::ui::panel_title(Span::styled(
                        truncate_with_ellipsis(&title, usize::from(inner.width)),
                        self.theme.heading(),
                    )))
                    .title_bottom(crate::ui::panel_title(
                        Line::from(Span::styled(
                            truncate_with_ellipsis(
                                &hint,
                                usize::from(inner.width).saturating_sub(4),
                            ),
                            self.theme.internal(),
                        ))
                        .right_aligned(),
                    )),
            ),
            area,
        );
        // The bottom row of the inside asks, while a prompt is up.
        // The last row says what is pending: a prompt, a question, the
        // clipboard, or an operation.
        let note = self.files_note();
        let (body, prompt_row) =
            if (self.files_panel.prompt.is_some() || note.is_some()) && inner.height > 2 {
                (
                    Rect::new(inner.x, inner.y, inner.width, inner.height - 1),
                    Some(Rect::new(inner.x, inner.bottom() - 1, inner.width, 1)),
                )
            } else {
                (inner, None)
            };
        if let (Some(row), None, Some((note, loud))) = (prompt_row, &self.files_panel.prompt, &note)
        {
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    truncate_with_ellipsis(note, usize::from(row.width)),
                    if *loud {
                        self.theme.heading()
                    } else {
                        self.theme.muted()
                    },
                ))),
                row,
            );
        }
        if let Some(index) = self.files_panel.choosing_place {
            self.render_files_places(frame, body, index);
        } else {
            let show_preview = !picking && body.width >= 60;
            let list_width = if show_preview {
                (body.width * 2 / 5).clamp(28, 60)
            } else {
                body.width
            };
            let list = Rect::new(body.x, body.y, list_width, body.height);
            if self.files_panel.preview_focus && !show_preview {
                self.render_files_preview(frame, body);
            } else {
                self.render_files_list(frame, list);
                if show_preview {
                    let preview = Rect::new(
                        body.x + list_width + 1,
                        body.y,
                        body.width.saturating_sub(list_width + 1),
                        body.height,
                    );
                    let rule = (0..body.height)
                        .map(|_| Line::from(Span::styled("│", self.theme.muted())))
                        .collect::<Vec<_>>();
                    frame.render_widget(
                        Paragraph::new(rule),
                        Rect::new(body.x + list_width, body.y, 1, body.height),
                    );
                    self.render_files_preview(frame, preview);
                }
            }
        }
        if let (Some(row), Some((prompt, input))) = (prompt_row, &self.files_panel.prompt) {
            let label = match prompt {
                FilesPrompt::Filter => "Filter: ",
                FilesPrompt::Path => "Go to: ",
                FilesPrompt::NewFolder => "New folder: ",
                FilesPrompt::Rename => "New name: ",
                FilesPrompt::NewFile => "New file: ",
                FilesPrompt::Upload => "Upload from this computer: ",
            };
            let text = input.as_str();
            let before = UnicodeWidthStr::width(&text[..input.cursor_byte().min(text.len())]);
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(label, self.theme.muted()),
                    Span::styled(text.to_owned(), self.theme.body()),
                ])),
                row,
            );
            let x =
                row.x + u16::try_from(UnicodeWidthStr::width(label) + before).unwrap_or(u16::MAX);
            if x < row.right() {
                frame.set_cursor_position(Position::new(x, row.y));
            }
        }
    }

    /// What the last row says when no prompt is up, and whether it asks.
    fn files_note(&self) -> Option<(String, bool)> {
        if let Some(large) = &self.files_panel.confirm_upload {
            return Some((large.question(), true));
        }
        if let Some(names) = &self.files_panel.confirm_delete {
            return Some((
                format!(
                    "Delete {}? It cannot be undone: y deletes, anything else keeps.",
                    if names.len() == 1 {
                        names[0].clone()
                    } else {
                        format!("{} items", names.len())
                    }
                ),
                true,
            ));
        }
        if let Some(conflict) = &self.files_panel.edit_conflict {
            return Some((
                format!(
                    "{} changed on disk: r reload · o overwrite · k keep my copy",
                    conflict.request.path
                ),
                true,
            ));
        }
        if let Some(op) = self.files_conflict()
            && let Some(conflict) = &op.conflict
        {
            return Some((
                format!(
                    "{} exists: r replace · k keep both · s skip (R K S for all)",
                    conflict.path
                ),
                true,
            ));
        }
        if let Some(op) = self.files_panel.ops.first() {
            let running = !matches!(
                op.state,
                cookie_agent_protocol::FilesOpState::Done
                    | cookie_agent_protocol::FilesOpState::Failed
                    | cookie_agent_protocol::FilesOpState::Cancelled
            );
            if running
                || op.ended_at.is_some_and(|ended| {
                    jiff::Timestamp::now().as_second() - ended.as_second() < 30
                })
            {
                return Some((super::files_manage_panel::op_line(op), false));
            }
        }
        self.files_panel.clipboard.as_ref().map(|clip| {
            (
                format!(
                    "{} {} from {} {}: p pastes here",
                    if clip.names.len() == 1 {
                        clip.names[0].clone()
                    } else {
                        format!("{} items", clip.names.len())
                    },
                    if clip.cut { "cut" } else { "copied" },
                    clip.place.label(),
                    clip.folder
                ),
                false,
            )
        })
    }

    fn files_hint(&self) -> String {
        if let Some((prompt, _)) = &self.files_panel.prompt {
            return match prompt {
                FilesPrompt::Filter => "Enter: keep · Esc: clear".into(),
                FilesPrompt::Path => "Enter: go · Esc: back".into(),
                FilesPrompt::NewFolder => "Enter: make it and open it · Esc: back".into(),
                FilesPrompt::Rename => "Enter: rename · Esc: back".into(),
                FilesPrompt::NewFile => "Enter: make it · Esc: back".into(),
                FilesPrompt::Upload => "a file or folder path · Enter: upload · Esc: back".into(),
            };
        }
        if self.files_panel.choosing_place.is_some() {
            return "↑↓ · Enter: browse it · Esc: back".into();
        }
        if self.files_panel.pick.is_some() {
            return "Enter open · u use it · n new folder · ⌫ up · / filter · . hidden · g path · Esc".into();
        }
        if self.files_panel.preview_focus {
            return "↑↓ scroll · Esc back to the list · y copy path · i insert · o open in web"
                .into();
        }
        "Enter open · ⌫ up · Space mark · e edit · R rename · n/N new · D delete · c/x/p · U upload · / filter · m place · y copy · o web · Esc".into()
    }

    fn render_files_places(&mut self, frame: &mut ratatui::Frame, area: Rect, selected: usize) {
        let choices = self.files_panel.place_choices();
        let width = usize::from(area.width);
        let mut lines = vec![Line::from(Span::styled(
            "Browse which place?",
            self.theme.muted(),
        ))];
        for (index, (place, workspace)) in choices.iter().enumerate() {
            let y = area.y + u16::try_from(lines.len()).unwrap_or(u16::MAX);
            if y >= area.bottom() {
                break;
            }
            self.hit_map
                .files
                .places
                .push((Rect::new(area.x, y, area.width, 1), index));
            let text = match (workspace, &place.unavailable) {
                (Some(workspace), _) => format!(
                    "{} {}  workspace {}",
                    if index == selected { "›" } else { " " },
                    place.label(),
                    display_path(
                        workspace,
                        place
                            .runtime
                            .as_ref()
                            .and_then(|runtime| self.runtime_homes.get(runtime))
                    )
                ),
                (None, Some(reason)) => format!(
                    "{} {}  {reason}{}",
                    if index == selected { "›" } else { " " },
                    place.label(),
                    if place.connect.is_some() {
                        ": Enter connects it"
                    } else {
                        ""
                    }
                ),
                (None, None) => format!(
                    "{} {}",
                    if index == selected { "›" } else { " " },
                    place.label()
                ),
            };
            let style = if index == selected {
                self.theme.selected()
            } else if !place.choosable() {
                self.theme.muted()
            } else {
                self.theme.body()
            };
            lines.push(Line::from(Span::styled(
                truncate_with_ellipsis(&text, width),
                style,
            )));
        }
        if choices.is_empty() {
            lines.push(Line::from(Span::styled(
                "No places yet: the machines are on their way.",
                self.theme.muted(),
            )));
        }
        frame.render_widget(Paragraph::new(lines), area);
    }

    fn render_files_list(&mut self, frame: &mut ratatui::Frame, area: Rect) {
        self.hit_map.files.list = Some(area);
        let width = usize::from(area.width);
        let rows = self.files_panel.rows();
        if !rows.is_empty() {
            self.files_panel.selected = self.files_panel.selected.min(rows.len() - 1);
        }
        // One row at the foot says what the listing left out.
        let height = usize::from(area.height).saturating_sub(1).max(1);
        let selected = self.files_panel.selected;
        if selected < self.files_panel.scroll {
            self.files_panel.scroll = selected;
        } else if selected >= self.files_panel.scroll + height {
            self.files_panel.scroll = selected + 1 - height;
        }
        let mut lines = Vec::new();
        match &self.files_panel.listing {
            Some(Err(error)) => lines.push(Line::from(Span::styled(
                truncate_with_ellipsis(error, width),
                self.theme.error(),
            ))),
            None => lines.push(Line::from(Span::styled(
                match self.files_panel.connecting() {
                    Some(runtime) => format!("Connecting runtime `{runtime}`…"),
                    None => "Listing…".to_owned(),
                },
                self.theme.muted(),
            ))),
            Some(Ok(_)) if rows.is_empty() => lines.push(Line::from(Span::styled(
                if self.files_panel.filter.is_empty() {
                    "Nothing here."
                } else {
                    "No name matches the filter."
                },
                self.theme.muted(),
            ))),
            Some(Ok(_)) => {}
        }
        let focus = !self.files_panel.preview_focus;
        for (index, row) in rows
            .iter()
            .enumerate()
            .skip(self.files_panel.scroll)
            .take(height)
        {
            let y = area.y + u16::try_from(lines.len()).unwrap_or(u16::MAX);
            self.hit_map
                .files
                .rows
                .push((Rect::new(area.x, y, area.width, 1), index));
            let marked = matches!(row, FilesRow::Entry(entry) if self.files_panel.marked.contains(&entry.name));
            let marker = match (index == selected, marked) {
                (true, true) => "›*",
                (true, false) => "› ",
                (false, true) => " *",
                (false, false) => "  ",
            };
            let (name, detail) = match row {
                FilesRow::UseThis => (". (use this folder)".to_owned(), String::new()),
                FilesRow::Entry(entry) => {
                    let name = match entry.kind {
                        _ if is_folder(entry) => format!("{}/", entry.name),
                        FileEntryKind::Link => format!("{}@", entry.name),
                        _ => entry.name.clone(),
                    };
                    let detail = if entry.marks.is_empty() {
                        entry.size.map(size_text).unwrap_or_default()
                    } else {
                        entry
                            .marks
                            .iter()
                            .map(|mark| match mark {
                                FileMark::Git => "git",
                                FileMark::Agents => "AGENTS.md",
                            })
                            .collect::<Vec<_>>()
                            .join(" ")
                    };
                    (name, detail)
                }
            };
            let detail_width = UnicodeWidthStr::width(detail.as_str());
            let name = truncate_with_ellipsis(
                &format!("{marker} {name}"),
                width.saturating_sub(detail_width + 1).max(4),
            );
            let gap = width
                .saturating_sub(UnicodeWidthStr::width(name.as_str()) + detail_width)
                .max(1);
            let style = if index == selected && focus {
                self.theme.selected()
            } else {
                match row {
                    FilesRow::UseThis => self.theme.heading(),
                    FilesRow::Entry(entry) if is_folder(entry) => self.theme.heading(),
                    FilesRow::Entry(_) => self.theme.body(),
                }
            };
            lines.push(Line::from(vec![
                Span::styled(name, style),
                Span::styled(" ".repeat(gap), style),
                Span::styled(detail, self.theme.muted()),
            ]));
        }
        if let Some(Ok(listing)) = &self.files_panel.listing {
            let shown = listing.entries.len();
            let note = if self.files_panel.pick.is_some() && listing.total > shown as u64 {
                Some(format!("and {} files", listing.total - shown as u64))
            } else if listing.truncated {
                Some(format!("the first {shown} of {}", listing.total))
            } else {
                None
            };
            if let Some(note) = note {
                lines.push(Line::from(Span::styled(
                    truncate_with_ellipsis(&format!("  {note}"), width),
                    self.theme.muted(),
                )));
            }
        }
        if self.files_panel.loading && self.files_panel.listing.is_some() {
            lines.push(Line::from(Span::styled("  Listing…", self.theme.muted())));
        }
        frame.render_widget(Paragraph::new(lines), area);
    }

    fn render_files_preview(&mut self, frame: &mut ratatui::Frame, area: Rect) {
        self.hit_map.files.preview = Some(area);
        let width = usize::from(area.width);
        let Some(preview) = self.files_panel.preview.clone() else {
            let text = match self.selected_files_row() {
                Some(FilesRow::Entry(entry)) if is_folder(&entry) => "A folder: Enter opens it.",
                Some(FilesRow::Entry(_)) => "Nothing to show of this entry.",
                _ => "",
            };
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(text, self.theme.muted()))),
                area,
            );
            return;
        };
        let name = preview
            .path
            .rsplit_once('/')
            .map_or(preview.path.as_str(), |(_, name)| name)
            .to_owned();
        let mut facts = Vec::new();
        if let Some(size) = preview.size {
            facts.push(size_text(size));
        }
        if let Some(modified) = preview.modified.as_deref() {
            facts.push(modified.replace('T', " ").trim_end_matches('Z').to_owned());
        }
        let mut lines = vec![Line::from(vec![
            Span::styled(
                truncate_with_ellipsis(&name, width),
                if self.files_panel.preview_focus {
                    self.theme.selected()
                } else {
                    self.theme.heading()
                },
            ),
            Span::styled(
                truncate_with_ellipsis(
                    &format!("  {}", facts.join(" · ")),
                    width.saturating_sub(UnicodeWidthStr::width(name.as_str())),
                ),
                self.theme.muted(),
            ),
        ])];
        let body_height = usize::from(area.height).saturating_sub(2);
        match &preview.shown {
            Err(error) => lines.push(Line::from(Span::styled(
                truncate_with_ellipsis(error, width),
                self.theme.muted(),
            ))),
            Ok(FileShown::Info { media_type }) => {
                let kind = if media_type.is_empty() {
                    format!("{:?}", Preview::of_name(&name)).to_lowercase()
                } else {
                    media_type.clone()
                };
                lines.push(Line::from(Span::styled(
                    format!("A {kind} file: the TUI does not show it."),
                    self.theme.muted(),
                )));
                lines.push(Line::from(Span::styled(
                    "o: open it in the web page · y: copy its path",
                    self.theme.muted(),
                )));
            }
            Ok(FileShown::Text { lines: text, cut }) => {
                let most = text.len().saturating_sub(body_height.saturating_sub(1));
                self.files_panel.preview_scroll = self.files_panel.preview_scroll.min(most);
                lines.extend(
                    text.iter()
                        .skip(self.files_panel.preview_scroll)
                        .take(body_height)
                        .cloned(),
                );
                if *cut && self.files_panel.preview_scroll + body_height >= text.len() {
                    lines.push(Line::from(Span::styled(
                        format!(
                            "… the first {} KiB; o opens all of it in the web page",
                            TUI_TEXT_PREVIEW_BYTES / 1024
                        ),
                        self.theme.muted(),
                    )));
                }
            }
        }
        frame.render_widget(Paragraph::new(lines), area);
    }
}

/// `bytes` as text, unless they look binary.
fn text_of(bytes: &[u8]) -> Option<String> {
    if bytes.contains(&0) {
        return None;
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => Some(text.replace('\t', "    ")),
        // A read may stop inside a character.
        Err(error) if error.error_len().is_none() => {
            Some(String::from_utf8_lossy(&bytes[..error.valid_up_to()]).replace('\t', "    "))
        }
        Err(_) => None,
    }
}

/// `machine.list` and `runtime.list`, the second `None` when it fails.
async fn machines_and_runtimes(
    client: &crate::Client,
) -> (
    Result<MachinesListResult, String>,
    Option<Vec<RuntimeListing>>,
) {
    let machines = client
        .list_machines()
        .await
        .map_err(|error| message_of(&error));
    let runtimes = client
        .list_runtimes()
        .await
        .ok()
        .map(|listing| listing.runtimes);
    (machines, runtimes)
}

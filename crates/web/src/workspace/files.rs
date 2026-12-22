//! The Files view's calls (`file.*`, client protocol 1.112.0,
//! `docs/site/specs/file-browsing.md` section 7.1): the place and folder
//! shown, its listing, the file previewed, and the folders opened lately.
//! The view is `crate::views::files`.

use std::collections::BTreeMap;

use cookie_agent_client_state::files::{FilesPlace, join, place_of, place_reaching, places};
use cookie_agent_protocol::{
    FileEntry, FilesListParams, FilesListResult, FilesMkdirParams, FilesReadParams,
    FilesReadResult, FilesSaveAssetParams, FilesUrl, FilesUrlItem, FilesUrlScope, FilesUrlsParams,
    MachineName, RuntimeId, RuntimesConnectParams, SessionId,
};
use leptos::{prelude::*, task::spawn_local};

use super::Workspace;
use crate::{browser, layout::View};

/// How the listing is ordered; folders come first in each.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FilesSort {
    #[default]
    Name,
    Size,
    Modified,
}

/// What a delete waits on: the entries it names, and those that failed
/// with why.
pub type Deleting = (Vec<FileEntry>, Vec<(String, String)>);

/// What a Files listing shows: the Files view's, or a session's Files tab's.
#[derive(Clone, Copy)]
pub struct FilesState {
    /// The place browsed, by [`FilesPlace::key`]; the view's choice.
    pub place: RwSignal<Option<String>>,
    /// A place set from outside: the session tab's, whatever the machines
    /// list.
    pub fixed: RwSignal<Option<FilesPlace>>,
    /// The folder shown, absolute; `None` until the first listing.
    pub path: RwSignal<Option<String>>,
    /// The folder's listing, or why it could not be read.
    pub listing: RwSignal<Option<Result<FilesListResult, String>>>,
    /// The file previewed, by name in the folder.
    pub selected: RwSignal<Option<String>>,
    pub filter: RwSignal<String>,
    pub hidden: RwSignal<bool>,
    pub sort: RwSignal<FilesSort>,
    /// The path bar is a text field.
    pub typing: RwSignal<bool>,
    /// A listing is on its way.
    pub loading: RwSignal<bool>,
    /// Connections in flight, keyed by the place that requested them.
    connections: RwSignal<BTreeMap<String, RuntimeId>>,
    /// The entry the keyboard is on, by name.
    pub cursor: RwSignal<Option<String>>,
    /// Counts listings, so only the latest lands.
    pub read: StoredValue<u64>,
    /// The entries checked, by name, in the order they were (client
    /// protocol 1.115.0).
    pub marked: RwSignal<Vec<String>>,
    /// Where a Shift-click's range starts.
    pub anchor: RwSignal<Option<String>>,
    /// A name being typed in the listing, and why the last one failed.
    pub naming: RwSignal<Option<(super::files_manage::Naming, Option<String>)>>,
    /// The context menu: the entry, and where the pointer was.
    pub menu: RwSignal<Option<(String, f64, f64)>>,
    /// The entries a delete waits on a confirm for, and those that failed.
    pub deleting: RwSignal<Option<Deleting>>,
    /// What a drag is over: `Some("")` for the folder shown, else a folder
    /// row's name.
    pub drop_target: RwSignal<Option<String>>,
    /// The file open in the editor.
    pub editing: RwSignal<Option<super::files_edit::FileEdit>>,
    /// The editor's text as it is now.
    pub edit_text: RwSignal<String>,
}

impl Default for FilesState {
    fn default() -> Self {
        Self {
            place: RwSignal::new(None),
            fixed: RwSignal::new(None),
            path: RwSignal::new(None),
            listing: RwSignal::new(None),
            selected: RwSignal::new(None),
            filter: RwSignal::new(String::new()),
            hidden: RwSignal::new(false),
            sort: RwSignal::new(FilesSort::Name),
            typing: RwSignal::new(false),
            loading: RwSignal::new(false),
            connections: RwSignal::new(BTreeMap::new()),
            cursor: RwSignal::new(None),
            read: StoredValue::new(0),
            marked: RwSignal::new(Vec::new()),
            anchor: RwSignal::new(None),
            naming: RwSignal::new(None),
            menu: RwSignal::new(None),
            deleting: RwSignal::new(None),
            drop_target: RwSignal::new(None),
            editing: RwSignal::new(None),
            edit_text: RwSignal::new(String::new()),
        }
    }
}

impl FilesState {
    /// Only a connection for the selected place holds up its listing.
    pub fn connecting(self) -> Option<RuntimeId> {
        let place = self.place.get()?;
        self.connections
            .with(|pending| pending.get(&place).cloned())
    }
}

/// The browser's key of the folders opened lately on a place.
fn recent_key(place: &str) -> String {
    format!("cookie.files.recent:{place}")
}

/// How many folders the browser keeps per place.
const RECENT_KEPT: usize = 6;

/// The `machine`, `runtime`, and `session` a place's requests name.
pub fn names(place: &FilesPlace) -> (Option<MachineName>, Option<RuntimeId>, Option<SessionId>) {
    match &place.runtime {
        Some(runtime) => (None, Some(runtime.clone()), place.session),
        None => (Some(place.machine.clone()), None, None),
    }
}

impl Workspace {
    /// The places to browse, from `machine.list` and `runtime.list`.
    pub fn files_places(self) -> Vec<FilesPlace> {
        self.runtimes.with(|runtimes| {
            let runtimes = runtimes
                .as_ref()
                .map_or(&[][..], |listing| listing.runtimes.as_slice());
            self.machines.with(|machines| {
                machines
                    .as_ref()
                    .and_then(|machines| machines.as_ref().ok())
                    .map(|machines| places(machines, runtimes))
                    .unwrap_or_default()
            })
        })
    }

    /// The Files view's place.
    pub fn files_place(self) -> Option<FilesPlace> {
        self.files_place_of(self.files)
    }

    /// The place `state` browses: its fixed one, else the one chosen, else
    /// the first that can be browsed.
    pub fn files_place_of(self, state: FilesState) -> Option<FilesPlace> {
        if let Some(fixed) = state.fixed.get() {
            return Some(fixed);
        }
        let all = self.files_places();
        let chosen = state.place.get();
        chosen
            .and_then(|key| place_of(&all, &key).cloned())
            .or_else(|| all.into_iter().find(|place| place.unavailable.is_none()))
    }

    /// Opening the view: the machines, then the place's folder.
    pub(super) fn open_files_view(self) {
        self.poll_runtimes();
        if self.files.listing.with_untracked(Option::is_none) {
            self.list_files();
        }
    }

    /// Opens the Files view on `place` (a [`FilesPlace::key`]) at `path`
    /// (its home when `None`), with `file` previewed.
    pub fn open_files(self, place: Option<String>, path: Option<String>, file: Option<String>) {
        if self.view.get_untracked() != View::Files {
            self.open_view(View::Files, None);
        }
        if place.is_some() {
            self.files.place.set(place);
        }
        self.files.path.set(path);
        self.files.filter.set(String::new());
        self.files.selected.set(file);
        self.list_files();
    }

    /// Browses `place` from its home, connecting its runtime first when
    /// it is down.
    pub fn files_switch(self, place: String) {
        let connect =
            place_of(&self.files_places(), &place).and_then(|place| place.connect.clone());
        self.files.place.set(Some(place.clone()));
        self.files.listing.set(None);
        self.files.path.set(None);
        self.files.selected.set(None);
        self.files.filter.set(String::new());
        match connect {
            Some(runtime) => self.files_connect(place, runtime),
            None => self.list_files(),
        }
    }

    /// Opens the Files view on `place` from its home, connecting its
    /// runtime first when it is down: a machine card's *Browse*.
    pub fn browse_place(self, place: String) {
        if self.view.get_untracked() != View::Files {
            self.open_view(View::Files, None);
        }
        self.files_switch(place);
    }

    /// Connects template runtime `runtime` (`runtime.connect`), then
    /// browses the place that reaches it.
    fn files_connect(self, place: String, runtime: RuntimeId) {
        let Some(client) = self.client() else {
            return;
        };
        let state = self.files;
        // Even returning to a pending connection supersedes the last listing.
        state.read.update_value(|read| *read += 1);
        state.loading.set(false);
        if state.connecting().is_some() {
            return;
        }
        state.connections.update(|pending| {
            pending.insert(place.clone(), runtime.clone());
        });
        spawn_local(async move {
            let finish = || {
                state.connections.update(|pending| {
                    pending.remove(&place);
                });
                state
                    .place
                    .with_untracked(|chosen| chosen.as_ref() == Some(&place))
            };
            let connected = client
                .connect_runtime(RuntimesConnectParams {
                    runtime: runtime.clone(),
                    session: None,
                })
                .await;
            if let Err(error) = connected {
                if !finish() {
                    return;
                }
                state.listing.set(Some(Err(format!(
                    "runtime `{runtime}` did not connect: {}",
                    crate::errors::describe(&error)
                ))));
                return;
            }
            // The places as they are now, before the next poll.
            let runtimes = client.list_runtimes().await;
            let machines = client
                .list_machines()
                .await
                .map_err(|error| crate::errors::describe_full(&error));
            if !finish() {
                return;
            }
            if let Ok(listing) = runtimes {
                super::manage::set_changed(self.runtimes, Some(listing));
            }
            let reached = machines.as_ref().ok().and_then(|machines| {
                let all = self.files_places_with(machines);
                place_reaching(&all, machines, &runtime).map(FilesPlace::key)
            });
            super::manage::set_changed(self.machines, Some(machines));
            match reached {
                Some(key) => {
                    state.place.set(Some(key));
                    self.list_files_in(state);
                }
                None => state.listing.set(Some(Err(format!(
                    "runtime `{runtime}` connected but cannot list files: update cookie there"
                )))),
            }
        });
    }

    /// [`Self::files_places`] with `machines` in place of the ones shown.
    fn files_places_with(
        self,
        machines: &cookie_agent_protocol::MachinesListResult,
    ) -> Vec<FilesPlace> {
        self.runtimes.with_untracked(|runtimes| {
            places(
                machines,
                runtimes
                    .as_ref()
                    .map_or(&[][..], |listing| listing.runtimes.as_slice()),
            )
        })
    }

    /// Opens folder `path` of the Files view's place.
    pub fn files_cd(self, path: String) {
        self.files_cd_in(self.files, path);
    }

    /// Opens folder `path` of `state`'s place.
    pub fn files_cd_in(self, state: FilesState, path: String) {
        if !Self::files_leave(state) {
            return;
        }
        state.path.set(Some(path));
        state.selected.set(None);
        state.marked.set(Vec::new());
        state.anchor.set(None);
        state.naming.set(None);
        state.cursor.set(None);
        state.filter.set(String::new());
        state.typing.set(false);
        self.list_files_in(state);
    }

    /// Reads the Files view's folder.
    pub fn list_files(self) {
        self.list_files_in(self.files);
    }

    /// Reads `state`'s folder; before the machines are read, the view lists
    /// once they are.
    pub fn list_files_in(self, state: FilesState) {
        let Some(client) = self.client() else {
            return;
        };
        let Some(place) = self.files_place_of(state) else {
            return;
        };
        // A link to a place still connecting (or unavailable) must also
        // supersede a listing on its way from the previous place.
        let read = state.read.with_value(|read| read + 1);
        state.read.set_value(read);
        if state.connecting().is_some() {
            state.loading.set(false);
            return;
        }
        if let Some(reason) = &place.unavailable {
            let reason = match &place.connect {
                Some(runtime) => {
                    format!("{reason}: choose it above to connect runtime `{runtime}`.")
                }
                None => reason.clone(),
            };
            state.loading.set(false);
            state.listing.set(Some(Err(reason)));
            return;
        }
        let (machine, runtime, session) = names(&place);
        let path = state.path.get_untracked().unwrap_or_else(|| "~".to_owned());
        let filter = state.filter.get_untracked();
        let hidden = state.hidden.get_untracked();
        state.loading.set(true);
        let key = place.key();
        let fixed = state.fixed.with_untracked(Option::is_some);
        spawn_local(async move {
            let result = client
                .files_list(FilesListParams {
                    machine,
                    runtime,
                    session,
                    path,
                    hidden,
                    filter: Some(filter).filter(|filter| !filter.is_empty()),
                    folders_only: false,
                    marks: false,
                })
                .await
                .map_err(|error| crate::errors::describe_full(&error));
            if state.read.get_value() != read {
                return;
            }
            state.loading.set(false);
            if let Ok(listing) = &result {
                state.path.set(Some(listing.path.clone()));
                if !fixed {
                    remember_recent(&key, &listing.path);
                    if state.place.get_untracked().is_none() {
                        state.place.set(Some(key.clone()));
                    }
                    // The address says what the view shows, so a reload or
                    // Back returns to it.
                    let mut fragment = url::form_urlencoded::Serializer::new(String::new());
                    fragment.append_pair("files", &key);
                    fragment.append_pair("path", &listing.path);
                    browser::replace_fragment(&format!("#{}", fragment.finish()));
                }
            }
            state.listing.set(Some(result));
        });
    }

    /// Previews file `name` of the Files view's folder.
    pub fn files_select(self, name: Option<String>) {
        self.files.selected.set(name);
    }

    /// The places of the open session: each runtime it attaches at a
    /// workspace, reached through the session, with that workspace.
    pub fn session_file_places(self) -> Vec<(FilesPlace, String)> {
        let Some(session_id) = self.selected.get() else {
            return Vec::new();
        };
        let root = self.tree_root.get().unwrap_or(session_id);
        let machines = self.runtime_machines.get();
        let listed = self.lists_attachments.get();
        self.sessions.with(|sessions| {
            sessions
                .iter()
                .find(|session| session.session_id == root)
                .map(|session| crate::places::places(session, listed))
                .unwrap_or_default()
                .into_iter()
                .filter_map(|place| {
                    let runtime = RuntimeId::new(place.runtime_id?).ok()?;
                    let machine = machines.as_ref().map_or_else(
                        || runtime.to_string(),
                        |machines| machines.machine_name(&runtime),
                    );
                    let machine = MachineName::new(&machine)
                        .or_else(|_| MachineName::new(runtime.as_str()))
                        .ok()?;
                    Some((
                        FilesPlace {
                            machine,
                            runtime: Some(runtime),
                            unavailable: None,
                            session: Some(session_id),
                            connect: None,
                        },
                        place.workspace,
                    ))
                })
                .collect()
        })
    }

    /// Opens the session's Files tab at its first workspace.
    pub fn open_session_files_tab(self) {
        let places = self.session_file_places();
        match places.into_iter().next() {
            Some((place, workspace)) => self.open_session_files(place, workspace, None),
            None => {
                self.session_files.fixed.set(None);
                self.session_files.listing.set(Some(Err(
                    "This session works in no workspace: attach a runtime to browse its files"
                        .to_owned(),
                )));
                self.panel.set(Some(super::Panel::Files));
            }
        }
    }

    /// Opens the session's Files tab at file `path` of runtime `runtime`, as
    /// a call named it: a relative path is under the session's workspace on
    /// that runtime.
    pub fn open_file_link(self, runtime: &str, path: &str) {
        let Ok(runtime) = RuntimeId::new(runtime) else {
            return;
        };
        let places = self.session_file_places();
        let found = places
            .into_iter()
            .find(|(place, _)| place.runtime.as_ref() == Some(&runtime));
        let (place, workspace) = match found {
            Some((place, workspace)) => (place, Some(workspace)),
            None => {
                let machine = self.runtime_machines.get_untracked().map_or_else(
                    || runtime.to_string(),
                    |machines| machines.machine_name(&runtime),
                );
                let Ok(machine) =
                    MachineName::new(&machine).or_else(|_| MachineName::new(runtime.as_str()))
                else {
                    return;
                };
                (
                    FilesPlace {
                        machine,
                        runtime: Some(runtime),
                        unavailable: None,
                        session: self.selected.get_untracked(),
                        connect: None,
                    },
                    None,
                )
            }
        };
        let absolute = path.starts_with(['/', '~', '\\']) || path.as_bytes().get(1) == Some(&b':');
        let full = match workspace {
            Some(workspace) if !absolute => join(&workspace, path.trim_start_matches("./")),
            _ => path.to_owned(),
        };
        let (folder, name) = match full.rsplit_once('/') {
            Some(("", name)) => ("/".to_owned(), name.to_owned()),
            Some((folder, name)) => (folder.to_owned(), name.to_owned()),
            None => (full.clone(), String::new()),
        };
        self.open_session_files(place, folder, Some(name).filter(|name| !name.is_empty()));
    }

    /// Opens the session's Files tab at file `path` of `machine` (the
    /// session's first when `None`), as an `<attach>` tag named it.
    pub fn open_file_on_machine(self, machine: Option<String>, path: &str) {
        let places = self.session_file_places();
        let found = match &machine {
            Some(machine) => places
                .into_iter()
                .find(|(place, _)| place.machine.as_str() == machine),
            None => places.into_iter().next(),
        };
        match found {
            Some((place, _)) => {
                let runtime = place
                    .runtime
                    .map(|runtime| runtime.to_string())
                    .unwrap_or_default();
                self.open_file_link(&runtime, path);
            }
            // A machine the session does not work on: the Files view.
            None => {
                let (folder, name) = match path.rsplit_once('/') {
                    Some(("", name)) => ("/".to_owned(), Some(name.to_owned())),
                    Some((folder, name)) => (folder.to_owned(), Some(name.to_owned())),
                    None => (path.to_owned(), None),
                };
                self.open_files(machine, Some(folder), name);
            }
        }
    }

    /// Puts file `path` of `place` in the composer, naming its machine when
    /// it is not the session's, and shows the chat.
    pub fn mention_file(self, place: &FilesPlace, path: &str) {
        let own = self
            .session_file_places()
            .into_iter()
            .next()
            .map(|(own, _)| own.machine);
        let text = if own.as_ref() == Some(&place.machine) {
            path.to_owned()
        } else {
            format!("{path} on {}", place.machine)
        };
        self.composer.update(|composer| {
            if !composer.is_empty() && !composer.ends_with([' ', '\n']) {
                composer.push(' ');
            }
            composer.push_str(&text);
        });
        if self.view.get_untracked() != View::Chat {
            self.open_view(View::Chat, None);
        }
        self.status.set(format!("Mentioned {path} in the composer"));
    }

    /// Opens the session's Files tab on `place` at `path`, with `file`
    /// previewed.
    pub fn open_session_files(self, place: FilesPlace, path: String, file: Option<String>) {
        let state = self.session_files;
        state.fixed.set(Some(place));
        state.path.set(Some(path));
        state.filter.set(String::new());
        state.selected.set(file);
        self.panel.set(Some(super::Panel::Files));
        self.list_files_in(state);
    }

    /// Where `paths` of `place` are served over HTTP, with the daemon's
    /// address; `None` for each the daemon cannot serve, or all of them when
    /// HTTP is not reachable.
    pub async fn files_urls(
        self,
        place: &FilesPlace,
        items: Vec<(String, FilesUrlScope)>,
    ) -> Vec<Option<FilesUrl>> {
        let count = items.len();
        let base = self.share_page_base.get_untracked();
        let Some(client) = self.client().filter(|_| !base.is_empty()) else {
            return vec![None; count];
        };
        let (machine, runtime, session) = names(place);
        let answer = client
            .files_urls(FilesUrlsParams {
                machine,
                runtime,
                session,
                items: items
                    .into_iter()
                    .map(|(path, scope)| FilesUrlItem { path, scope })
                    .collect(),
            })
            .await;
        match answer {
            Ok(answer) => answer
                .urls
                .into_iter()
                .map(|url| {
                    url.map(|url| FilesUrl {
                        path: format!("{base}{}", url.path),
                        base: url.base.map(|folder| format!("{base}{folder}")),
                        expires_at: url.expires_at,
                    })
                })
                .collect(),
            Err(_) => vec![None; count],
        }
    }

    /// Up to `max_bytes` of file `path` of `place` from `offset`.
    pub async fn files_read_bytes(
        self,
        place: &FilesPlace,
        path: String,
        offset: u64,
        max_bytes: u64,
    ) -> Result<FilesReadResult, String> {
        let client = self.client().ok_or_else(|| "not connected".to_owned())?;
        let (machine, runtime, session) = names(place);
        client
            .files_read(FilesReadParams {
                machine,
                runtime,
                session,
                path,
                offset,
                max_bytes: Some(max_bytes),
                digest: false,
            })
            .await
            .map_err(|error| crate::errors::describe_full(&error))
    }

    /// Lists folder `path` of `place`, keeping the names that hold
    /// `filter`.
    pub async fn files_listed(
        self,
        place: &FilesPlace,
        path: String,
        filter: Option<String>,
    ) -> Result<FilesListResult, String> {
        let client = self.client().ok_or_else(|| "not connected".to_owned())?;
        let (machine, runtime, session) = names(place);
        client
            .files_list(FilesListParams {
                machine,
                runtime,
                session,
                path,
                hidden: true,
                filter,
                folders_only: false,
                marks: false,
            })
            .await
            .map_err(|error| crate::errors::describe_full(&error))
    }

    /// Lists folder `path` of `place`, folders only and marked, for the
    /// workspace picker.
    pub async fn files_folders(
        self,
        place: &FilesPlace,
        path: String,
        hidden: bool,
    ) -> Result<FilesListResult, String> {
        let client = self.client().ok_or_else(|| "not connected".to_owned())?;
        let (machine, runtime, session) = names(place);
        client
            .files_list(FilesListParams {
                machine,
                runtime,
                session,
                path,
                hidden,
                filter: None,
                folders_only: true,
                marks: true,
            })
            .await
            .map_err(|error| crate::errors::describe_full(&error))
    }

    /// Makes folder `path` of `place`, for the workspace picker's New
    /// folder; the answer is the folder's path.
    pub async fn files_mkdir(self, place: &FilesPlace, path: String) -> Result<String, String> {
        let client = self.client().ok_or_else(|| "not connected".to_owned())?;
        let (machine, runtime, session) = names(place);
        client
            .files_mkdir(FilesMkdirParams {
                machine,
                runtime,
                session,
                path,
            })
            .await
            .map(|made| made.path)
            .map_err(|error| crate::errors::describe_full(&error))
    }
}

impl Workspace {
    /// Saves the file or folder `path` of `place` as an asset of the open
    /// session's tree; the answer is its title.
    pub async fn files_save_asset(
        self,
        place: &FilesPlace,
        path: String,
    ) -> Result<String, String> {
        let client = self.client().ok_or_else(|| "not connected".to_owned())?;
        let session = place
            .session
            .or_else(|| self.selected.get_untracked())
            .ok_or_else(|| "open a session to save into its assets".to_owned())?;
        let (machine, runtime, _) = names(place);
        client
            .files_save_asset(FilesSaveAssetParams {
                machine,
                runtime,
                session,
                path,
                scope: cookie_agent_protocol::AssetScope::default(),
                title: None,
            })
            .await
            .map(|saved| saved.asset.title)
            .map_err(|error| crate::errors::describe_full(&error))
    }
}

/// The folders opened lately on `place`, newest first.
pub fn recent_folders(place: &str) -> Vec<String> {
    browser::load(&recent_key(place))
        .and_then(|stored| serde_json::from_str::<Vec<String>>(&stored).ok())
        .unwrap_or_default()
}

fn remember_recent(place: &str, path: &str) {
    let mut recent = recent_folders(place);
    recent.retain(|kept| kept != path);
    recent.insert(0, path.to_owned());
    recent.truncate(RECENT_KEPT);
    if let Ok(stored) = serde_json::to_string(&recent) {
        browser::store(&recent_key(place), &stored);
    }
}

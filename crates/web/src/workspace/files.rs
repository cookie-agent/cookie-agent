//! The Files view's calls (`files.*`, client protocol 1.112.0,
//! `docs/site/specs/file-browsing.md` section 7.1): the place and folder
//! shown, its listing, the file previewed, and the folders opened lately.
//! The view is `crate::views::files`.

use cookie_agent_client_state::files::{FilesPlace, place_of, places};
use cookie_agent_protocol::{
    FilesListParams, FilesListResult, FilesMkdirParams, FilesReadParams, FilesReadResult, FilesUrl,
    FilesUrlItem, FilesUrlScope, FilesUrlsParams, MachineName, RuntimeId,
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

/// What the Files view shows.
#[derive(Clone, Copy)]
pub struct FilesState {
    /// The place browsed, by [`FilesPlace::key`].
    pub place: RwSignal<Option<String>>,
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
    /// Counts listings, so only the latest lands.
    pub read: StoredValue<u64>,
}

impl Default for FilesState {
    fn default() -> Self {
        Self {
            place: RwSignal::new(None),
            path: RwSignal::new(None),
            listing: RwSignal::new(None),
            selected: RwSignal::new(None),
            filter: RwSignal::new(String::new()),
            hidden: RwSignal::new(false),
            sort: RwSignal::new(FilesSort::Name),
            typing: RwSignal::new(false),
            loading: RwSignal::new(false),
            read: StoredValue::new(0),
        }
    }
}

/// The browser's key of the folders opened lately on a place.
fn recent_key(place: &str) -> String {
    format!("cookie.files.recent:{place}")
}

/// How many folders the browser keeps per place.
const RECENT_KEPT: usize = 6;

/// The `machine`/`runtime` a place's requests name.
pub fn names(place: &FilesPlace) -> (Option<MachineName>, Option<RuntimeId>) {
    match &place.runtime {
        Some(runtime) => (None, Some(runtime.clone())),
        None => (Some(place.machine.clone()), None),
    }
}

impl Workspace {
    /// The places to browse, from `machines.list`.
    pub fn files_places(self) -> Vec<FilesPlace> {
        self.machines.with(|machines| {
            machines
                .as_ref()
                .and_then(|machines| machines.as_ref().ok())
                .map(places)
                .unwrap_or_default()
        })
    }

    /// The place browsed: the one chosen, else the first that can be
    /// browsed.
    pub fn files_place(self) -> Option<FilesPlace> {
        let all = self.files_places();
        let chosen = self.files.place.get();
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

    /// Browses `place` from its home.
    pub fn files_switch(self, place: String) {
        self.files.place.set(Some(place));
        self.files.path.set(None);
        self.files.selected.set(None);
        self.files.filter.set(String::new());
        self.list_files();
    }

    /// Opens folder `path` of the place browsed.
    pub fn files_cd(self, path: String) {
        self.files.path.set(Some(path));
        self.files.selected.set(None);
        self.files.filter.set(String::new());
        self.files.typing.set(false);
        self.list_files();
    }

    /// Reads the folder shown, waiting for the machines when they are not
    /// listed yet.
    pub fn list_files(self) {
        let Some(client) = self.client() else {
            return;
        };
        // Before the machines are read, the view lists once they are.
        let Some(place) = self.files_place() else {
            return;
        };
        if let Some(reason) = &place.unavailable {
            self.files.listing.set(Some(Err(reason.clone())));
            return;
        }
        let (machine, runtime) = names(&place);
        let path = self
            .files
            .path
            .get_untracked()
            .unwrap_or_else(|| "~".to_owned());
        let filter = self.files.filter.get_untracked();
        let hidden = self.files.hidden.get_untracked();
        let read = self.files.read.with_value(|read| read + 1);
        self.files.read.set_value(read);
        self.files.loading.set(true);
        let key = place.key();
        spawn_local(async move {
            let result = client
                .files_list(FilesListParams {
                    machine,
                    runtime,
                    path,
                    hidden,
                    filter: Some(filter).filter(|filter| !filter.is_empty()),
                    folders_only: false,
                    marks: false,
                })
                .await
                .map_err(|error| crate::errors::describe_full(&error));
            if self.files.read.get_value() != read {
                return;
            }
            self.files.loading.set(false);
            if let Ok(listing) = &result {
                self.files.path.set(Some(listing.path.clone()));
                remember_recent(&key, &listing.path);
                if self.files.place.get_untracked().is_none() {
                    self.files.place.set(Some(key));
                }
            }
            self.files.listing.set(Some(result));
        });
    }

    /// Previews file `name` of the folder shown.
    pub fn files_select(self, name: Option<String>) {
        self.files.selected.set(name);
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
        let (machine, runtime) = names(place);
        let answer = client
            .files_urls(FilesUrlsParams {
                machine,
                runtime,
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
        let (machine, runtime) = names(place);
        client
            .files_read(FilesReadParams {
                machine,
                runtime,
                path,
                offset,
                max_bytes: Some(max_bytes),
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
        let (machine, runtime) = names(place);
        client
            .files_list(FilesListParams {
                machine,
                runtime,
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
        let (machine, runtime) = names(place);
        client
            .files_mkdir(FilesMkdirParams {
                machine,
                runtime,
                path,
            })
            .await
            .map(|made| made.path)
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

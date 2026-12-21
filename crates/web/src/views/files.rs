//! The Files view (client protocol 1.112.0,
//! `docs/site/specs/file-browsing.md` section 7.1): the places to browse as
//! chips, a folder's listing with its path bar, and the file chosen in the
//! viewers assets use, read live from its machine.

use cookie_agent_client_state::{
    files::{FilesPlace, Preview, TEXT_PREVIEW_BYTES, breadcrumbs, join},
    format::relative_time,
    paths::display_path,
};
use cookie_agent_protocol::{FileEntry, FileEntryKind, FileKind, FilesUrlScope, human_bytes};
use leptos::{html, prelude::*, task::spawn_local};
use wasm_bindgen::JsCast as _;

use super::{ERROR, ICON_BUTTON, NOTE, files_edit, files_manage, loading};
use crate::{
    icons::Glyph,
    render::escape,
    workspace::{FilesSort, FilesState, Workspace, files_manage::Naming, recent_folders},
};

/// A place's chip.
const PLACE_CHIP: &str = "inline-flex h-8 shrink-0 items-center gap-1.5 rounded-full bg-sunken px-3 text-[0.8125rem] text-fg-2 transition-colors hover:bg-press aria-pressed:bg-accent-soft aria-pressed:font-semibold aria-pressed:text-accent disabled:cursor-not-allowed disabled:opacity-45";
/// A row of the places column.
const PLACE_ROW: &str = "flex min-h-9 w-full items-center gap-2 truncate rounded-md px-2 text-left text-[0.8125rem] text-fg-2 hover:bg-hover aria-current:bg-sel aria-current:text-fg";
/// A row of the listing.
const ENTRY: &str = "grid min-h-9 w-full grid-cols-[1fr_auto] items-center gap-3 rounded-md px-2 text-left text-[0.8125rem] hover:bg-hover aria-selected:bg-sel lg:grid-cols-[1fr_6rem_8rem]";
/// The largest text the preview highlights; more shows plain.
const HIGHLIGHT_BYTES: usize = 256 * 1024;
/// The most a preview reads over the WebSocket when HTTP does not work.
const FALLBACK_BYTES: u64 = 25 * 1024 * 1024;

/// The view.
pub fn files_page(workspace: Workspace) -> impl IntoView {
    // The first listing waits for the machines.
    Effect::new(move |_| {
        if workspace.machines.with(Option::is_some)
            && workspace.files.listing.with_untracked(Option::is_none)
        {
            workspace.list_files();
        }
    });
    let previewing = move || workspace.files.selected.with(Option::is_some);
    view! {
        <div
            class="flex min-h-0 flex-1 flex-col outline-none"
            tabindex="-1"
            data-files
            on:keydown=move |event| listing_keys(workspace, workspace.files, &event)
        >
            {move || place_chips(workspace)}
            <div class="flex min-h-0 flex-1">
                <nav
                    class="hidden w-48 shrink-0 flex-col gap-0.5 overflow-y-auto border-r border-line p-2 lg:flex"
                    aria-label="Places"
                >
                    {move || places_column(workspace)}
                </nav>
                <section
                    class="flex min-w-0 flex-1 flex-col"
                    class:hidden=move || previewing() && workspace.narrow.get()
                    aria-label="Folder"
                >
                    {move || path_bar(workspace, workspace.files)}
                    {files_manage::selection_bar(workspace, workspace.files)}
                    {listing_area(workspace, workspace.files, "min-h-0 flex-1 overflow-y-auto px-1 py-1")}
                    {files_manage::clipboard_bar(workspace, workspace.files)}
                    {files_manage::delete_dialog(workspace, workspace.files)}
                    // The listing has the width until a file is chosen;
                    // then the preview opens beside it.
                    <Show when=move || !previewing() && !workspace.narrow.get()>
                        <p class=format!("shrink-0 border-t border-line px-3 py-2 {NOTE}") data-files-preview-hint>
                            "Choose a file to preview it here, beside the list."
                        </p>
                    </Show>
                </section>
                <Show when=previewing>
                    <FilePreview workspace state=workspace.files />
                </Show>
            </div>
        </div>
    }
}

/// The places to browse, as chips.
fn place_chips(workspace: Workspace) -> impl IntoView {
    let places = workspace.files_places();
    let current = workspace.files_place().map(|place| place.key());
    if places.is_empty() {
        return view! { <div class="px-3 py-2">{loading("Reading the machines…")}</div> }
            .into_any();
    }
    view! {
        <div class="flex shrink-0 flex-wrap gap-1.5 border-b border-line px-3 py-2" data-files-places>
            {places
                .into_iter()
                .map(|place| {
                    let key = place.key();
                    let pressed = current.as_deref() == Some(key.as_str());
                    let label = place.label();
                    let choosable = place.choosable();
                    let (title, dot) = match (&place.unavailable, &place.connect) {
                        (None, _) => (String::new(), "h-1.5 w-1.5 rounded-full bg-ok"),
                        (Some(reason), Some(runtime)) => (
                            format!("{reason}: choose it to connect runtime `{runtime}`"),
                            "h-1.5 w-1.5 rounded-full border border-muted",
                        ),
                        (Some(reason), None) => {
                            (reason.clone(), "h-1.5 w-1.5 rounded-full bg-faint")
                        }
                    };
                    view! {
                        <button
                            type="button"
                            class=PLACE_CHIP
                            aria-pressed=pressed.to_string()
                            disabled=!choosable
                            title=title
                            data-files-place=key.clone()
                            on:click=move |_| workspace.files_switch(key.clone())
                        >
                            <span class=dot></span>
                            {label}
                        </button>
                    }
                })
                .collect_view()}
        </div>
    }
    .into_any()
}

/// The home, the root, and the folders opened lately.
fn places_column(workspace: Workspace) -> impl IntoView {
    let Some(place) = workspace.files_place() else {
        return ().into_any();
    };
    let listed = workspace.files.listing.get().and_then(Result::ok);
    let home = listed.as_ref().and_then(|listing| listing.home.clone());
    let shown = workspace.files.path.get();
    let row = move |icon: icondata::Icon, label: String, path: String, title: String| {
        let current = shown.as_deref() == Some(path.as_str());
        view! {
            <button
                type="button"
                class=PLACE_ROW
                aria-current=current.then_some("page")
                title=title
                on:click=move |_| workspace.files_cd(path.clone())
            >
                <Glyph icon=icon class="shrink-0 text-muted" />
                <span class="truncate">{label}</span>
            </button>
        }
    };
    let recent = recent_folders(&place.key());
    // The open session's workspaces on this machine.
    let session = workspace
        .session_file_places()
        .into_iter()
        .filter(|(session_place, _)| session_place.machine == place.machine)
        .map(|(_, folder)| folder)
        .collect::<Vec<_>>();
    view! {
        <p class="px-2 pt-1 pb-0.5 text-[0.6875rem] font-semibold text-muted">"Places"</p>
        {session
            .into_iter()
            .map(|folder| {
                let label = folder.rsplit('/').next().unwrap_or(&folder).to_owned();
                row(icondata::LuFolderGit2, label, folder.clone(), format!("This session's workspace: {folder}"))
            })
            .collect_view()}
        {home.clone().map(|home| row(icondata::LuHouse, "~".to_owned(), home.clone(), home))}
        {row(icondata::LuHardDrive, "/".to_owned(), "/".to_owned(), "/".to_owned())}
        {(!recent.is_empty()).then(|| view! {
            <p class="px-2 pt-3 pb-0.5 text-[0.6875rem] font-semibold text-muted">"Recent"</p>
        })}
        {recent
            .into_iter()
            .map(|path| {
                let label = display_path(&path, home.as_deref());
                row(icondata::LuClock, label, path.clone(), path)
            })
            .collect_view()}
    }
    .into_any()
}

/// The folder's breadcrumbs, its filter, and its buttons.
fn path_bar(workspace: Workspace, state: FilesState) -> impl IntoView {
    let listed = state.listing.get().and_then(Result::ok);
    let home = listed.as_ref().and_then(|listing| listing.home.clone());
    let path = state.path.get().unwrap_or_else(|| "~".to_owned());
    let typing = state.typing.get();
    let shown = display_path(&path, home.as_deref());
    let crumbs = if typing {
        view! {
            <input
                type="text"
                class="min-w-0 flex-1 bg-transparent px-1 font-mono text-xs outline-none"
                value=shown
                spellcheck="false"
                aria-label="Path"
                data-files-path-input
                autofocus
                on:keydown=move |event: leptos::ev::KeyboardEvent| match event.key().as_str() {
                    "Enter" => {
                        let typed = event_target_value(&event);
                        workspace.files_cd_in(state, typed.trim().to_owned());
                    }
                    "Escape" => state.typing.set(false),
                    _ => {}
                }
                on:blur=move |_| state.typing.set(false)
            />
        }
        .into_any()
    } else {
        let crumbs = breadcrumbs(&path, home.as_deref());
        let last = crumbs.len().saturating_sub(1);
        // `/` is its own separator.
        let root = crumbs.first().is_some_and(|(label, _)| label == "/");
        view! {
            {crumbs
                .into_iter()
                .enumerate()
                .map(|(index, (label, folder))| {
                    view! {
                        {(index > 1 || (index == 1 && !root)).then(|| view! { <span class="text-faint">"/"</span> })}
                        <button
                            type="button"
                            class=if index == last {
                                "shrink-0 rounded px-1 text-[0.8125rem] font-semibold text-fg hover:bg-hover"
                            } else {
                                "shrink-0 rounded px-1 text-[0.8125rem] text-fg-2 hover:bg-hover"
                            }
                            on:click=move |event| {
                                event.stop_propagation();
                                workspace.files_cd_in(state, folder.clone());
                            }
                        >
                            {label}
                        </button>
                    }
                })
                .collect_view()}
            <span class="min-w-4 flex-1"></span>
        }
        .into_any()
    };
    view! {
        <div class="flex shrink-0 items-center gap-1 border-b border-line px-2 py-1.5">
            <div
                class="flex min-h-9 min-w-0 flex-1 cursor-text items-center justify-end gap-0.5 overflow-hidden rounded-lg px-1.5 shadow-[inset_0_0_0_1px_var(--color-line-2)]"
                title="Click to type a path (Ctrl+L)"
                data-files-path
                on:click=move |_| state.typing.set(true)
            >
                {crumbs}
            </div>
            <input
                type="search"
                class="h-9 w-28 min-w-0 rounded-lg bg-surface px-2 text-[0.8125rem] shadow-[inset_0_0_0_1px_var(--color-line-2)] outline-none focus:shadow-[inset_0_0_0_1px_var(--color-accent),0_0_0_3px_var(--color-accent-soft)] lg:w-36"
                placeholder="Filter"
                aria-label="Filter"
                prop:value=move || state.filter.get()
                on:input=move |event| {
                    state.filter.set(event_target_value(&event));
                    workspace.list_files_in(state);
                }
            />
            <button
                type="button"
                class=ICON_BUTTON
                aria-pressed=move || state.hidden.get().to_string()
                title=move || if state.hidden.get() { "Hide hidden files" } else { "Show hidden files" }
                on:click=move |_| {
                    state.hidden.update(|hidden| *hidden = !*hidden);
                    workspace.list_files_in(state);
                }
            >
                {move || if state.hidden.get() {
                    view! { <Glyph icon=icondata::LuEye /> }.into_any()
                } else {
                    view! { <Glyph icon=icondata::LuEyeOff /> }.into_any()
                }}
            </button>
            <button type="button" class=ICON_BUTTON title="Refresh" on:click=move |_| workspace.list_files_in(state)>
                <Glyph icon=icondata::LuRefreshCw />
            </button>
            {files_manage::toolbar(workspace, state)}
        </div>
    }
}

/// `entries` in the order `sort` gives, folders first.
pub(super) fn sorted(entries: &[FileEntry], sort: FilesSort) -> Vec<FileEntry> {
    let mut entries = entries.to_vec();
    match sort {
        FilesSort::Name => {}
        FilesSort::Size => entries.sort_by(|a, b| {
            is_folder(b)
                .cmp(&is_folder(a))
                .then(b.size.unwrap_or(0).cmp(&a.size.unwrap_or(0)))
        }),
        FilesSort::Modified => entries.sort_by(|a, b| {
            is_folder(b)
                .cmp(&is_folder(a))
                .then(b.modified.cmp(&a.modified))
        }),
    }
    entries
}

/// The listing's keys: arrows move, Enter opens, Backspace goes up, and
/// `Ctrl+L` types a path. Keys in a text field are the field's.
fn listing_keys(workspace: Workspace, state: FilesState, event: &leptos::ev::KeyboardEvent) {
    // Keys typed into a field or an editor are its own.
    let in_field = event
        .target()
        .and_then(|target| target.dyn_into::<web_sys::HtmlElement>().ok())
        .is_some_and(|element| {
            matches!(element.tag_name().as_str(), "INPUT" | "TEXTAREA" | "SELECT")
                || element.is_content_editable()
        });
    let in_editor = event
        .target()
        .and_then(|target| target.dyn_into::<web_sys::HtmlElement>().ok())
        .is_some_and(|element| element.is_content_editable());
    if !in_editor && (event.ctrl_key() || event.meta_key()) && event.key().eq_ignore_ascii_case("l")
    {
        event.prevent_default();
        state.typing.set(true);
        return;
    }
    if in_field || state.deleting.with_untracked(Option::is_some) {
        return;
    }
    let Some(Ok(listed)) = state.listing.get_untracked() else {
        return;
    };
    let entries = sorted(&listed.entries, state.sort.get_untracked());
    let at = state
        .cursor
        .get_untracked()
        .or_else(|| state.selected.get_untracked())
        .and_then(|name| entries.iter().position(|entry| entry.name == name));
    if workspace.changes_files() && managing_keys(workspace, state, event, &entries, at) {
        event.prevent_default();
        return;
    }
    match event.key().as_str() {
        "ArrowDown" | "ArrowUp" => {
            event.prevent_default();
            if entries.is_empty() {
                return;
            }
            let next = match (at, event.key().as_str()) {
                (None, _) => 0,
                (Some(at), "ArrowDown") => (at + 1).min(entries.len() - 1),
                (Some(at), _) => at.saturating_sub(1),
            };
            let name = entries[next].name.clone();
            crate::browser::reveal(&format!(
                "[data-files-entry=\"{}\"]",
                name.replace('\\', "\\\\").replace('"', "\\\"")
            ));
            state.cursor.set(Some(name));
        }
        "Enter" => {
            if let Some(entry) = at.and_then(|at| entries.get(at)) {
                event.prevent_default();
                if is_folder(entry) {
                    workspace.files_cd_in(state, join(&listed.path, &entry.name));
                } else if state.selected.get_untracked().as_ref() != Some(&entry.name)
                    && Workspace::files_leave(state)
                {
                    state.selected.set(Some(entry.name.clone()));
                }
            }
        }
        "Backspace" => {
            if let Some(parent) = listed.parent.clone() {
                event.prevent_default();
                workspace.files_cd_in(state, parent);
            }
        }
        _ => {}
    }
}

/// The keys that change files: `F2` rename, `Delete`, `Ctrl+C` / `Ctrl+X`
/// / `Ctrl+V`, `Ctrl+A`, `Ctrl+Shift+N` new folder, and `Escape` to clear
/// the selection. Whether one was taken.
fn managing_keys(
    workspace: Workspace,
    state: FilesState,
    event: &leptos::ev::KeyboardEvent,
    entries: &[FileEntry],
    at: Option<usize>,
) -> bool {
    let command = event.ctrl_key() || event.meta_key();
    // Text selected on the page copies as text.
    let text_selected = window()
        .get_selection()
        .ok()
        .flatten()
        .is_some_and(|selection| !selection.is_collapsed());
    let here = at
        .and_then(|at| entries.get(at))
        .map(|entry| entry.name.clone());
    let targets = || Workspace::files_targets(state, here.as_deref());
    match event.key().as_str() {
        "F2" => {
            let marked = state.marked.get_untracked();
            let name = match marked.as_slice() {
                [one] => Some(one.clone()),
                [] => here.clone(),
                _ => None,
            };
            if let Some(name) = name {
                state.naming.set(Some((Naming::Rename(name), None)));
            }
            true
        }
        "Delete" => {
            files_manage::ask_delete(state, targets());
            true
        }
        "e" | "E" if !command => {
            let entry = here
                .as_ref()
                .and_then(|name| entries.iter().find(|entry| entry.name == *name));
            if let Some(entry) = entry
                && files_edit::editable(entry).is_ok()
                && !is_folder(entry)
            {
                workspace.files_edit(state, entry.name.clone());
            }
            true
        }
        "Escape" if state.marked.with_untracked(|marked| !marked.is_empty()) => {
            state.marked.set(Vec::new());
            true
        }
        key if command && event.shift_key() && key.eq_ignore_ascii_case("n") => {
            state.naming.set(Some((Naming::NewFolder, None)));
            true
        }
        key if command && key.eq_ignore_ascii_case("a") => {
            state
                .marked
                .set(entries.iter().map(|entry| entry.name.clone()).collect());
            true
        }
        key if command && !text_selected && key.eq_ignore_ascii_case("c") => {
            workspace.files_clip(state, targets(), false);
            true
        }
        key if command && !text_selected && key.eq_ignore_ascii_case("x") => {
            workspace.files_clip(state, targets(), true);
            true
        }
        key if command && key.eq_ignore_ascii_case("v") => {
            workspace.files_paste(state);
            true
        }
        _ => false,
    }
}

/// A click on an entry: Ctrl or Cmd checks it, Shift checks a range, and
/// a plain click opens a folder or previews a file.
fn click_entry(
    workspace: Workspace,
    state: FilesState,
    event: &leptos::ev::MouseEvent,
    name: &str,
    opens: bool,
    target: &str,
) {
    if workspace.changes_files() {
        if event.ctrl_key() || event.meta_key() {
            files_manage::toggle_mark(state, name);
            return;
        }
        if event.shift_key() {
            files_manage::mark_range(state, name);
            return;
        }
    }
    if state.selected.get_untracked().as_deref() != Some(name) && !Workspace::files_leave(state) {
        return;
    }
    state.marked.set(Vec::new());
    state.anchor.set(Some(name.to_owned()));
    state.cursor.set(Some(name.to_owned()));
    if opens {
        workspace.files_cd_in(state, target.to_owned());
    } else {
        state.selected.set(Some(name.to_owned()));
    }
}

/// Whether `entry` opens as a folder.
pub(super) fn is_folder(entry: &FileEntry) -> bool {
    entry.kind == FileEntryKind::Folder
        || (entry.kind == FileEntryKind::Link && entry.target_kind == Some(FileKind::Folder))
}

/// The icon of `entry`.
fn entry_icon(entry: &FileEntry) -> icondata::Icon {
    if entry.kind == FileEntryKind::Link {
        return icondata::LuLink;
    }
    if is_folder(entry) {
        return icondata::LuFolder;
    }
    match Preview::of_name(&entry.name) {
        Preview::Image => icondata::LuImage,
        Preview::Video => icondata::LuVideo,
        Preview::Audio => icondata::LuMusic,
        Preview::Pdf | Preview::Markdown => icondata::LuFileText,
        Preview::Page => icondata::LuFileCode,
        Preview::Text => icondata::LuFileCode,
        Preview::Other => icondata::LuFileArchive,
        Preview::Unknown => icondata::LuFile,
    }
}

/// The listing in its scrolling box, which takes drops into the folder
/// shown.
fn listing_area(workspace: Workspace, state: FilesState, class: &'static str) -> impl IntoView {
    view! {
        <div
            class=format!("relative {class}")
            data-files-listing
            on:dragover=move |event: leptos::ev::DragEvent| {
                if files_manage::accepts_drop(workspace, &event) {
                    event.prevent_default();
                    if state.drop_target.with_untracked(|target| target.as_deref() != Some("")) {
                        state.drop_target.set(Some(String::new()));
                    }
                }
            }
            on:dragleave=move |event: leptos::ev::DragEvent| {
                // Only when it leaves the box, not a row inside it.
                let left = event
                    .related_target()
                    .and_then(|target| target.dyn_into::<web_sys::Node>().ok())
                    .is_none_or(|node| {
                        !event
                            .current_target()
                            .and_then(|current| current.dyn_into::<web_sys::Node>().ok())
                            .is_some_and(|current| current.contains(Some(&node)))
                    });
                if left {
                    state.drop_target.set(None);
                }
            }
            on:drop=move |event: leptos::ev::DragEvent| {
                if files_manage::accepts_drop(workspace, &event) {
                    event.prevent_default();
                    files_manage::drop_into(workspace, state, &event, None);
                }
            }
        >
            {move || listing(workspace, state)}
            {files_manage::drop_note(state)}
        </div>
    }
}

/// The folder's entries.
fn listing(workspace: Workspace, state: FilesState) -> impl IntoView {
    if let Some(runtime) = state.connecting.get() {
        return loading(format!("Connecting runtime `{runtime}`…")).into_any();
    }
    let listed = match state.listing.get() {
        None => return loading("Reading the folder…").into_any(),
        Some(Err(error)) => {
            return view! { <p class=format!("m-2 {ERROR}")>{error}</p> }.into_any();
        }
        Some(Ok(listed)) => listed,
    };
    let entries = sorted(&listed.entries, state.sort.get());
    let selected = state.selected.get();
    let cursor = state.cursor.get();
    let folder = listed.path.clone();
    let now = crate::clock::now();
    let header = |label: &'static str, by: FilesSort, class: &'static str| {
        view! {
            <button
                type="button"
                class=class
                aria-pressed=move || (state.sort.get() == by).to_string()
                on:click=move |_| state.sort.set(by)
            >
                {label}
                {move || (state.sort.get() == by).then_some(" ↓")}
            </button>
        }
    };
    let changes = workspace.changes_files();
    let marked = state.marked.get();
    let any_marked = !marked.is_empty();
    let naming = state.naming.get();
    let creating = naming.as_ref().and_then(|(naming, error)| match naming {
        Naming::NewFolder | Naming::NewFile => Some((naming.clone(), error.clone())),
        Naming::Rename(_) => None,
    });
    let renaming = naming.as_ref().and_then(|(naming, error)| match naming {
        Naming::Rename(name) => Some((name.clone(), error.clone())),
        _ => None,
    });
    let drop_target = state.drop_target.get();
    let new_row = creating.map(|(naming, error)| {
        let icon = if naming == Naming::NewFolder {
            icondata::LuFolderPlus
        } else {
            icondata::LuFilePlus
        };
        view! {
            <div class="flex min-h-9 items-center gap-2 rounded-md px-2" data-files-new-row>
                <Glyph icon=icon class="shrink-0 text-accent" />
                {files_manage::name_field(workspace, state, naming, error)}
            </div>
        }
    });
    let rows = if entries.is_empty() {
        view! {
            {new_row}
            <p class=format!("p-6 text-center {NOTE}")>
                {if state.filter.get().is_empty() { "This folder is empty".to_owned() } else { format!("Nothing here matches “{}”", state.filter.get()) }}
            </p>
        }
        .into_any()
    } else {
        let rows = entries
            .into_iter()
            .map(|entry| {
                let opens = is_folder(&entry);
                let name = entry.name.clone();
                let target = join(&folder, &entry.name);
                let icon = entry_icon(&entry);
                let size = if opens { String::new() } else { entry.size.map(human_bytes).unwrap_or_default() };
                let modified = entry
                    .modified
                    .as_deref()
                    .and_then(|modified| modified.parse::<jiff::Timestamp>().ok())
                    .map(|then| relative_time(now, then))
                    .unwrap_or_default();
                let link = entry.target.clone().map(|target| format!("→ {target}"));
                let is_marked = marked.contains(&name);
                let is_selected = selected.as_deref() == Some(name.as_str()) || is_marked;
                let is_cursor = cursor.as_deref() == Some(name.as_str());
                let is_drop = drop_target.as_deref() == Some(name.as_str());
                let hidden = name.starts_with('.');
                let row_name = name.clone();
                let main = match renaming.as_ref().filter(|(renamed, _)| *renamed == name) {
                    Some((_, error)) => view! {
                        <span class="flex min-h-9 min-w-0 flex-1 items-center gap-2 px-2">
                            <Glyph icon=icon class=if opens { "shrink-0 text-accent" } else { "shrink-0 text-muted" } />
                            {files_manage::name_field(workspace, state, Naming::Rename(name.clone()), error.clone())}
                        </span>
                    }
                    .into_any(),
                    None => {
                        let name = name.clone();
                        view! {
                            <button
                                type="button"
                                class=ENTRY
                                class:ring-1=is_cursor
                                class:ring-accent=is_cursor
                                data-files-entry=name.clone()
                                on:click=move |event: leptos::ev::MouseEvent| {
                                    click_entry(workspace, state, &event, &name, opens, &target);
                                }
                            >
                                <span class="flex min-w-0 items-center gap-2">
                                    <Glyph icon=icon class=if opens { "shrink-0 text-accent" } else { "shrink-0 text-muted" } />
                                    <span class="truncate" class:text-muted=hidden>{entry.name.clone()}</span>
                                    {link.map(|link| view! { <span class="truncate text-xs text-muted">{link}</span> })}
                                </span>
                                <span class="text-right text-xs text-muted tabular-nums">{size}</span>
                                <span class="hidden text-xs text-muted tabular-nums lg:block">{modified}</span>
                            </button>
                        }
                        .into_any()
                    }
                };
                let menu_entry = entry.clone();
                let menu_name = name.clone();
                let toggle_name = name.clone();
                let drag_name = name.clone();
                let over_name = name.clone();
                let drop_name = name.clone();
                view! {
                    <div
                        class="group relative flex items-center rounded-md hover:bg-hover aria-selected:bg-sel"
                        class:ring-2=is_drop
                        class:ring-accent=is_drop
                        aria-selected=is_selected.to_string()
                        data-files-row=row_name.clone()
                        draggable=if changes { "true" } else { "false" }
                        on:dragstart=move |event: leptos::ev::DragEvent| {
                            files_manage::start_drag(workspace, state, &event, &drag_name);
                        }
                        on:dragend=move |_| workspace.files_drag.set(None)
                        on:dragover=move |event: leptos::ev::DragEvent| {
                            if opens && files_manage::accepts_drop(workspace, &event) {
                                event.prevent_default();
                                event.stop_propagation();
                                state.drop_target.set(Some(over_name.clone()));
                            }
                        }
                        on:dragleave=move |_| state.drop_target.set(None)
                        on:drop=move |event: leptos::ev::DragEvent| {
                            if opens {
                                event.prevent_default();
                                event.stop_propagation();
                                files_manage::drop_into(workspace, state, &event, Some(drop_name.clone()));
                            }
                        }
                        on:contextmenu=move |event: leptos::ev::MouseEvent| {
                            if super::row_menu::wants_context_menu(&event) {
                                event.prevent_default();
                                state.menu.set(Some((menu_name.clone(), f64::from(event.client_x()), f64::from(event.client_y()))));
                            }
                        }
                    >
                        {changes.then(|| view! {
                            <button
                                type="button"
                                role="checkbox"
                                aria-checked=is_marked.to_string()
                                aria-label="Select"
                                class="ml-1 inline-flex h-6 w-6 shrink-0 items-center justify-center rounded text-muted hover:text-fg"
                                class:opacity-0=!any_marked
                                class:group-hover:opacity-100=!any_marked
                                class:focus-visible:opacity-100=!any_marked
                                data-files-check=toggle_name.clone()
                                on:click=move |_| files_manage::toggle_mark(state, &toggle_name)
                            >
                                {if is_marked {
                                    view! { <Glyph icon=icondata::LuSquareCheck class="text-accent" /> }.into_any()
                                } else {
                                    view! { <Glyph icon=icondata::LuSquare /> }.into_any()
                                }}
                            </button>
                        })}
                        {main}
                        <button
                            type="button"
                            class="mr-1 inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-muted opacity-0 group-hover:opacity-100 hover:bg-press hover:text-fg focus-visible:opacity-100 compact:opacity-100"
                            title="More"
                            aria-haspopup="menu"
                            data-files-more=name.clone()
                            on:click=move |event: leptos::ev::MouseEvent| {
                                let (x, y) = event
                                    .current_target()
                                    .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
                                    .map(|element| {
                                        let rect = element.get_bounding_client_rect();
                                        (rect.right(), rect.bottom())
                                    })
                                    .unwrap_or((f64::from(event.client_x()), f64::from(event.client_y())));
                                state.menu.set(Some((name.clone(), x, y)));
                            }
                        >
                            <Glyph icon=icondata::LuEllipsisVertical />
                        </button>
                        {super::row_menu::context_menu(
                            state.menu,
                            menu_entry.name.clone(),
                            menu_entry.name.clone(),
                            move || files_manage::entry_menu(workspace, state, menu_entry.clone()),
                        )}
                    </div>
                }
            })
            .collect_view();
        view! { {new_row} {rows} }.into_any()
    };
    view! {
        <div class="grid grid-cols-[1fr_auto] gap-3 px-2 pt-1 pb-1 text-[0.6875rem] text-muted lg:grid-cols-[1fr_6rem_8rem]">
            {header("Name", FilesSort::Name, "text-left")}
            {header("Size", FilesSort::Size, "text-right")}
            <span class="hidden lg:block">{header("Modified", FilesSort::Modified, "text-left")}</span>
        </div>
        {rows}
        {listed.truncated.then(|| view! {
            <p class=format!("p-3 {NOTE}")>
                {format!("Showing {} of {}. Type to filter.", listed.entries.len(), listed.total)}
            </p>
        })}
    }
    .into_any()
}

/// The file chosen, in the viewer of its kind.
#[component]
fn FilePreview(
    workspace: Workspace,
    state: FilesState,
    /// In the session panel: the full width, with Back to the listing.
    #[prop(optional)]
    compact: bool,
) -> impl IntoView {
    let body = NodeRef::<html::Div>::new();
    let shown = StoredValue::new(0_u64);
    let urls = RwSignal::new(None::<cookie_agent_protocol::FilesUrl>);
    let chosen = Memo::new(move |_| {
        let place = workspace.files_place_of(state)?;
        let name = state.selected.get()?;
        let listed = state.listing.get().and_then(Result::ok)?;
        let entry = listed
            .entries
            .iter()
            .find(|entry| entry.name == name)?
            .clone();
        Some((place, join(&listed.path, &name), entry))
    });
    Effect::new(move |_| {
        let chosen = chosen.get();
        let Some(element) = body.get() else {
            return;
        };
        let generation = shown.with_value(|shown| shown + 1);
        shown.set_value(generation);
        urls.set(None);
        let element: web_sys::Element = element.into();
        element.set_inner_html("");
        let Some((place, path, entry)) = chosen else {
            element.set_inner_html(&format!(
                "<div class=\"flex h-full flex-col items-center justify-center gap-2 p-6 text-center {NOTE}\">Choose a file to see it</div>"
            ));
            return;
        };
        spawn_local(async move {
            show(
                workspace, element, place, path, entry, generation, shown, urls,
            )
            .await;
        });
    });
    let title = move || {
        chosen
            .get()
            .map(|(_, _, entry)| entry.name)
            .unwrap_or_default()
    };
    let meta = move || {
        chosen
            .get()
            .map(|(_, _, entry)| {
                let size = entry.size.map(human_bytes).unwrap_or_default();
                let when = entry
                    .modified
                    .as_deref()
                    .and_then(|modified| modified.parse::<jiff::Timestamp>().ok())
                    .map(|then| relative_time(crate::clock::now(), then))
                    .unwrap_or_default();
                [size, when]
                    .into_iter()
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ")
            })
            .unwrap_or_default()
    };
    let path = move || chosen.get().map(|(_, path, _)| path).unwrap_or_default();
    // The file shown is open in the editor.
    let editing = Memo::new(move |_| {
        let selected = state.selected.get();
        state.editing.with(|edit| {
            edit.as_ref()
                .is_some_and(|edit| Some(&edit.name) == selected.as_ref())
        })
    });
    let dirty = move || {
        editing.get()
            && state.editing.with(|edit| {
                edit.as_ref()
                    .is_some_and(|edit| state.edit_text.with(|text| *text != edit.saved))
            })
    };
    // A page with unsaved changes asks before it closes.
    let unload = window_event_listener(leptos::ev::beforeunload, move |event| {
        if Workspace::files_dirty(state) {
            event.prevent_default();
            event.set_return_value("unsaved");
        }
    });
    on_cleanup(move || unload.remove());
    view! {
        <aside
            class=if compact {
                "flex min-h-[24rem] min-w-0 flex-1 flex-col bg-surface"
            } else {
                "flex min-w-0 flex-1 flex-col border-line bg-surface lg:max-w-[46%] lg:border-l"
            }
            aria-label="Preview"
            data-files-preview
            on:keydown=move |event: leptos::ev::KeyboardEvent| {
                if editing.get_untracked() && event.key() == "Escape" && !event.default_prevented() {
                    event.prevent_default();
                    event.stop_propagation();
                    files_edit::cancel(state);
                }
            }
        >
            <Show when=move || chosen.with(Option::is_some)>
                <div class="flex min-h-12 shrink-0 items-center gap-1 border-b border-line px-2 py-1">
                    <Show when=move || compact || workspace.narrow.get()>
                        <button type="button" class=ICON_BUTTON title="Back" on:click=move |_| if Workspace::files_leave(state) { state.selected.set(None) }>
                            <Glyph icon=icondata::LuArrowLeft />
                        </button>
                    </Show>
                    <span class="flex min-w-0 flex-1 flex-col px-1">
                        <span class="truncate text-sm font-semibold" data-files-preview-title>
                            {title}
                            {move || dirty().then(|| view! { <span class="ml-1 text-accent" title="Unsaved changes" data-files-edit-dirty>"●"</span> })}
                        </span>
                        <span class="truncate text-[0.6875rem] text-muted">{meta}</span>
                    </span>
                    <Show when=move || editing.get()>
                        {files_edit::edit_actions(workspace, state)}
                    </Show>
                    <Show when=move || !editing.get()>
                    {move || chosen.get().map(|(_, _, entry)| files_edit::edit_button(workspace, state, entry))}
                    <a
                        class=ICON_BUTTON
                        title="Open in a new tab"
                        target="_blank"
                        rel="noopener noreferrer"
                        class:hidden=move || urls.with(Option::is_none)
                        href=move || urls.get().map(|url| url.path).unwrap_or_default()
                    >
                        <Glyph icon=icondata::LuExternalLink />
                    </a>
                    <a
                        class=ICON_BUTTON
                        title="Download"
                        class:hidden=move || urls.with(Option::is_none)
                        href=move || urls.get().map(|url| format!("{}?download", url.path)).unwrap_or_default()
                    >
                        <Glyph icon=icondata::LuDownload />
                    </a>
                    <button
                        type="button"
                        class=ICON_BUTTON
                        title="Mention in chat"
                        data-files-mention
                        on:click=move |_| {
                            if let Some((place, path, _)) = chosen.get_untracked() {
                                workspace.mention_file(&place, &path);
                            }
                        }
                    >
                        <Glyph icon=icondata::LuAtSign />
                    </button>
                    <button
                        type="button"
                        class=ICON_BUTTON
                        disabled=move || {
                            workspace.selected.with(Option::is_none)
                                && chosen.with(|chosen| chosen.as_ref().is_none_or(|(place, _, _)| place.session.is_none()))
                        }
                        title=move || {
                            if workspace.selected.with(Option::is_none)
                                && chosen.with(|chosen| chosen.as_ref().is_none_or(|(place, _, _)| place.session.is_none()))
                            {
                                "Save as asset: open a session to save into its assets"
                            } else {
                                "Save as asset"
                            }
                        }
                        data-files-save-asset
                        on:click=move |_| {
                            let Some((place, path, _)) = chosen.get_untracked() else {
                                return;
                            };
                            spawn_local(async move {
                                let saved = workspace.files_save_asset(&place, path).await;
                                workspace.status.set(match saved {
                                    Ok(title) => format!("Saved as asset “{title}”"),
                                    Err(error) => error,
                                });
                            });
                        }
                    >
                        <Glyph icon=icondata::LuImagePlus />
                    </button>
                    <button
                        type="button"
                        class=ICON_BUTTON
                        title="Copy path"
                        on:click=move |_| {
                            let path = path();
                            spawn_local(async move {
                                let copied = crate::browser::copy_text(&path).await;
                                workspace.status.set(if copied { format!("Copied {path}") } else { "Could not copy".to_owned() });
                            });
                        }
                    >
                        <Glyph icon=icondata::LuCopy />
                    </button>
                    </Show>
                </div>
            </Show>
            <Show when=move || editing.get()>
                {files_edit::edit_body(workspace, state)}
            </Show>
            <div node_ref=body class="flex min-h-0 flex-1 flex-col overflow-auto" class:hidden=move || editing.get() data-files-preview-body></div>
        </aside>
    }
}

/// Fills `element` with the file at `path` of `place`, unless another file
/// was chosen meanwhile (`generation` is no longer `shown`).
#[allow(clippy::too_many_arguments)]
async fn show(
    workspace: Workspace,
    element: web_sys::Element,
    place: FilesPlace,
    path: String,
    entry: FileEntry,
    generation: u64,
    shown: StoredValue<u64>,
    urls: RwSignal<Option<cookie_agent_protocol::FilesUrl>>,
) {
    let current = move || shown.get_value() == generation;
    let mut preview = Preview::of_name(&entry.name);
    let mut head = None;
    if preview == Preview::Unknown {
        match workspace
            .files_read_bytes(&place, path.clone(), 0, 64 * 1024)
            .await
        {
            Ok(read) => {
                preview = Preview::of_media_type(&read.media_type);
                head = Some(read);
            }
            Err(error) => {
                if current() {
                    element.set_inner_html(&failed(&error));
                }
                return;
            }
        }
    }
    let scope = if preview == Preview::Page {
        FilesUrlScope::Folder
    } else {
        FilesUrlScope::File
    };
    let url = workspace
        .files_urls(&place, vec![(path.clone(), scope)])
        .await
        .into_iter()
        .next()
        .flatten();
    if !current() {
        return;
    }
    urls.set(url.clone());
    let src = url.as_ref().map(|url| url.path.clone());
    match preview {
        Preview::Image | Preview::Video | Preview::Audio => {
            let Some(src) = src else {
                // Without HTTP: the bytes over the WebSocket, into a blob.
                match read_all(workspace, &place, &path).await {
                    Ok((bytes, media_type)) => {
                        if let Ok((_, blob)) = crate::assets::blob_url(&bytes, &media_type)
                            && current()
                        {
                            element.set_inner_html(&media_html(preview, &blob));
                        }
                    }
                    Err(error) => {
                        if current() {
                            element.set_inner_html(&failed(&error));
                        }
                    }
                }
                return;
            };
            element.set_inner_html(&media_html(preview, &src));
        }
        Preview::Pdf => {
            let blob = match &src {
                Some(src) => crate::assets::fetch_blob(src).await.ok(),
                None => None,
            };
            let blob = match blob {
                Some(blob) => Some(blob),
                None => read_all(workspace, &place, &path)
                    .await
                    .ok()
                    .and_then(|(bytes, _)| crate::assets::blob_url(&bytes, "application/pdf").ok())
                    .map(|(blob, _)| blob),
            };
            if !current() {
                return;
            }
            match blob {
                Some(blob) => crate::assets::pdf_blob_frame(&element, blob),
                None => element.set_inner_html(&failed("the PDF could not be read")),
            }
        }
        Preview::Page => {
            let text = text_of(workspace, &place, &path, src.as_deref(), FALLBACK_BYTES).await;
            if !current() {
                return;
            }
            match text {
                Ok(text) => {
                    let base = url.as_ref().and_then(|url| url.base.clone());
                    if let Some(base) = &base {
                        let folder = path.rsplit_once('/').map_or("/", |(folder, _)| folder);
                        element.set_inner_html(&format!(
                            "<p class=\"shrink-0 border-b border-line bg-accent-soft px-3 py-1.5 text-xs text-fg-2\">This page can read the files in <code class=\"font-mono\">{}/</code></p>",
                            escape(folder)
                        ));
                        let _ = base;
                    }
                    crate::assets::page_frame(&element, &text, base.as_deref());
                }
                Err(error) => element.set_inner_html(&failed(&error)),
            }
        }
        Preview::Markdown => {
            let text = text_of(workspace, &place, &path, src.as_deref(), TEXT_PREVIEW_BYTES).await;
            if !current() {
                return;
            }
            match text {
                Ok(text) => {
                    element.set_inner_html(&format!(
                        "<div class=\"asset-document markdown max-w-3xl px-5 py-4\">{}</div>",
                        crate::render::markdown::markdown_html(&text)
                    ));
                    resolve_images(workspace, &element, &place, &path).await;
                    crate::highlight::highlight_within(&element);
                    crate::math::typeset_within(&element);
                }
                Err(error) => element.set_inner_html(&failed(&error)),
            }
        }
        Preview::Text | Preview::Unknown => {
            let read = match head {
                Some(read) if read.eof => Ok(read),
                _ => {
                    workspace
                        .files_read_bytes(&place, path.clone(), 0, TEXT_PREVIEW_BYTES)
                        .await
                }
            };
            if !current() {
                return;
            }
            match read {
                Ok(read) => {
                    element.set_inner_html(&text_html(&entry.name, &read));
                    if !read.eof {
                        more_buttons(workspace, &element, place.clone(), path.clone(), read.size);
                    }
                }
                Err(error) => element.set_inner_html(&failed(&error)),
            }
            crate::highlight::highlight_within(&element);
            crate::math::typeset_within(&element);
        }
        Preview::Other => {
            let size = entry.size.map(human_bytes).unwrap_or_default();
            element.set_inner_html(&format!(
                "<div class=\"flex h-full flex-col items-center justify-center gap-2 p-6 text-center {NOTE}\"><span class=\"font-semibold text-fg-2\">{}</span><span>{} · no preview</span>{}</div>",
                escape(&entry.name),
                escape(&size),
                src.map(|src| format!(
                    "<a class=\"mt-2 rounded-lg px-3 py-1.5 text-[0.8125rem] text-fg shadow-[0_0_0_1px_var(--color-line-2)] hover:bg-sunken\" href=\"{}?download\">Download</a>",
                    escape(&src)
                ))
                .unwrap_or_default()
            ));
        }
    }
}

/// A picture, video, or audio element of `src`.
fn media_html(preview: Preview, src: &str) -> String {
    let src = escape(src);
    match preview {
        Preview::Video => format!(
            "<div class=\"flex min-h-0 flex-1 items-center justify-center bg-sunken p-3\"><video controls preload=\"metadata\" class=\"max-h-full max-w-full rounded-lg\" src=\"{src}\"></video></div>"
        ),
        Preview::Audio => format!(
            "<div class=\"flex min-h-0 flex-1 items-center justify-center p-6\"><audio controls class=\"w-full max-w-lg\" src=\"{src}\"></audio></div>"
        ),
        _ => format!(
            "<div class=\"flex min-h-0 flex-1 items-center justify-center bg-[repeating-conic-gradient(var(--color-sunken)_0_25%,var(--color-surface)_0_50%)] bg-[length:16px_16px] p-3\"><img alt=\"\" class=\"max-h-full max-w-full rounded object-contain\" src=\"{src}\"></div>"
        ),
    }
}

/// The text of a read, as code with its language when the name says one.
fn text_html(name: &str, read: &cookie_agent_protocol::FilesReadResult) -> String {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&read.data)
        .unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes);
    let language = name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .filter(|extension| {
            bytes.len() <= HIGHLIGHT_BYTES
                && !matches!(extension.as_str(), "txt" | "log" | "csv" | "tsv")
        });
    let class = language
        .map(|language| format!(" class=\"language-{}\"", escape(&language)))
        .unwrap_or_default();
    let more = (!read.eof).then(|| {
        format!(
            "<p class=\"sticky bottom-0 flex items-center gap-2 border-t border-line bg-surface-2 px-3 py-1.5 {NOTE}\"><span class=\"flex-1\" data-files-shown>Showing the first {} of {}</span><button type=\"button\" class=\"rounded-md px-2 py-0.5 text-fg shadow-[0_0_0_1px_var(--color-line-2)] hover:bg-sunken\" data-files-more>Load more</button><button type=\"button\" class=\"rounded-md px-2 py-0.5 text-fg shadow-[0_0_0_1px_var(--color-line-2)] hover:bg-sunken\" data-files-end>Go to end</button></p>",
            human_bytes(bytes.len() as u64),
            human_bytes(read.size)
        )
    });
    format!(
        "<pre class=\"m-0 min-h-full overflow-auto p-3 font-mono text-xs leading-relaxed\"><code{class}>{}</code></pre>{}",
        escape(&text),
        more.unwrap_or_default()
    )
}

/// *Load more* reads the next megabyte after what a text preview shows,
/// and *Go to end* shows the file's last megabyte instead.
fn more_buttons(
    workspace: Workspace,
    element: &web_sys::Element,
    place: FilesPlace,
    path: String,
    size: u64,
) {
    use base64::Engine as _;
    use wasm_bindgen::closure::Closure;

    let shown = std::rc::Rc::new(std::cell::Cell::new((0_u64, TEXT_PREVIEW_BYTES.min(size))));
    let root = element.clone();
    let on_click =
        Closure::<dyn Fn(web_sys::MouseEvent)>::new(move |event: web_sys::MouseEvent| {
            let Some(button) = event
                .target()
                .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
            else {
                return;
            };
            let end = button.has_attribute("data-files-end");
            if !end && !button.has_attribute("data-files-more") {
                return;
            }
            let (from, to) = shown.get();
            let (offset, replace) = if end {
                (size.saturating_sub(TEXT_PREVIEW_BYTES), true)
            } else {
                (to, false)
            };
            if offset >= size || (!end && to >= size) {
                return;
            }
            let (root, place, path, shown) = (
                root.clone(),
                place.clone(),
                path.clone(),
                std::rc::Rc::clone(&shown),
            );
            let _ = from;
            spawn_local(async move {
                let Ok(read) = workspace
                    .files_read_bytes(&place, path, offset, TEXT_PREVIEW_BYTES)
                    .await
                else {
                    return;
                };
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(&read.data)
                    .unwrap_or_default();
                let text = String::from_utf8_lossy(&bytes);
                let Ok(Some(code)) = root.query_selector("pre code") else {
                    return;
                };
                let next_to = offset + bytes.len() as u64;
                if replace {
                    code.set_text_content(Some(&text));
                    shown.set((offset, next_to));
                } else {
                    let _ = code.insert_adjacent_text("beforeend", &text);
                    shown.set((shown.get().0, next_to));
                }
                let (from, to) = shown.get();
                if let Ok(Some(note)) = root.query_selector("[data-files-shown]") {
                    note.set_text_content(Some(&if from == 0 {
                        format!(
                            "Showing the first {} of {}",
                            human_bytes(to),
                            human_bytes(size)
                        )
                    } else {
                        format!(
                            "Showing the last {} of {}",
                            human_bytes(to - from),
                            human_bytes(size)
                        )
                    }));
                }
                if to >= size
                    && let Ok(Some(more)) = root.query_selector("[data-files-more]")
                {
                    more.remove();
                }
            });
        });
    let _ = element.add_event_listener_with_callback("click", on_click.as_ref().unchecked_ref());
    on_click.forget();
}

/// A failure, as the preview says it.
fn failed(error: &str) -> String {
    format!("<p class=\"m-3 {ERROR}\">{}</p>", escape(error))
}

/// The text of the file at `path`: over HTTP from `src` when there is one,
/// else read over the WebSocket, up to `max` bytes.
async fn text_of(
    workspace: Workspace,
    place: &FilesPlace,
    path: &str,
    src: Option<&str>,
    max: u64,
) -> Result<String, String> {
    if let Some(src) = src
        && let Ok(blob) = crate::assets::fetch_blob(src).await
        && let Ok(text) = wasm_bindgen_futures::JsFuture::from(blob.text()).await
        && let Some(text) = text.as_string()
    {
        return Ok(text);
    }
    let mut bytes = Vec::new();
    let mut offset = 0;
    loop {
        let read = workspace
            .files_read_bytes(place, path.to_owned(), offset, TEXT_PREVIEW_BYTES)
            .await?;
        use base64::Engine as _;
        let chunk = base64::engine::general_purpose::STANDARD
            .decode(&read.data)
            .map_err(|error| error.to_string())?;
        offset += chunk.len() as u64;
        bytes.extend_from_slice(&chunk);
        if read.eof || chunk.is_empty() || offset >= max {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// The whole file at `path`, read over the WebSocket, at most
/// [`FALLBACK_BYTES`], with its media type.
async fn read_all(
    workspace: Workspace,
    place: &FilesPlace,
    path: &str,
) -> Result<(Vec<u8>, String), String> {
    use base64::Engine as _;
    let mut bytes = Vec::new();
    let media_type = loop {
        let read = workspace
            .files_read_bytes(
                place,
                path.to_owned(),
                bytes.len() as u64,
                TEXT_PREVIEW_BYTES,
            )
            .await?;
        if read.size > FALLBACK_BYTES {
            return Err(format!(
                "{} is too large to show without HTTP",
                human_bytes(read.size)
            ));
        }
        let chunk = base64::engine::general_purpose::STANDARD
            .decode(&read.data)
            .map_err(|error| error.to_string())?;
        let done = read.eof || chunk.is_empty();
        bytes.extend_from_slice(&chunk);
        if done {
            break read.media_type;
        }
    };
    Ok((bytes, media_type))
}

/// Points a Markdown file's relative references at the files beside it.
/// The renderer turns every image into a link, so a page never loads a
/// picture on its own; a relative one names a file of the same machine,
/// which shows as the picture it is, and a relative link opens its file.
async fn resolve_images(
    workspace: Workspace,
    element: &web_sys::Element,
    place: &FilesPlace,
    path: &str,
) {
    let Ok(links) = element.query_selector_all("a[href]") else {
        return;
    };
    let folder = path.rsplit_once('/').map_or("/", |(folder, _)| folder);
    let mut wanted = Vec::new();
    for index in 0..links.length() {
        let Some(link) = links
            .item(index)
            .and_then(|node| node.dyn_into::<web_sys::Element>().ok())
        else {
            continue;
        };
        let Some(href) = link.get_attribute("href") else {
            continue;
        };
        if href.is_empty() || href.starts_with('#') || href.starts_with('/') || href.contains(':') {
            continue;
        }
        let target = href.split(['#', '?']).next().unwrap_or_default();
        wanted.push((link, join(folder, target.trim_start_matches("./"))));
    }
    if wanted.is_empty() {
        return;
    }
    let found = workspace
        .files_urls(
            place,
            wanted
                .iter()
                .map(|(_, path)| (path.clone(), FilesUrlScope::File))
                .collect(),
        )
        .await;
    for ((link, target), url) in wanted.into_iter().zip(found) {
        let Some(url) = url else {
            continue;
        };
        if Preview::of_name(&target) == Preview::Image
            && let Some(document) = link.owner_document()
            && let Ok(image) = document.create_element("img")
        {
            let _ = image.set_attribute("src", &url.path);
            let _ = image.set_attribute("alt", &link.text_content().unwrap_or_default());
            let _ = image.set_attribute("class", "my-2 max-w-full rounded");
            let _ = link.replace_with_with_node_1(&image);
        } else {
            let _ = link.set_attribute("href", &url.path);
        }
    }
}

/// The session panel's Files tab (`docs/site/specs/file-browsing.md`
/// section 7.2): the session's workspaces, a folder, and the file chosen in
/// the tab's place, with Open in Files.
pub fn files_sheet(workspace: Workspace) -> impl IntoView {
    let state = workspace.session_files;
    let places = move || {
        let places = workspace.session_file_places();
        if places.len() < 2 {
            return ().into_any();
        }
        let current = state.fixed.get().and_then(|place| place.runtime);
        view! {
            <div class="flex flex-wrap gap-1.5" data-files-session-places>
                {places
                    .into_iter()
                    .map(|(place, folder)| {
                        let pressed = place.runtime == current;
                        let label = format!(
                            "{} · {}",
                            place.machine,
                            folder.rsplit('/').next().unwrap_or(&folder)
                        );
                        view! {
                            <button
                                type="button"
                                class=PLACE_CHIP
                                aria-pressed=pressed.to_string()
                                title=folder.clone()
                                on:click=move |_| workspace.open_session_files(place.clone(), folder.clone(), None)
                            >
                                {label}
                            </button>
                        }
                    })
                    .collect_view()}
            </div>
        }
        .into_any()
    };
    let open_in_view = move |_| {
        let place = state.fixed.get_untracked();
        let path = state.path.get_untracked();
        let file = state.selected.get_untracked();
        workspace.panel.set(None);
        workspace.open_files(place.map(|place| place.machine.to_string()), path, file);
    };
    view! {
        <div
            class="flex min-h-0 flex-col gap-2 outline-none"
            tabindex="-1"
            data-files-sheet
            on:keydown=move |event| listing_keys(workspace, state, &event)
        >
            {places}
            <div class="-mx-1 flex items-center gap-1">
                <div class="min-w-0 flex-1">{move || path_bar(workspace, state)}</div>
                <button type="button" class=ICON_BUTTON title="Open in Files" on:click=open_in_view>
                    <Glyph icon=icondata::LuMaximize2 />
                </button>
            </div>
            {files_manage::selection_bar(workspace, state)}
            {move || {
                if state.selected.with(Option::is_some) {
                    view! { <FilePreview workspace state compact=true /> }.into_any()
                } else {
                    listing_area(workspace, state, "max-h-[60vh] overflow-y-auto").into_any()
                }
            }}
            {files_manage::clipboard_bar(workspace, state)}
            {files_manage::delete_dialog(workspace, state)}
        </div>
    }
}

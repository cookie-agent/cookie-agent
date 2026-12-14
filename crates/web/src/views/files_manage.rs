//! Changing files in the Files view and the session's Files tab
//! (`docs/site/specs/file-browsing.md` sections 7.7 to 7.10): the
//! toolbar's Upload and New and its actions on the selection, a row's
//! menu, the delete confirm, the clipboard bar, the operations tray, and
//! the conflict dialog. What they call is `crate::workspace::files_manage`.

use cookie_agent_client_state::{files::join, format::relative_time, paths::display_path};
use cookie_agent_protocol::{
    FileEntry, FileKind, FilesConflictChoice, FilesOp, FilesOpKind, FilesOpState, FilesUrlScope,
    human_bytes,
};
use leptos::{ev, prelude::*, task::spawn_local};
use wasm_bindgen::JsCast as _;

use super::{BUTTON, ICON_BUTTON, NOTE, row_menu::MenuItem};
use crate::{
    icons::Glyph,
    workspace::{
        FilesState, Workspace,
        files_manage::{Naming, chosen_files, name_problem, op_ended},
    },
};

/// The danger button: Delete.
const DANGER: &str = "inline-flex min-h-11 min-w-11 items-center justify-center gap-2 rounded-lg bg-bad px-3 text-[0.8125rem] font-semibold text-white transition-[filter] hover:brightness-110 disabled:opacity-50 lg:min-h-9";
/// The most names the delete confirm lists.
const DELETE_LISTED: usize = 10;

/// Whether `entry` opens as a folder.
fn is_folder(entry: &FileEntry) -> bool {
    super::files::is_folder(entry)
}

/// The toolbar's buttons for changing: Upload and New, and with a
/// selection its count and actions.
pub fn toolbar(workspace: Workspace, state: FilesState) -> impl IntoView {
    if !workspace.changes_files() {
        return ().into_any();
    }
    let upload_files = NodeRef::<leptos::html::Input>::new();
    let upload_folder = NodeRef::<leptos::html::Input>::new();
    let new_open = RwSignal::new(false);
    let picked = move |input: NodeRef<leptos::html::Input>| {
        if let Some(input) = input.get_untracked() {
            let files = chosen_files(&input);
            input.set_value("");
            workspace.files_upload(state, None, files);
        }
    };
    // The folder picker: an attribute only browsers know.
    Effect::new(move |_| {
        if let Some(input) = upload_folder.get() {
            let _ = input.set_attribute("webkitdirectory", "");
        }
    });
    view! {
        <input type="file" multiple class="hidden" node_ref=upload_files data-files-upload-input
            on:change=move |_| picked(upload_files) />
        <input type="file" multiple class="hidden" node_ref=upload_folder
            on:change=move |_| picked(upload_folder) />
        <div class="relative">
            <button type="button" class=ICON_BUTTON title="New" aria-haspopup="menu"
                aria-expanded=move || new_open.get().to_string() data-files-new
                on:click=move |_| new_open.update(|open| *open = !*open)>
                <Glyph icon=icondata::LuPlus />
            </button>
            <Show when=move || new_open.get()>
                <div class="fixed inset-0 z-40" on:click=move |_| new_open.set(false)></div>
                <div role="menu" class="absolute top-full right-0 z-50 mt-1 flex min-w-44 flex-col rounded-xl bg-raised p-1 shadow-menu ring-1 ring-line">
                    {menu_button("new-folder", "New folder", icondata::LuFolderPlus, move || {
                        new_open.set(false);
                        state.naming.set(Some((Naming::NewFolder, None)));
                    })}
                    {menu_button("new-file", "New text file", icondata::LuFilePlus, move || {
                        new_open.set(false);
                        state.naming.set(Some((Naming::NewFile, None)));
                    })}
                    {menu_button("upload", "Upload files", icondata::LuUpload, move || {
                        new_open.set(false);
                        if let Some(input) = upload_files.get_untracked() {
                            input.click();
                        }
                    })}
                    {menu_button("upload-folder", "Upload a folder", icondata::LuFolderUp, move || {
                        new_open.set(false);
                        if let Some(input) = upload_folder.get_untracked() {
                            input.click();
                        }
                    })}
                </div>
            </Show>
        </div>
    }
    .into_any()
}

/// The bar under the path bar while entries are checked: their count and
/// what can be done with them.
pub fn selection_bar(workspace: Workspace, state: FilesState) -> impl IntoView {
    const ACTION: &str = "inline-flex h-8 items-center gap-1.5 rounded-md px-2 text-[0.8125rem] text-fg-2 hover:bg-hover hover:text-fg";
    move || {
        let count = state.marked.with(Vec::len);
        if count == 0 || !workspace.changes_files() {
            return ().into_any();
        }
        let one = state.marked.with(|marked| marked.first().cloned());
        let one_file = (count == 1)
            .then(|| one.clone())
            .flatten()
            .and_then(|name| Workspace::files_entries(state, &[name]).into_iter().next())
            .filter(|entry| !is_folder(entry));
        view! {
            <div class="flex shrink-0 flex-wrap items-center gap-0.5 border-b border-line bg-accent-soft/40 px-2 py-1" data-files-selection-bar>
                <span class="px-1 text-[0.8125rem] font-semibold tabular-nums" data-files-selection>{format!("{count} selected")}</span>
                <button type="button" class=ACTION title="Copy (Ctrl+C)" data-files-action="copy"
                    on:click=move |_| workspace.files_clip(state, state.marked.get_untracked(), false)>
                    <Glyph icon=icondata::LuCopy />"Copy"
                </button>
                <button type="button" class=ACTION title="Cut (Ctrl+X)" data-files-action="cut"
                    on:click=move |_| workspace.files_clip(state, state.marked.get_untracked(), true)>
                    <Glyph icon=icondata::LuScissors />"Cut"
                </button>
                {one_file.map(|entry| view! {
                    <button type="button" class=ACTION data-files-action="download"
                        on:click=move |_| download(workspace, state, entry.name.clone())>
                        <Glyph icon=icondata::LuDownload />"Download"
                    </button>
                })}
                {(count == 1).then(|| view! {
                    <button type="button" class=ACTION title="Rename (F2)" data-files-action="rename"
                        on:click=move |_| {
                            if let Some(name) = state.marked.get_untracked().first().cloned() {
                                state.naming.set(Some((Naming::Rename(name), None)));
                            }
                        }>
                        <Glyph icon=icondata::LuPencil />"Rename"
                    </button>
                })}
                <button type="button" class="inline-flex h-8 items-center gap-1.5 rounded-md px-2 text-[0.8125rem] text-bad hover:bg-bad-soft" title="Delete (Del)" data-files-action="delete"
                    on:click=move |_| ask_delete(state, state.marked.get_untracked())>
                    <Glyph icon=icondata::LuTrash2 />"Delete"
                </button>
                <span class="flex-1"></span>
                <button type="button" class=ICON_BUTTON title="Clear the selection (Esc)"
                    on:click=move |_| state.marked.set(Vec::new())>
                    <Glyph icon=icondata::LuX />
                </button>
            </div>
        }
        .into_any()
    }
}

fn menu_button(
    id: &'static str,
    label: &'static str,
    icon: icondata::Icon,
    act: impl Fn() + 'static,
) -> impl IntoView {
    view! {
        <button type="button" role="menuitem" data-menu-item=id
            class="flex min-h-9 w-full items-center gap-2.5 rounded-md px-2.5 text-left text-[0.8125rem] whitespace-nowrap hover:bg-hover"
            on:click=move |_| act()>
            <Glyph icon=icon class="w-5 justify-center text-muted" />
            <span>{label}</span>
        </button>
    }
}

/// Opens the delete confirm for `names`.
pub fn ask_delete(state: FilesState, names: Vec<String>) {
    let entries = Workspace::files_entries(state, &names);
    if !entries.is_empty() {
        state.deleting.set(Some((entries, Vec::new())));
    }
}

/// Downloads file `name` of `state`'s folder.
pub fn download(workspace: Workspace, state: FilesState, name: String) {
    let (Some(place), Some(folder)) = (workspace.files_place_of(state), state.path.get_untracked())
    else {
        return;
    };
    let path = join(&folder, &name);
    spawn_local(async move {
        let urls = workspace
            .files_urls(&place, vec![(path, FilesUrlScope::File)])
            .await;
        match urls.into_iter().next().flatten() {
            Some(url) => {
                let document = document();
                if let Ok(link) = document.create_element("a") {
                    let _ = link.set_attribute("href", &format!("{}?download", url.path));
                    let _ = link.set_attribute("download", &name);
                    if let Some(body) = document.body() {
                        let _ = body.append_child(&link);
                        if let Some(link) = link.dyn_ref::<web_sys::HtmlElement>() {
                            link.click();
                        }
                        let _ = body.remove_child(&link);
                    }
                }
            }
            None => workspace
                .status
                .set("The daemon's page cannot be reached over HTTP to download it".to_owned()),
        }
    });
}

/// The items of an entry's menu: the marked entries when it is one of
/// them, else the entry alone.
pub fn entry_menu(workspace: Workspace, state: FilesState, entry: FileEntry) -> Vec<MenuItem> {
    let name = entry.name.clone();
    let targets = move || Workspace::files_targets(state, Some(&name));
    let path = {
        let name = entry.name.clone();
        move || {
            state
                .path
                .get_untracked()
                .map(|folder| join(&folder, &name))
                .unwrap_or_default()
        }
    };
    let opens = is_folder(&entry);
    let mut items = Vec::new();
    {
        let name = entry.name.clone();
        items.push(MenuItem {
            id: "open",
            label: "Open",
            icon: if opens {
                icondata::LuFolderOpen
            } else {
                icondata::LuEye
            },
            act: Callback::new(move |()| {
                if opens {
                    if let Some(folder) = state.path.get_untracked() {
                        workspace.files_cd_in(state, join(&folder, &name));
                    }
                } else {
                    state.selected.set(Some(name.clone()));
                }
            }),
            danger: false,
            note: None,
        });
    }
    {
        let path = path.clone();
        items.push(MenuItem {
            id: "copy-path",
            label: "Copy path",
            icon: icondata::LuClipboardCopy,
            act: Callback::new(move |()| {
                let path = path();
                spawn_local(async move {
                    let copied = crate::browser::copy_text(&path).await;
                    workspace.status.set(if copied {
                        format!("Copied {path}")
                    } else {
                        "Could not copy".to_owned()
                    });
                });
            }),
            danger: false,
            note: None,
        });
    }
    {
        let path = path.clone();
        items.push(MenuItem {
            id: "mention",
            label: "Mention in chat",
            icon: icondata::LuAtSign,
            act: Callback::new(move |()| {
                if let Some(place) = workspace.files_place_of(state) {
                    workspace.mention_file(&place, &path());
                }
            }),
            danger: false,
            note: None,
        });
    }
    {
        let path = path.clone();
        items.push(MenuItem {
            id: "save-asset",
            label: "Save as asset",
            icon: icondata::LuImagePlus,
            act: Callback::new(move |()| {
                let Some(place) = workspace.files_place_of(state) else {
                    return;
                };
                let path = path();
                spawn_local(async move {
                    let saved = workspace.files_save_asset(&place, path).await;
                    workspace.status.set(match saved {
                        Ok(title) => format!("Saved as asset “{title}”"),
                        Err(error) => error,
                    });
                });
            }),
            danger: false,
            note: None,
        });
    }
    if !workspace.changes_files() {
        return items;
    }
    if !opens {
        let name = entry.name.clone();
        items.push(MenuItem {
            id: "download",
            label: "Download",
            icon: icondata::LuDownload,
            act: Callback::new(move |()| download(workspace, state, name.clone())),
            danger: false,
            note: None,
        });
    }
    {
        let targets = targets.clone();
        items.push(MenuItem {
            id: "copy",
            label: "Copy",
            icon: icondata::LuCopy,
            act: Callback::new(move |()| workspace.files_clip(state, targets(), false)),
            danger: false,
            note: None,
        });
    }
    {
        let targets = targets.clone();
        items.push(MenuItem {
            id: "cut",
            label: "Cut",
            icon: icondata::LuScissors,
            act: Callback::new(move |()| workspace.files_clip(state, targets(), true)),
            danger: false,
            note: None,
        });
    }
    if workspace.files_clipboard.with_untracked(Option::is_some) && opens {
        let name = entry.name.clone();
        items.push(MenuItem {
            id: "paste-into",
            label: "Paste into",
            icon: icondata::LuClipboardPaste,
            act: Callback::new(move |()| {
                let (Some(clip), Some(folder), Some(place)) = (
                    workspace.files_clipboard.get_untracked(),
                    state.path.get_untracked(),
                    workspace.files_place_of(state),
                ) else {
                    return;
                };
                if clip.cut {
                    workspace.files_clipboard.set(None);
                }
                let paths = clip
                    .names
                    .iter()
                    .map(|name| join(&clip.folder, name))
                    .collect();
                workspace.files_transfer(clip.place, paths, place, join(&folder, &name), clip.cut);
            }),
            danger: false,
            note: None,
        });
    }
    {
        let name = entry.name.clone();
        items.push(MenuItem {
            id: "rename",
            label: "Rename",
            icon: icondata::LuPencil,
            act: Callback::new(move |()| {
                state.naming.set(Some((Naming::Rename(name.clone()), None)));
            }),
            danger: false,
            note: None,
        });
    }
    items.push(MenuItem {
        id: "delete",
        label: "Delete",
        icon: icondata::LuTrash2,
        act: Callback::new(move |()| ask_delete(state, targets())),
        danger: true,
        note: None,
    });
    items
}

/// The field a name is typed in: a rename's, in the entry's row, or a
/// new folder's or file's, above the listing.
pub fn name_field(
    workspace: Workspace,
    state: FilesState,
    naming: Naming,
    error: Option<String>,
) -> impl IntoView {
    let initial = match &naming {
        Naming::Rename(name) => name.clone(),
        Naming::NewFolder | Naming::NewFile => String::new(),
    };
    let typed = RwSignal::new(initial.clone());
    let busy = RwSignal::new(false);
    let problem = move || typed.with(|typed| name_problem(typed));
    let placeholder = match &naming {
        Naming::Rename(_) => "New name",
        Naming::NewFolder => "Folder name",
        Naming::NewFile => "File name",
    };
    let input = NodeRef::<leptos::html::Input>::new();
    Effect::new(move |_| {
        if let Some(input) = input.get() {
            let _ = input.focus();
            // A rename selects the name before its extension.
            let stem = initial
                .rfind('.')
                .filter(|at| *at > 0)
                .unwrap_or(initial.len());
            let _ = input.set_selection_range(0, u32::try_from(stem).unwrap_or(0));
        }
    });
    let submit = {
        let naming = naming.clone();
        move || {
            let name = typed.get_untracked().trim().to_owned();
            if name_problem(&name).is_some() || busy.get_untracked() {
                return;
            }
            let naming = naming.clone();
            if let Naming::Rename(old) = &naming
                && *old == name
            {
                state.naming.set(None);
                return;
            }
            busy.set(true);
            spawn_local(async move {
                let done = match &naming {
                    Naming::Rename(old) => workspace.files_rename(state, old.clone(), name).await,
                    Naming::NewFolder => workspace.files_create(state, name, true).await,
                    Naming::NewFile => workspace.files_create(state, name, false).await,
                };
                busy.set(false);
                match done {
                    Ok(()) => state.naming.set(None),
                    Err(error) => state.naming.set(Some((naming, Some(error)))),
                }
            });
        }
    };
    view! {
        <span class="flex min-w-0 flex-1 flex-col gap-0.5" data-files-naming>
            <input
                type="text"
                node_ref=input
                class="min-h-8 w-full min-w-0 rounded-md bg-surface px-2 text-[0.8125rem] shadow-[inset_0_0_0_1px_var(--color-accent),0_0_0_3px_var(--color-accent-soft)] outline-none"
                placeholder=placeholder
                spellcheck="false"
                prop:value=move || typed.get()
                disabled=move || busy.get()
                on:input=move |event| typed.set(event_target_value(&event))
                on:click=|event| event.stop_propagation()
                on:keydown=move |event: ev::KeyboardEvent| {
                    event.stop_propagation();
                    match event.key().as_str() {
                        "Enter" => {
                            event.prevent_default();
                            submit();
                        }
                        "Escape" => state.naming.set(None),
                        _ => {}
                    }
                }
            />
            {move || {
                let shown = problem().map(str::to_owned).or_else(|| error.clone());
                shown.map(|text| view! { <span class="text-[0.6875rem] text-bad" data-files-naming-error>{text}</span> })
            }}
        </span>
    }
}

/// The delete confirm: what goes, from where, and Delete in red, which
/// Enter does not press.
pub fn delete_dialog(workspace: Workspace, state: FilesState) -> impl IntoView {
    let busy = RwSignal::new(false);
    move || {
        let Some((entries, failed)) = state.deleting.get() else {
            return ().into_any();
        };
        let place = workspace.files_place_of(state);
        let listed = state.listing.get().and_then(Result::ok);
        let home = listed.as_ref().and_then(|listing| listing.home.clone());
        let folder = state
            .path
            .get()
            .map(|path| display_path(&path, home.as_deref()))
            .unwrap_or_default();
        let machine = place.map(|place| place.label()).unwrap_or_default();
        let title = if failed.is_empty() {
            if entries.len() == 1 {
                format!("Delete {} from {machine} {folder}?", entries[0].name)
            } else {
                format!("Delete {} items from {machine} {folder}?", entries.len())
            }
        } else {
            format!("{} could not be deleted", failed.len())
        };
        let names = entries
            .iter()
            .take(DELETE_LISTED)
            .map(|entry| {
                let size = if is_folder(entry) {
                    "folder".to_owned()
                } else {
                    entry.size.map(human_bytes).unwrap_or_default()
                };
                view! {
                    <li class="flex gap-2"><span class="min-w-0 flex-1 truncate">{entry.name.clone()}</span><span class="text-muted tabular-nums">{size}</span></li>
                }
            })
            .collect_view();
        let more = entries.len().saturating_sub(DELETE_LISTED);
        let names_to_delete = entries
            .iter()
            .map(|entry| entry.name.clone())
            .collect::<Vec<_>>();
        let close = move || state.deleting.set(None);
        view! {
            <div class="fixed inset-0 z-40 bg-scrim dark:bg-black/50" on:click=move |_| close()></div>
            <div
                role="alertdialog"
                aria-modal="true"
                aria-labelledby="files-delete-title"
                class="fixed inset-x-0 bottom-0 z-50 flex max-h-[85vh] flex-col gap-3 overflow-y-auto rounded-t-xl bg-raised p-4 pb-[max(1rem,env(safe-area-inset-bottom))] text-sm shadow-menu ring-1 ring-line sm:inset-x-auto sm:top-1/2 sm:bottom-auto sm:left-1/2 sm:w-[28rem] sm:max-w-[calc(100vw-2rem)] sm:-translate-x-1/2 sm:-translate-y-1/2 sm:rounded-xl"
                data-files-delete
                // A dialog: its keys never reach the listing under it.
                on:keydown=move |event| {
                    event.stop_propagation();
                    if event.key() == "Escape" {
                        close();
                    }
                }
            >
                <p id="files-delete-title" class="font-bold">{title}</p>
                {if failed.is_empty() {
                    view! {
                        <ul class="flex flex-col gap-0.5 text-[0.8125rem]">{names}</ul>
                        {(more > 0).then(|| view! { <p class=NOTE>{format!("and {more} more")}</p> })}
                        <p class="text-muted">"This cannot be undone: nothing goes to a trash."</p>
                    }
                    .into_any()
                } else {
                    view! {
                        <ul class="flex flex-col gap-1 text-[0.8125rem]">
                            {failed.into_iter().map(|(name, error)| view! {
                                <li><span class="font-semibold">{name}</span>": "<span class="text-bad">{error}</span></li>
                            }).collect_view()}
                        </ul>
                    }
                    .into_any()
                }}
                <div class="flex flex-col gap-2 sm:flex-row-reverse">
                    {state.deleting.with_untracked(|deleting| deleting.as_ref().is_some_and(|(_, failed)| failed.is_empty())).then(|| {
                        let names_to_delete = names_to_delete.clone();
                        view! {
                            <button
                                type="button"
                                class=DANGER
                                data-files-delete-confirm
                                disabled=move || busy.get()
                                // Enter must not confirm it: only a click,
                                // or Space once Tab reached it.
                                on:keydown=|event: ev::KeyboardEvent| {
                                    if event.key() == "Enter" {
                                        event.prevent_default();
                                    }
                                }
                                on:click=move |_| {
                                    let names_to_delete = names_to_delete.clone();
                                    busy.set(true);
                                    spawn_local(async move {
                                        let removed = workspace.files_remove(state, names_to_delete).await;
                                        busy.set(false);
                                        match removed {
                                            Ok(failed) if failed.is_empty() => state.deleting.set(None),
                                            Ok(failed) => state.deleting.update(|deleting| {
                                                if let Some((_, kept)) = deleting {
                                                    *kept = failed;
                                                }
                                            }),
                                            Err(error) => {
                                                state.deleting.set(None);
                                                workspace.status.set(error);
                                            }
                                        }
                                    });
                                }
                            >
                                "Delete"
                            </button>
                        }
                    })}
                    <button type="button" class=BUTTON autofocus on:click=move |_| close()>
                        {if state.deleting.with_untracked(|deleting| deleting.as_ref().is_some_and(|(_, failed)| failed.is_empty())) { "Cancel" } else { "Close" }}
                    </button>
                </div>
            </div>
        }
        .into_any()
    }
}

/// The clipboard bar at the foot of the view: what is copied or cut, and
/// Paste here.
pub fn clipboard_bar(workspace: Workspace, state: FilesState) -> impl IntoView {
    move || {
        let Some(clip) = workspace.files_clipboard.get() else {
            return ().into_any();
        };
        let count = clip.names.len();
        let what = if count == 1 {
            clip.names[0].clone()
        } else {
            format!("{count} items")
        };
        let text = format!(
            "{what} {} from {} · {}",
            if clip.cut { "cut" } else { "copied" },
            clip.place.label(),
            clip.folder
        );
        view! {
            <div class="flex shrink-0 items-center gap-2 border-t border-line bg-sunken px-3 py-1.5 text-[0.8125rem]" data-files-clipboard>
                <Glyph icon={if clip.cut { icondata::LuScissors } else { icondata::LuCopy }} class="text-muted" />
                <span class="min-w-0 flex-1 truncate">{text}</span>
                <button type="button" class=BUTTON data-files-paste on:click=move |_| workspace.files_paste(state)>
                    <Glyph icon=icondata::LuClipboardPaste />
                    "Paste here"
                </button>
                <button type="button" class=ICON_BUTTON title="Clear" on:click=move |_| workspace.files_clipboard.set(None)>
                    <Glyph icon=icondata::LuX />
                </button>
            </div>
        }
        .into_any()
    }
}

/// What an operation says of itself.
fn op_text(op: &FilesOp) -> String {
    let count = op.items_total;
    let items = if count == 1 {
        op.from
            .as_ref()
            .map(|from| {
                from.path
                    .rsplit('/')
                    .next()
                    .unwrap_or(&from.path)
                    .to_owned()
            })
            .unwrap_or_else(|| "1 item".to_owned())
    } else {
        format!("{count} items")
    };
    let to = op.to.path.rsplit('/').next().unwrap_or(&op.to.path);
    let machine = op
        .to
        .machine
        .as_ref()
        .map_or_else(|| op.to.runtime.to_string(), ToString::to_string);
    let verb = |running: &'static str, done: &'static str| {
        if op_ended(op) { done } else { running }
    };
    let verb = match op.kind {
        FilesOpKind::Copy => verb("Copying", "Copied"),
        FilesOpKind::Move => verb("Moving", "Moved"),
        FilesOpKind::Upload => verb("Uploading", "Uploaded"),
    };
    let failed = op.failures.len() as u64;
    match op.state {
        FilesOpState::Done if failed > 0 => format!(
            "{verb} {} of {count} items to {machine} {to}",
            count.saturating_sub(failed + op.skipped)
        ),
        FilesOpState::Cancelled => format!("Cancelled: {items} to {machine} {to}"),
        FilesOpState::Failed => format!("Failed: {items} to {machine} {to}"),
        _ => format!("{verb} {items} to {machine} {to}"),
    }
}

/// The operations tray and the conflict dialog, for the whole page.
#[component]
pub(crate) fn FilesOpsView(workspace: Workspace) -> impl IntoView {
    view! {
        <Show when=move || workspace.changes_files()>
            {ops_tray(workspace)}
            {conflict_dialog(workspace)}
        </Show>
    }
}

/// The operations tray, in the view's bottom corner.
pub fn ops_tray(workspace: Workspace) -> impl IntoView {
    move || {
        let ops = workspace.files_ops.get();
        let now = crate::clock::now();
        // Running ones, and those that ended in the last minute.
        let shown = ops
            .into_iter()
            .filter(|op| {
                op.ended_at.is_none_or(|ended| {
                    now.as_second() - ended.as_second() < 60
                        || !op.failures.is_empty() && now.as_second() - ended.as_second() < 600
                })
            })
            .collect::<Vec<_>>();
        if shown.is_empty() {
            return ().into_any();
        }
        let running = shown.iter().filter(|op| !op_ended(op)).count();
        if !workspace.files_tray.get() {
            return view! {
                <button
                    type="button"
                    class="fixed right-4 bottom-4 z-30 inline-flex h-11 items-center gap-2 rounded-full bg-raised px-3 text-[0.8125rem] shadow-menu ring-1 ring-line"
                    data-files-tray-ring
                    on:click=move |_| workspace.files_tray.set(true)
                >
                    <Glyph icon={if running > 0 { icondata::LuLoader } else { icondata::LuCheck }} class={if running > 0 { "animate-spin text-accent" } else { "text-ok" }} />
                    {if running > 0 { format!("{running} running") } else { "Done".to_owned() }}
                </button>
            }
            .into_any();
        }
        view! {
            <div
                class="fixed right-4 bottom-4 z-30 flex max-h-[50vh] w-[min(24rem,calc(100vw-2rem))] flex-col overflow-hidden rounded-xl bg-raised shadow-menu ring-1 ring-line"
                role="region"
                aria-label="File operations"
                data-files-tray
            >
                <div class="flex items-center gap-2 border-b border-line px-3 py-1.5">
                    <span class="flex-1 text-[0.8125rem] font-semibold">{if running > 0 { format!("{running} running") } else { "File operations".to_owned() }}</span>
                    <button type="button" class=ICON_BUTTON title="Close" on:click=move |_| workspace.files_tray.set(false)>
                        <Glyph icon=icondata::LuChevronDown />
                    </button>
                </div>
                <ul class="flex flex-col overflow-y-auto">
                    {shown.into_iter().map(|op| op_row(workspace, op)).collect_view()}
                </ul>
            </div>
        }
        .into_any()
    }
}

fn op_row(workspace: Workspace, op: FilesOp) -> impl IntoView {
    let text = op_text(&op);
    let ended = op_ended(&op);
    let progress = match (op.bytes_total, op.items_total) {
        (Some(total), _) if total > 0 => {
            #[allow(clippy::cast_precision_loss)]
            let share = op.bytes_done as f64 / total as f64;
            Some((
                share.min(1.0),
                format!("{} of {}", human_bytes(op.bytes_done), human_bytes(total)),
            ))
        }
        (_, total) if total > 0 => {
            #[allow(clippy::cast_precision_loss)]
            let share = op.items_done as f64 / total as f64;
            Some((
                share.min(1.0),
                format!(
                    "{} of {total} items · {}",
                    op.items_done,
                    human_bytes(op.bytes_done)
                ),
            ))
        }
        _ => None,
    };
    let id = op.op.clone();
    let folder = op.to.path.clone();
    let runtime = op.to.runtime.clone();
    let machine = op.to.machine.clone();
    let failures = op.failures.clone();
    view! {
        <li class="flex flex-col gap-1 border-b border-line px-3 py-2 last:border-b-0" data-files-op=op.op.clone() data-files-op-state=format!("{:?}", op.state).to_lowercase()>
            <div class="flex items-center gap-2">
                <span class="min-w-0 flex-1 truncate text-[0.8125rem]" title=text.clone()>{text.clone()}</span>
                {if ended {
                    view! {
                        <button type="button" class="rounded px-2 text-xs text-accent hover:bg-hover" on:click=move |_| {
                            let place = machine.as_ref().map_or_else(|| runtime.to_string(), ToString::to_string);
                            workspace.open_files(Some(place), Some(folder.clone()), None);
                        }>
                            "Show"
                        </button>
                    }
                    .into_any()
                } else {
                    view! {
                        <button type="button" class="rounded px-2 text-xs text-muted hover:bg-hover hover:text-fg" data-files-op-cancel on:click=move |_| workspace.files_cancel(id.clone())>
                            "Cancel"
                        </button>
                    }
                    .into_any()
                }}
            </div>
            {(!ended).then(|| progress.clone().map(|(share, label)| view! {
                <div class="h-1 overflow-hidden rounded-full bg-sunken">
                    <div class="h-full rounded-full bg-accent transition-[width]" style=format!("width: {:.1}%", share * 100.0)></div>
                </div>
                <span class="text-[0.6875rem] text-muted tabular-nums">{label}</span>
            }))}
            {(op.state == FilesOpState::Conflict).then(|| view! { <span class="text-[0.6875rem] text-warn">"Waiting on a conflict"</span> })}
            {(!failures.is_empty()).then(|| view! {
                <ul class="text-[0.6875rem] text-bad">
                    {failures.into_iter().take(5).map(|failure| view! {
                        <li class="truncate" title=failure.error.clone()>{format!("{}: {}", failure.item.rsplit('/').next().unwrap_or(&failure.item), failure.error)}</li>
                    }).collect_view()}
                </ul>
            })}
        </li>
    }
}

/// The dialog of the first operation waiting on a conflict.
pub fn conflict_dialog(workspace: Workspace) -> impl IntoView {
    let all = RwSignal::new(false);
    move || {
        let Some(op) = workspace.files_conflict() else {
            return ().into_any();
        };
        let Some(conflict) = op.conflict.clone() else {
            return ().into_any();
        };
        let name = conflict
            .path
            .rsplit('/')
            .next()
            .unwrap_or(&conflict.path)
            .to_owned();
        let folder = conflict
            .path
            .rsplit_once('/')
            .map_or("/", |(folder, _)| folder)
            .to_owned();
        let folder_kind = conflict.kind == FileKind::Folder;
        let answer = move |choice: FilesConflictChoice| {
            let op = op.op.clone();
            move |_| {
                workspace.files_resolve(op.clone(), choice, all.get_untracked());
                all.set(false);
            }
        };
        let now = crate::clock::now();
        let there = RwSignal::new(None::<FileEntry>);
        {
            // What is there now: its size and time.
            let folder = folder.clone();
            let name = name.clone();
            let place = op
                .to
                .machine
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_else(|| op.to.runtime.to_string());
            let places = workspace.files_places();
            let reach = cookie_agent_client_state::files::place_of(&places, &place)
                .cloned()
                .or_else(|| {
                    let machine = op.to.machine.clone()?;
                    Some(cookie_agent_client_state::files::FilesPlace {
                        machine,
                        runtime: Some(op.to.runtime.clone()),
                        unavailable: None,
                        session: None,
                        connect: None,
                    })
                });
            if let Some(reach) = reach {
                spawn_local(async move {
                    if let Ok(listed) = workspace
                        .files_listed(&reach, folder, Some(name.clone()))
                        .await
                    {
                        there.set(listed.entries.into_iter().find(|entry| entry.name == name));
                    }
                });
            }
        }
        view! {
            <div class="fixed inset-0 z-40 bg-scrim dark:bg-black/50"></div>
            <div
                role="alertdialog"
                aria-modal="true"
                aria-labelledby="files-conflict-title"
                class="fixed inset-x-0 bottom-0 z-50 flex max-h-[85vh] flex-col gap-3 overflow-y-auto rounded-t-xl bg-raised p-4 pb-[max(1rem,env(safe-area-inset-bottom))] text-sm shadow-menu ring-1 ring-line sm:inset-x-auto sm:top-1/2 sm:bottom-auto sm:left-1/2 sm:w-[30rem] sm:max-w-[calc(100vw-2rem)] sm:-translate-x-1/2 sm:-translate-y-1/2 sm:rounded-xl"
                data-files-conflict
            >
                <p id="files-conflict-title" class="font-bold">
                    <span class="font-mono">{name.clone()}</span>
                    {format!(" already exists in {folder}")}
                </p>
                <p class="text-muted text-[0.8125rem]">
                    {move || there.get().map(|entry| {
                        let size = if is_folder(&entry) { "a folder".to_owned() } else { entry.size.map(human_bytes).unwrap_or_default() };
                        let when = entry.modified.as_deref().and_then(|modified| modified.parse::<jiff::Timestamp>().ok()).map(|then| format!(", changed {}", relative_time(now, then))).unwrap_or_default();
                        format!("The one there: {size}{when}.")
                    })}
                    {format!(" The new one comes from {}.", conflict.item)}
                </p>
                <label class="flex items-center gap-2 text-[0.8125rem]">
                    <input type="checkbox" prop:checked=move || all.get() on:change=move |event| all.set(event_target_checked(&event)) data-files-conflict-all />
                    "Do this for the rest"
                </label>
                <div class="flex flex-col gap-2 sm:flex-row-reverse sm:flex-wrap">
                    <button type="button" class=super::PRIMARY data-files-conflict-choice="replace" on:click=answer(FilesConflictChoice::Replace)>
                        {if folder_kind { "Merge" } else { "Replace" }}
                    </button>
                    <button type="button" class=BUTTON data-files-conflict-choice="keep_both" on:click=answer(FilesConflictChoice::KeepBoth)>"Keep both"</button>
                    <button type="button" class=BUTTON data-files-conflict-choice="skip" on:click=answer(FilesConflictChoice::Skip)>"Skip"</button>
                </div>
            </div>
        }
        .into_any()
    }
}

/// Checks or unchecks entry `name`.
pub fn toggle_mark(state: FilesState, name: &str) {
    state.marked.update(
        |marked| match marked.iter().position(|marked| marked == name) {
            Some(at) => {
                marked.remove(at);
            }
            None => marked.push(name.to_owned()),
        },
    );
    state.anchor.set(Some(name.to_owned()));
}

/// Checks the entries from the anchor to `name`, in the listing's order.
pub fn mark_range(state: FilesState, name: &str) {
    let Some(Ok(listed)) = state.listing.get_untracked() else {
        return;
    };
    let entries = super::files::sorted(&listed.entries, state.sort.get_untracked());
    let at = |wanted: &str| entries.iter().position(|entry| entry.name == wanted);
    let Some(end) = at(name) else {
        return;
    };
    let start = state
        .anchor
        .get_untracked()
        .and_then(|anchor| at(&anchor))
        .unwrap_or(end);
    let (low, high) = if start <= end {
        (start, end)
    } else {
        (end, start)
    };
    state.marked.set(
        entries[low..=high]
            .iter()
            .map(|entry| entry.name.clone())
            .collect(),
    );
}

/// A row's drag starts: the marked entries when it is one of them, else
/// the row alone.
pub fn start_drag(workspace: Workspace, state: FilesState, event: &ev::DragEvent, name: &str) {
    let names = Workspace::files_targets(state, Some(name));
    let (Some(place), Some(folder)) = (workspace.files_place_of(state), state.path.get_untracked())
    else {
        return;
    };
    if let Some(transfer) = event.data_transfer() {
        let _ = transfer.set_data("text/plain", &join(&folder, name));
        transfer.set_effect_allowed("copyMove");
    }
    workspace
        .files_drag
        .set(Some(crate::workspace::files_manage::FilesClip {
            place,
            folder,
            names,
            cut: false,
        }));
}

/// Whether a drag over the listing can be dropped: rows of a listing, or
/// files from the computer.
pub fn accepts_drop(workspace: Workspace, event: &ev::DragEvent) -> bool {
    if !workspace.changes_files() {
        return false;
    }
    if workspace.files_drag.with_untracked(Option::is_some) {
        return true;
    }
    event.data_transfer().is_some_and(|transfer| {
        let types = transfer.types();
        (0..types.length()).any(|index| types.get(index).as_string().as_deref() == Some("Files"))
    })
}

/// A drop on the folder shown (`into` `None`) or on folder row `into`:
/// rows dragged move within one place and copy between places (Ctrl or
/// Alt copies), files from the computer upload.
pub fn drop_into(
    workspace: Workspace,
    state: FilesState,
    event: &ev::DragEvent,
    into: Option<String>,
) {
    state.drop_target.set(None);
    let (Some(place), Some(shown)) = (workspace.files_place_of(state), state.path.get_untracked())
    else {
        return;
    };
    let folder = into
        .as_ref()
        .map_or_else(|| shown.clone(), |name| join(&shown, name));
    if let Some(drag) = workspace.files_drag.get_untracked() {
        workspace.files_drag.set(None);
        let same = crate::workspace::files_manage::same_files(&drag.place, &place);
        let paths = drag
            .names
            .iter()
            .map(|name| join(&drag.folder, name))
            .collect::<Vec<_>>();
        if same
            && (drag.folder == folder
                || paths
                    .iter()
                    .any(|path| folder == *path || folder.starts_with(&format!("{path}/"))))
        {
            // Onto itself, or where it already is.
            return;
        }
        let copying = !same || event.ctrl_key() || event.alt_key() || event.meta_key();
        workspace.files_transfer(drag.place, paths, place, folder, !copying);
        state.marked.set(Vec::new());
        return;
    }
    let Some(transfer) = event.data_transfer() else {
        return;
    };
    spawn_local(async move {
        let files = crate::workspace::files_manage::dropped_files(&transfer).await;
        workspace.files_upload(state, Some(folder), files);
    });
}

/// The listing's drop area for the folder shown: its outline names the
/// folder.
pub fn drop_note(state: FilesState) -> impl IntoView {
    move || {
        (state.drop_target.get().as_deref() == Some("")).then(|| {
            let shown = state
                .listing
                .get()
                .and_then(Result::ok)
                .map(|listing| display_path(&listing.path, listing.home.as_deref()))
                .unwrap_or_default();
            view! {
                <div class="pointer-events-none absolute inset-1 z-10 flex items-end justify-center rounded-lg ring-2 ring-accent ring-inset" data-files-drop-outline>
                    <span class="mb-3 rounded-full bg-accent px-3 py-1 text-xs font-semibold text-on-accent">{format!("Drop to put it in {shown}")}</span>
                </div>
            }
        })
    }
}

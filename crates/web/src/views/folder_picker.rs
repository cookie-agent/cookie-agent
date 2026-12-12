//! The workspace picker (`docs/site/specs/file-browsing.md` section 7.5): a
//! folder button beside a runtime's workspace field opens the runtime's
//! folders, from the path in the field, and the chosen folder goes back
//! into the field. *New folder* makes one where the picker is.

use crate::modal::popover;
use cookie_agent_client_state::{
    files::{FilesPlace, breadcrumbs, join},
    paths::display_path,
};
use cookie_agent_protocol::{
    FileEntryKind, FileKind, FileMark, FilesListResult, MachineName, RuntimeId,
};
use leptos::{prelude::*, task::spawn_local};

use super::{BUTTON, ERROR, ICON_BUTTON, NOTE, PRIMARY, loading};
use wasm_bindgen::JsCast as _;

/// The picker's width on a desktop, in CSS pixels (`sm:w-[28rem]`).
const PICKER_WIDTH: f64 = 448.0;
/// The room below its button that opens it downward.
const PICKER_ROOM: f64 = 400.0;
use crate::{icons::Glyph, workspace::Workspace};

/// Whether runtime `runtime_id` is connected and can be browsed.
pub fn browses(workspace: Workspace, runtime_id: &RuntimeId) -> bool {
    workspace.has_files.get()
        && workspace.machines.with(|machines| {
            machines
                .as_ref()
                .and_then(|machines| machines.as_ref().ok())
                .is_some_and(|machines| {
                    machines.machines.iter().any(|machine| {
                        machine
                            .connected
                            .iter()
                            .any(|runtime| &runtime.runtime_id == runtime_id && runtime.browse)
                    })
                })
        })
}

/// The folder button: opens the picker on `runtime_id`, starting at what
/// `start` gives when it opens, and puts the folder chosen into `pick`.
pub fn folder_button(
    workspace: Workspace,
    runtime_id: RuntimeId,
    start: impl Fn() -> String + Send + Sync + 'static,
    pick: Callback<String>,
) -> impl IntoView {
    let open = RwSignal::new(false);
    // The picker's place on a desktop, as an inline style.
    let anchor = RwSignal::new(String::new());
    let start = std::sync::Arc::new(start);
    // Whether the runtime browses is in `machine.list`, which the new
    // session's panel does not read itself.
    Effect::new(move |_| {
        if workspace.has_files.get() && workspace.machines.with_untracked(Option::is_none) {
            workspace.poll_runtimes();
        }
    });
    let shown = {
        let runtime_id = runtime_id.clone();
        move || browses(workspace, &runtime_id)
    };
    view! {
        <Show when=shown>
            <span class="relative inline-flex">
                <button
                    type="button"
                    class=ICON_BUTTON
                    aria-label="Browse for a folder"
                    title="Browse for a folder"
                    aria-expanded=move || open.get().to_string()
                    data-folder-button
                    on:click=move |event: leptos::ev::MouseEvent| {
                        if open.get_untracked() {
                            open.set(false);
                            return;
                        }
                        // Where it opens: under the button, or over it when
                        // the window has no room below.
                        if let Some(button) = event
                            .current_target()
                            .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
                        {
                            let rect = button.get_bounding_client_rect();
                            let height = web_sys::window()
                                .and_then(|window| window.inner_height().ok())
                                .and_then(|height| height.as_f64())
                                .unwrap_or(800.0);
                            let width = web_sys::window()
                                .and_then(|window| window.inner_width().ok())
                                .and_then(|width| width.as_f64())
                                .unwrap_or(1200.0);
                            let left = (rect.right() - PICKER_WIDTH).clamp(8.0, (width - PICKER_WIDTH - 8.0).max(8.0));
                            let below = height - rect.bottom();
                            anchor.set(if below >= PICKER_ROOM || below >= rect.top() {
                                format!("left:{left:.0}px;top:{:.0}px", rect.bottom() + 4.0)
                            } else {
                                format!("left:{left:.0}px;bottom:{:.0}px", height - rect.top() + 4.0)
                            });
                        }
                        open.set(true);
                    }
                >
                    <Glyph icon=icondata::LuFolderOpen />
                </button>
                {
                    let runtime_id = runtime_id.clone();
                    let start = std::sync::Arc::clone(&start);
                    move || {
                        open.get().then(|| {
                            folder_picker(workspace, runtime_id.clone(), start(), pick, open, anchor)
                        })
                    }
                }
            </span>
        </Show>
    }
}

/// The picker, open below its field.
fn folder_picker(
    workspace: Workspace,
    runtime_id: RuntimeId,
    start: String,
    pick: Callback<String>,
    open: RwSignal<bool>,
    anchor: RwSignal<String>,
) -> impl IntoView {
    let place = FilesPlace {
        machine: MachineName::new(runtime_id.as_str())
            .unwrap_or_else(|_| MachineName::new("machine").expect("a valid machine name")),
        runtime: Some(runtime_id),
        unavailable: None,
        session: None,
        connect: None,
    };
    let listing = RwSignal::new(None::<Result<FilesListResult, String>>);
    let hidden = RwSignal::new(false);
    // The New folder row: its name, and why it was refused.
    let new_folder = RwSignal::new(None::<(String, Option<String>)>);
    let place_value = StoredValue::new(place);
    let read = StoredValue::new(0_u64);
    let list = move |path: String, climbing: bool| {
        let generation = read.with_value(|read| read + 1);
        read.set_value(generation);
        let place = place_value.get_value();
        spawn_local(async move {
            let mut path = path;
            loop {
                let result = workspace
                    .files_folders(&place, path.clone(), hidden.get_untracked())
                    .await;
                if read.get_value() != generation {
                    return;
                }
                // A path that does not exist yet starts at the nearest
                // folder above it that does.
                if climbing
                    && result.is_err()
                    && let Some((parent, _)) = path.trim_end_matches('/').rsplit_once('/')
                    && !parent.is_empty()
                    && parent != "~"
                {
                    path = parent.to_owned();
                    continue;
                }
                listing.set(Some(result));
                return;
            }
        });
    };
    list(
        if start.trim().is_empty() {
            "~".to_owned()
        } else {
            start.trim().to_owned()
        },
        true,
    );
    let current = move || {
        listing.with(|listing| {
            listing.as_ref().and_then(|listing| {
                listing
                    .as_ref()
                    .ok()
                    .map(|listed| (listed.path.clone(), listed.home.clone()))
            })
        })
    };
    let choose = move |path: String| {
        let home = current().and_then(|(_, home)| home);
        pick.run(display_path(&path, home.as_deref()));
        open.set(false);
    };
    let make = move |name: String| {
        let name = name.trim().to_owned();
        if name.is_empty() {
            new_folder.set(None);
            return;
        }
        if name == "." || name == ".." || name.contains('/') || name.contains('\\') {
            new_folder.set(Some((
                name,
                Some(
                    "A folder name is one part of a path: no “/”, and not “.” or “..”.".to_owned(),
                ),
            )));
            return;
        }
        let Some((folder, _)) = current() else {
            return;
        };
        let place = place_value.get_value();
        spawn_local(async move {
            match workspace.files_mkdir(&place, join(&folder, &name)).await {
                Ok(made) => {
                    new_folder.set(None);
                    list(made, false);
                }
                Err(error) => new_folder.set(Some((name, Some(error)))),
            }
        });
    };
    let body = move || match listing.get() {
        None => loading("Reading the folders…").into_any(),
        Some(Err(error)) => view! { <p class=format!("m-2 {ERROR}")>{error}</p> }.into_any(),
        Some(Ok(listed)) => {
            let files = listed.total.saturating_sub(listed.entries.len() as u64);
            let folder = listed.path.clone();
            let rows = listed
                .entries
                .into_iter()
                .filter(|entry| {
                    entry.kind == FileEntryKind::Folder
                        || (entry.kind == FileEntryKind::Link && entry.target_kind == Some(FileKind::Folder))
                })
                .map(|entry| {
                    let path = join(&folder, &entry.name);
                    let used = path.clone();
                    let marks = entry
                        .marks
                        .iter()
                        .map(|mark| match mark {
                            FileMark::Git => view! { <span class="rounded bg-sunken px-1.5 text-[0.6875rem] text-warn">"git"</span> },
                            FileMark::Agents => view! { <span class="rounded bg-sunken px-1.5 text-[0.6875rem] text-muted">"AGENTS.md"</span> },
                        })
                        .collect_view();
                    view! {
                        <div class="group flex min-h-9 items-center gap-2 rounded-md px-2 hover:bg-hover">
                            <button
                                type="button"
                                class="flex min-w-0 flex-1 items-center gap-2 py-1.5 text-left text-[0.8125rem]"
                                data-folder-entry=entry.name.clone()
                                on:click=move |_| list(path.clone(), false)
                            >
                                <Glyph icon=icondata::LuFolder class="shrink-0 text-accent" />
                                <span class="truncate">{entry.name.clone()}</span>
                            </button>
                            {marks}
                            <button
                                type="button"
                                class="rounded-md bg-accent-soft px-2 py-0.5 text-xs font-semibold text-accent opacity-100 lg:opacity-0 lg:group-hover:opacity-100"
                                data-folder-use=entry.name.clone()
                                on:click=move |_| choose(used.clone())
                            >
                                "Use"
                            </button>
                        </div>
                    }
                })
                .collect_view();
            view! {
                {move || new_folder.get().map(|(name, error)| view! {
                    <div class="flex flex-col gap-1 rounded-md bg-sel px-2 py-1.5">
                        <span class="flex items-center gap-2">
                            <Glyph icon=icondata::LuFolderPlus class="shrink-0 text-accent" />
                            <input
                                type="text"
                                class="min-w-0 flex-1 rounded-md bg-surface px-2 py-1 text-[0.8125rem] shadow-[inset_0_0_0_1px_var(--color-accent)] outline-none"
                                placeholder="Folder name"
                                value=name
                                autofocus
                                spellcheck="false"
                                data-folder-new-name
                                on:keydown=move |event: leptos::ev::KeyboardEvent| match event.key().as_str() {
                                    "Enter" => make(event_target_value(&event)),
                                    "Escape" => new_folder.set(None),
                                    _ => {}
                                }
                            />
                        </span>
                        {match error {
                            Some(error) => view! { <span class="pl-6 text-xs text-bad">{error}</span> }.into_any(),
                            None => view! { <span class=format!("pl-6 {NOTE}")>"Enter makes it here and opens it · Esc cancels"</span> }.into_any(),
                        }}
                    </div>
                })}
                {rows}
                {(files > 0).then(|| view! {
                    <p class=format!("px-2 py-1 {NOTE}")>{if files == 1 { "and 1 file".to_owned() } else { format!("and {files} files") }}</p>
                })}
            }
            .into_any()
        }
    };
    let crumbs = move || {
        let Some((path, home)) = current() else {
            return ().into_any();
        };
        let crumbs = breadcrumbs(&path, home.as_deref());
        // `/` is its own separator.
        let root = crumbs.first().is_some_and(|(label, _)| label == "/");
        crumbs
            .into_iter()
            .enumerate()
            .map(|(index, (label, folder))| {
                view! {
                    {(index > 1 || (index == 1 && !root)).then(|| view! { <span class="text-faint">"/"</span> })}
                    <button
                        type="button"
                        class="shrink-0 rounded px-1 text-[0.8125rem] text-fg-2 hover:bg-hover"
                        on:click=move |_| list(folder.clone(), false)
                    >
                        {label}
                    </button>
                }
            })
            .collect_view()
            .into_any()
    };
    let shown_path = move || {
        current()
            .map(|(path, home)| display_path(&path, home.as_deref()))
            .unwrap_or_default()
    };
    view! {
        <div
            class="fixed inset-x-0 bottom-0 z-50 flex max-h-[70vh] flex-col overflow-hidden rounded-t-2xl bg-raised shadow-[0_16px_40px_-8px_rgb(0_0_0/0.35),0_0_0_1px_var(--color-line)] sm:inset-x-auto sm:bottom-auto sm:max-h-[min(24rem,60vh)] sm:w-[28rem] sm:rounded-xl"
            // A phone shows it as a sheet at the foot of the screen.
            style=move || if workspace.narrow.get() { String::new() } else { anchor.get() }
            role="dialog"
            use:popover
            aria-label="Choose a folder"
            data-folder-picker
            on:keydown=move |event: leptos::ev::KeyboardEvent| {
                if event.key() == "Escape" && new_folder.with_untracked(Option::is_none) {
                    open.set(false);
                }
            }
        >
            <div class="flex shrink-0 items-center gap-1 border-b border-line p-2">
                <div class="flex min-h-9 min-w-0 flex-1 items-center gap-0.5 overflow-hidden rounded-lg px-1.5 shadow-[inset_0_0_0_1px_var(--color-line-2)]">
                    {crumbs}
                </div>
                <button
                    type="button"
                    class=ICON_BUTTON
                    title=move || if hidden.get() { "Hide hidden folders" } else { "Show hidden folders" }
                    aria-pressed=move || hidden.get().to_string()
                    on:click=move |_| {
                        hidden.update(|hidden| *hidden = !*hidden);
                        if let Some((path, _)) = current() {
                            list(path, false);
                        }
                    }
                >
                    {move || if hidden.get() {
                        view! { <Glyph icon=icondata::LuEye /> }.into_any()
                    } else {
                        view! { <Glyph icon=icondata::LuEyeOff /> }.into_any()
                    }}
                </button>
            </div>
            <div class="min-h-0 flex-1 overflow-y-auto p-1">{body}</div>
            <div class="flex shrink-0 items-center gap-2 border-t border-line bg-surface-2 px-2 py-2">
                <button
                    type="button"
                    class=format!("{BUTTON} px-2")
                    data-folder-new
                    on:click=move |_| new_folder.set(Some((String::new(), None)))
                >
                    <Glyph icon=icondata::LuFolderPlus />
                    "New folder"
                </button>
                <code class="min-w-0 flex-1 truncate font-mono text-xs text-fg-2">{shown_path}</code>
                <button type="button" class=BUTTON on:click=move |_| open.set(false)>"Cancel"</button>
                <button
                    type="button"
                    class=PRIMARY
                    data-folder-use-here
                    on:click=move |_| {
                        if let Some((path, _)) = current() {
                            choose(path);
                        }
                    }
                >
                    "Use this folder"
                </button>
            </div>
        </div>
    }
}

//! The Files view's editor (`docs/site/specs/file-browsing.md` section
//! 7.6): Edit on a text file, Save (`Ctrl+S`) and Cancel, a Markdown
//! file's Preview, and what a save that finds the file changed on disk
//! offers: Reload, Compare, and Overwrite. What it calls is
//! `crate::workspace::files_edit`.

use cookie_agent_client_state::files::Preview;
use cookie_agent_protocol::{FILES_WRITE_MAX_BYTES, FileEntry};
use leptos::prelude::*;

use super::{BUTTON, ICON_BUTTON, PRIMARY};
use crate::{
    icons::Glyph,
    render::escape,
    workspace::{
        FilesState, Workspace,
        files_edit::{CompareRow, compare_lines},
    },
};

/// Whether `entry` opens in the editor, or why not.
pub fn editable(entry: &FileEntry) -> Result<(), &'static str> {
    if entry.size.is_some_and(|size| size > FILES_WRITE_MAX_BYTES) {
        return Err("Larger than the 8 MiB the editor opens");
    }
    match Preview::of_name(&entry.name) {
        Preview::Text | Preview::Markdown | Preview::Unknown | Preview::Page => Ok(()),
        _ => Err("Not a text file"),
    }
}

/// The file's extension, which picks the editor's language.
fn extension(name: &str) -> String {
    name.rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default()
}

/// The preview header's Edit, while the file is not being edited.
pub fn edit_button(workspace: Workspace, state: FilesState, entry: FileEntry) -> impl IntoView {
    if !workspace.changes_files() {
        return ().into_any();
    }
    let allowed = editable(&entry);
    let name = entry.name.clone();
    view! {
        <button
            type="button"
            class=ICON_BUTTON
            title=match allowed { Ok(()) => "Edit (E)".to_owned(), Err(reason) => format!("Edit: {reason}") }
            disabled=allowed.is_err()
            data-files-edit
            on:click=move |_| workspace.files_edit(state, name.clone())
        >
            <Glyph icon=icondata::LuPencil />
        </button>
    }
    .into_any()
}

/// Cancels editing, asking first when there are changes.
pub fn cancel(state: FilesState) {
    Workspace::files_leave(state);
}

/// The header's buttons while editing: Preview for Markdown, Save, Cancel.
pub fn edit_actions(workspace: Workspace, state: FilesState) -> impl IntoView {
    let markdown = move || {
        state.editing.with(|edit| {
            edit.as_ref()
                .is_some_and(|edit| Preview::of_name(&edit.name) == Preview::Markdown)
        })
    };
    let saving = move || {
        state
            .editing
            .with(|edit| edit.as_ref().is_some_and(|edit| edit.saving))
    };
    view! {
        <Show when=markdown>
            <button
                type="button"
                class=BUTTON
                aria-pressed=move || state.editing.with(|edit| edit.as_ref().is_some_and(|edit| edit.previewing)).to_string()
                on:click=move |_| state.editing.update(|edit| {
                    if let Some(edit) = edit {
                        edit.previewing = !edit.previewing;
                    }
                })
            >
                {move || if state.editing.with(|edit| edit.as_ref().is_some_and(|edit| edit.previewing)) { "Edit" } else { "Preview" }}
            </button>
        </Show>
        <button type="button" class=BUTTON data-files-edit-cancel on:click=move |_| cancel(state)>"Cancel"</button>
        <button
            type="button"
            class=PRIMARY
            disabled=saving
            data-files-edit-save
            title="Save (Ctrl+S)"
            on:click=move |_| workspace.files_save(state, None)
        >
            {move || if saving() { "Saving…" } else { "Save" }}
        </button>
    }
}

/// The editor in the preview's place: the conflict a save found, and the
/// text, its rendering, or the comparison with the file on disk.
pub fn edit_body(workspace: Workspace, state: FilesState) -> impl IntoView {
    let conflict = move || {
        state
            .editing
            .with(|edit| edit.as_ref().and_then(|edit| edit.conflict.clone()))
    };
    let comparing = move || {
        state
            .editing
            .with(|edit| edit.as_ref().and_then(|edit| edit.compare.clone()))
    };
    let previewing = move || {
        state
            .editing
            .with(|edit| edit.as_ref().is_some_and(|edit| edit.previewing))
    };
    let language = state
        .editing
        .with_untracked(|edit| edit.as_ref().map(|edit| extension(&edit.name)))
        .unwrap_or_default();
    view! {
        {move || conflict().map(|now| {
            let over = now.clone();
            view! {
                <div class="flex flex-wrap items-center gap-2 border-b border-line bg-warn-soft px-3 py-2 text-[0.8125rem]" role="alert" data-files-edit-conflict>
                    <span class="min-w-0 flex-1">"This file changed on disk since you opened it."</span>
                    <button type="button" class=BUTTON data-files-edit-reload on:click=move |_| workspace.files_reload(state)>"Reload"</button>
                    <button type="button" class=BUTTON data-files-edit-compare on:click=move |_| workspace.files_compare(state)>"Compare"</button>
                    <button type="button" class=BUTTON data-files-edit-overwrite on:click=move |_| workspace.files_save(state, Some(over.clone()))>"Overwrite"</button>
                </div>
            }
        })}
        {move || match (comparing(), previewing()) {
            (Some(disk), _) => compare_view(state, &disk).into_any(),
            (None, true) => {
                let html = crate::render::markdown::markdown_html(&state.edit_text.get());
                view! { <div class="min-h-0 flex-1 overflow-auto p-4 prose-sm" inner_html=html data-files-edit-preview></div> }.into_any()
            }
            (None, false) => ().into_any(),
        }}
        <div class="flex min-h-0 flex-1 flex-col" class:hidden=move || comparing().is_some() || previewing()>
            <crate::code_editor::CodeArea
                id="files-edit-text"
                text=state.edit_text
                on_input=Callback::new(move |text| state.edit_text.set(text))
                on_save=Callback::new(move |()| workspace.files_save(state, None))
                language=language
                line_numbers=true
                class="min-h-0 w-full flex-1 resize-none bg-surface p-3 font-mono text-[0.8125rem] leading-relaxed outline-none"
                frame="min-h-0 w-full flex-1 overflow-hidden"
            />
        </div>
    }
}

/// The file on disk beside the editor's text, line by line.
fn compare_view(state: FilesState, disk: &str) -> impl IntoView {
    let rows = compare_lines(disk, &state.edit_text.get_untracked());
    let cell = |line: &Option<String>, other: bool| match line {
        Some(line) => format!(
            "<td class=\"whitespace-pre-wrap break-all px-2 {}\">{}</td>",
            if other { "" } else { "bg-hover" },
            escape(line)
        ),
        None => "<td class=\"bg-sunken\"></td>".to_owned(),
    };
    let body = rows
        .iter()
        .map(|CompareRow { disk, mine }| {
            let same = disk.is_some() && disk == mine;
            let (left, right) = if same {
                (cell(disk, true), cell(mine, true))
            } else {
                (
                    disk.as_ref().map_or_else(
                        || "<td class=\"bg-sunken\"></td>".to_owned(),
                        |line| format!("<td class=\"whitespace-pre-wrap break-all bg-bad-soft px-2\">{}</td>", escape(line)),
                    ),
                    mine.as_ref().map_or_else(
                        || "<td class=\"bg-sunken\"></td>".to_owned(),
                        |line| format!("<td class=\"whitespace-pre-wrap break-all bg-ok-soft px-2\">{}</td>", escape(line)),
                    ),
                )
            };
            format!("<tr>{left}{right}</tr>")
        })
        .collect::<String>();
    let html = format!(
        "<table class=\"w-full table-fixed border-collapse font-mono text-[0.75rem] leading-relaxed\"><thead><tr><th class=\"sticky top-0 bg-raised px-2 py-1 text-left font-sans\">On disk</th><th class=\"sticky top-0 bg-raised px-2 py-1 text-left font-sans\">Yours</th></tr></thead><tbody>{body}</tbody></table>"
    );
    view! {
        <div class="flex items-center gap-2 border-b border-line px-3 py-1.5 text-[0.8125rem]">
            <span class="flex-1 text-muted">"Red is on disk only, green in yours only."</span>
            <button type="button" class=BUTTON on:click=move |_| state.editing.update(|edit| {
                if let Some(edit) = edit {
                    edit.compare = None;
                }
            })>
                "Back to editing"
            </button>
        </div>
        <div class="min-h-0 flex-1 overflow-auto" inner_html=html data-files-edit-compare-view></div>
    }
}

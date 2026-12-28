//! A model menu, for a cookie agent's models and an ACP agent's alike
//! (`docs/site/specs/web-polish.md`, P4, changed 2026-11-16): a search
//! field, the models in a list of their own that scrolls (grouped by
//! provider when there are several), and a foot pinned under it (the effort
//! control, and an ACP agent's other options).

use std::collections::HashMap;

use cookie_agent_client_state::model_menu::{match_range, matches, provider_groups};
use leptos::{ev, html, prelude::*};
use wasm_bindgen::JsCast as _;

use super::{NOTE, ROW};
use crate::{icons::Glyph, workspace::Workspace};

/// One model of the menu.
#[derive(Clone, PartialEq)]
pub(super) struct MenuModel {
    /// Its ID: the `provider/model` key, or the ACP option's value.
    pub id: String,
    pub name: String,
    /// The provider it is grouped under; empty for an ACP agent's.
    pub provider: String,
    pub description: Option<String>,
    pub chosen: bool,
}

enum Highlight {
    None,
    Row(String),
    // Don't let Enter silently choose a different model after refresh
    // removed the one the user reached. The next arrow or query starts over.
    Removed,
}

/// A model's name with the part the search matched marked.
fn marked_name(name: &str, query: &str) -> AnyView {
    match match_range(name, query) {
        Some((from, to)) => view! {
            {name[..from].to_owned()}
            <mark class="rounded-[0.2rem] bg-accent-soft px-px text-inherit">{name[from..to].to_owned()}</mark>
            {name[to..].to_owned()}
        }
        .into_any(),
        None => name.to_owned().into_any(),
    }
}

/// The menu of `models`, `acp` saying whose they are, with `foot` pinned
/// under the list. The search field and keyed rows outlive catalog updates.
/// Typing filters the list; ↑ and ↓ move through it and Enter chooses.
pub(super) fn model_menu(
    workspace: Workspace,
    models: Signal<Vec<MenuModel>>,
    pick: Callback<String>,
    acp: bool,
    foot: Option<AnyView>,
) -> impl IntoView {
    let query = RwSignal::new(String::new());
    // Identity, not position: another client's refresh may insert, move or
    // remove models while the menu is open.
    let active = RwSignal::new(Highlight::None);
    let field = NodeRef::<html::Input>::new();
    let list = NodeRef::<html::Div>::new();
    let index = Memo::new(move |_| {
        models.with(|models| {
            models
                .iter()
                .map(|model| (model.id.clone(), model.clone()))
                .collect::<HashMap<_, _>>()
        })
    });
    let groups = Memo::new(move |_| {
        let query = query.get();
        let models = models.with(|models| {
            models
                .iter()
                .filter(|model| {
                    matches(
                        &query,
                        &[
                            &model.name,
                            &model.provider,
                            &model.id,
                            model.description.as_deref().unwrap_or_default(),
                        ],
                    )
                })
                .cloned()
                .collect::<Vec<_>>()
        });
        provider_groups(models, |model| model.provider.clone())
    });
    let visible_ids = Memo::new(move |_| {
        groups.with(|groups| {
            groups
                .iter()
                .flat_map(|(_, models)| models.iter().map(|model| model.id.clone()))
                .collect::<Vec<_>>()
        })
    });
    Effect::new(move |_| {
        visible_ids.with(|ids| {
            if active
                .with_untracked(|active| matches!(active, Highlight::Row(id) if !ids.contains(id)))
            {
                active.set(Highlight::Removed);
            }
        });
    });
    // On a desktop the field takes the keys at once; a phone's keyboard
    // would cover the list, so there it waits for a tap. The list opens
    // at the current model.
    let narrow = workspace.narrow.get_untracked();
    Effect::new(move |_| {
        if let Some(field) = field.get()
            && !narrow
        {
            let _ = field.focus();
        }
        crate::browser::reveal("[data-model-menu] [aria-current=true]");
    });
    let keydown = move |event: ev::KeyboardEvent| {
        visible_ids.with_untracked(|ids| {
            let (current, initially) = active.with_untracked(|active| match active {
                Highlight::None => (None, true),
                Highlight::Row(id) => (ids.iter().position(|row| row == id), false),
                Highlight::Removed => (None, false),
            });
            match event.key().as_str() {
                "ArrowDown" | "ArrowUp" if !ids.is_empty() => {
                    event.prevent_default();
                    let last = ids.len() - 1;
                    let next = match (current, event.key().as_str()) {
                        (None, "ArrowDown") => 0,
                        (None, _) => last,
                        (Some(at), "ArrowDown") => (at + 1).min(last),
                        (Some(at), _) => at.saturating_sub(1),
                    };
                    active.set(Highlight::Row(ids[next].clone()));
                    crate::browser::reveal("[data-model-menu] [data-active=true]");
                }
                "Enter" => {
                    event.prevent_default();
                    if let Some(id) = current
                        .or_else(|| initially.then_some(0))
                        .and_then(|at| ids.get(at))
                    {
                        pick.run(id.clone());
                    }
                }
                _ => {}
            }
        });
    };
    // Flatten provider headings and model IDs into one keyed list, so a
    // change from one group to many doesn't recreate existing model rows.
    let entries = Memo::new(move |_| {
        groups.with(|groups| {
            groups
                .iter()
                .flat_map(|(provider, rows)| {
                    provider
                        .iter()
                        .map(|name| (true, name.clone()))
                        .chain(rows.iter().map(|row| (false, row.id.clone())))
                })
                .collect::<Vec<_>>()
        })
    });
    let items = move || {
        let entries = entries.get();
        // The browser may blur a focused row when the keyed list moves it.
        // Restore focus to that row (or to search if it left the list),
        // but never steal it from anything the user focused meanwhile.
        let document = document();
        if let Some(focused) = document
            .active_element()
            .and_then(|element| element.dyn_into::<web_sys::HtmlElement>().ok())
            && list
                .get_untracked()
                .is_some_and(|list| list.contains(Some(&focused)))
        {
            request_animation_frame(move || {
                if document.active_element() == document.body().map(|body| body.unchecked_into()) {
                    if focused.is_connected() {
                        let _ = focused.focus();
                    } else if let Some(field) = field.try_get_untracked().flatten() {
                        let _ = field.focus();
                    }
                }
            });
        }
        entries
    };
    let search = view! {
            <label class="mx-1 mb-1 flex min-h-11 min-w-0 flex-1 items-center gap-2 rounded-lg bg-surface px-2.5 shadow-[inset_0_0_0_1px_var(--color-line-2)] focus-within:shadow-[inset_0_0_0_1px_var(--color-accent),0_0_0_3px_var(--color-accent-soft)] lg:min-h-9">
                <Glyph icon=icondata::LuSearch class="shrink-0 text-muted" />
                <input
                    type="search"
                    node_ref=field
                    class="min-h-11 min-w-0 flex-1 bg-transparent text-sm placeholder:text-muted focus:outline-none lg:min-h-9"
                    placeholder=move || format!("Search {} models", models.with(Vec::len))
                    aria-label="Search the models"
                    data-model-search
                    prop:value=move || query.get()
                    on:input=move |event| {
                        query.set(event_target_value(&event));
                        active.set(Highlight::None);
                    }
                    on:keydown=keydown
                />
            </label>
    }.into_any();
    let header = if acp {
        search
    } else {
        super::manage::refresh_models(workspace, Some(search)).into_any()
    };
    view! {
        <div class="flex min-h-0 flex-col" data-model-menu>
            {header}
            <div node_ref=list class="flex max-h-[min(24rem,45vh)] flex-col gap-0.5 overflow-y-auto overscroll-contain px-0.5" data-model-list>
                <Show when=move || visible_ids.with(Vec::is_empty)>
                    <p class=format!("px-3 py-4 text-center {NOTE}") data-model-none>
                        {move || {
                            if models.with(Vec::is_empty) && !acp {
                                "No model is available. Connect a provider in Settings › Providers.".into()
                            } else {
                                format!("No model matches “{}”.", query.get().trim())
                            }
                        }}
                    </p>
                </Show>
                <For each=items key=Clone::clone let:entry>
                    {if entry.0 {
                        view! {
                            <span class="flex items-center gap-1.5 px-3 pt-2.5 pb-0.5 text-[0.6875rem] font-semibold tracking-wide text-muted uppercase" data-model-group>
                                {crate::brands::provider(&entry.1).map(|mark| view! { <Glyph icon=mark class="text-xs" /> })}
                                {entry.1}
                            </span>
                        }.into_any()
                    } else {
                        model_row(index, query, active, pick, acp, entry.1).into_any()
                    }}
                </For>
            </div>
            {foot.map(|foot| view! {
                <div class="mt-1 border-t border-line px-1 pt-2 pb-1 empty:hidden" data-model-foot>{foot}</div>
            })}
        </div>
    }
}

/// A row's contents can change without recreating the button that holds focus.
fn model_row(
    index: Memo<HashMap<String, MenuModel>>,
    query: RwSignal<String>,
    active: RwSignal<Highlight>,
    pick: Callback<String>,
    acp: bool,
    id: String,
) -> impl IntoView {
    let id = StoredValue::new(id);
    let model = Memo::new(move |_| index.with(|index| id.with_value(|id| index.get(id).cloned())));
    let chosen = move || model.with(|model| model.as_ref().is_some_and(|model| model.chosen));
    let highlighted = move || {
        active.with(
            |active| matches!(active, Highlight::Row(active) if id.with_value(|id| id == active)),
        )
    };
    view! {
        <button
            type="button"
            class=ROW
            class:bg-sel=chosen
            class:bg-hover=move || highlighted() && !chosen()
            aria-current=move || chosen().to_string()
            data-active=move || highlighted().to_string()
            title=id.get_value()
            data-model=(!acp).then(|| id.get_value())
            data-acp-model=acp.then(|| id.get_value())
            on:click=move |_| pick.run(id.get_value())
        >
            <span class="flex w-full items-center gap-2">
                <span class="min-w-0 flex-1 truncate text-sm font-semibold">
                    {move || model.with(|model| model.as_ref().map(|model| marked_name(&model.name, &query.get())))}
                </span>
                <Show when=chosen>
                    <Glyph icon=icondata::LuCheck class="text-accent" />
                    <span class="sr-only">"(current)"</span>
                </Show>
            </span>
            {move || model.with(|model| model.as_ref().and_then(|model| model.description.clone()))
                .map(|description| view! { <span class=NOTE>{description}</span> })}
        </button>
    }
}

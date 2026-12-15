//! An archived session's page (`docs/site/specs/large-sessions.md` section
//! 3.4), in place of its conversation: its title, agent, when it was
//! archived, its final result, and one button, Unarchive. There is no
//! transcript, composer or read-only view: what an archive holds is read
//! once it is unarchived.

use cookie_agent_client_state::format::relative_time;
use leptos::prelude::*;

use super::{ERROR, NOTE, PRIMARY, shell::SidebarButton};
use crate::{
    icons::Glyph,
    workspace::{ArchivedPage, Workspace},
};

/// The open session's Archived page.
#[component]
pub(super) fn ArchivedView(workspace: Workspace) -> impl IntoView {
    let page = Memo::new(move |_| workspace.archived_page.get());
    let title = move || {
        page.with(|page| {
            page.as_ref()
                .and_then(|page| page.meta.as_ref())
                .map(label)
                .unwrap_or_else(|| "Archived session".to_owned())
        })
    };
    let now = crate::clock::now();
    let facts = move || {
        page.with(|page| {
            let meta = page.as_ref()?.meta.as_ref()?;
            let agent = meta.creation_selection.agent.to_string();
            let archived = meta.archived_at.map(|at| {
                let today = crate::workspace::local_today();
                let day = crate::workspace::date_label(crate::workspace::local_date(at), today);
                (
                    format!("archived {}", relative_time(now, at)),
                    day,
                    at.to_string(),
                )
            });
            Some((agent, archived))
        })
    };
    // Archived with a session above it: Unarchive brings that whole
    // archive back.
    let with_parent = move || {
        page.with(|page| {
            let page = page.as_ref()?;
            let archive = page.archive.as_ref()?.as_ref().ok()?.as_ref()?;
            (archive.archived_with != page.session).then_some(archive.archived_with)
        })
    };
    let unarchiving = move || page.with(|page| page.as_ref().is_some_and(|page| page.unarchiving));
    let unarchive = move |_| {
        if let Some(session) = page.with_untracked(|page| page.as_ref().map(|page| page.session)) {
            workspace.unarchive_session(session);
        }
    };
    view! {
        <main class="@container/chat flex min-w-0 flex-1 flex-col" data-archived-page>
            <div class="flex h-12 shrink-0 items-center gap-1 border-b border-line px-2">
                <Show when=move || !workspace.is_guest()>
                    <SidebarButton workspace=workspace />
                </Show>
                <h1 class="min-w-0 truncate px-1 text-[0.9375rem] font-semibold tracking-tight" id="session-title" title=title>
                    {title}
                </h1>
            </div>
            <div class="min-h-0 flex-1 overflow-y-auto">
                <div class="mx-auto flex w-full max-w-2xl flex-col gap-5 px-4 py-8 sm:px-6">
                    <div class="flex items-start gap-3">
                        <span class="inline-flex h-10 w-10 shrink-0 items-center justify-center rounded-xl bg-sunken text-lg text-muted" aria-hidden="true">
                            <Glyph icon=icondata::LuArchive />
                        </span>
                        <div class="flex min-w-0 flex-col gap-1">
                            <p class="text-lg font-semibold tracking-tight">"Archived"</p>
                            {move || facts().map(|(agent, archived)| view! {
                                <p class="flex flex-wrap items-center gap-x-2 gap-y-1 text-sm text-fg-2">
                                    <span class="inline-flex items-center gap-1.5" data-archived-agent>
                                        <Glyph icon=icondata::LuBot class="text-muted" />
                                        <span class="font-medium">{agent}</span>
                                    </span>
                                    {archived.map(|(when, day, exact)| view! {
                                        <span class="text-muted" aria-hidden="true">"·"</span>
                                        <time class="text-muted" datetime=exact.clone() title=exact data-archived-at>
                                            {format!("{when} ({day})")}
                                        </time>
                                    })}
                                </p>
                            })}
                        </div>
                    </div>
                    <p class="text-sm text-fg-2">
                        "It is packed away with its subagents, so loading and recovery skip it. Unarchive it to read its conversation or continue it."
                    </p>
                    {move || with_parent().map(|parent| {
                        let parent_label = workspace
                            .sessions
                            .with(|sessions| sessions.iter().find(|session| session.session_id == parent).map(label))
                            .unwrap_or_else(|| "the session above it".to_owned());
                        view! {
                            <p class=NOTE data-archived-with=parent.to_string()>
                                {format!("It was archived with {parent_label}: Unarchive brings that whole session back.")}
                            </p>
                        }
                    })}
                    <div class="flex flex-wrap items-center gap-2">
                        <button
                            type="button"
                            class=PRIMARY
                            data-unarchive
                            disabled=unarchiving
                            on:click=unarchive
                        >
                            <span class="inline-flex" class:animate-spin=unarchiving>
                                <Glyph icon=Signal::derive(move || if unarchiving() { icondata::LuLoaderCircle } else { icondata::LuArchiveRestore }) />
                            </span>
                            {move || if unarchiving() { "Unarchiving…" } else { "Unarchive" }}
                        </button>
                    </div>
                    {move || page.with(|page| page.as_ref().and_then(|page| page.error.clone())).map(|error| view! {
                        <p class=ERROR role="alert" data-unarchive-error>{error}</p>
                    })}
                    <section class="flex flex-col gap-2" aria-labelledby="archived-result">
                        <h2 class="text-xs font-bold text-muted" id="archived-result">"Final result"</h2>
                        {move || result_view(page.get())}
                    </section>
                </div>
            </div>
        </main>
    }
}

/// The page's final result: read, missing, or failed to read.
fn result_view(page: Option<ArchivedPage>) -> AnyView {
    match page.and_then(|page| page.archive) {
        None => view! {
            <p class=format!("flex items-center gap-1.5 {NOTE}") data-archived-reading>
                <Glyph icon=icondata::LuLoaderCircle class="animate-spin" />
                "Reading…"
            </p>
        }
        .into_any(),
        Some(Err(error)) => view! { <p class=ERROR data-archived-error>{error}</p> }.into_any(),
        Some(Ok(archive)) => match archive.and_then(|archive| archive.result) {
            Some(result) => view! {
                <div
                    class="markdown rounded-xl bg-surface-2 p-4 text-sm shadow-[0_0_0_1px_var(--color-line)]"
                    data-archived-result
                    inner_html=crate::render::markdown::markdown_html(&result)
                ></div>
            }
            .into_any(),
            None => view! {
                <p class=NOTE data-archived-result="none">"It ended without a final answer."</p>
            }
            .into_any(),
        },
    }
}

/// A session's name on the page: a root's title, a subagent's agent and
/// task.
fn label(meta: &cookie_agent_protocol::SessionMeta) -> String {
    match meta.origin {
        cookie_agent_protocol::SessionOrigin::Delegated { .. } => crate::tree::subagent_label(meta),
        _ => super::session_label(meta),
    }
}

//! The same offer on the sidebar and in About. Only the sidebar can hide it.
use cookie_agent_protocol::{UpdateOffer, UpdateState};
use leptos::prelude::*;

use super::{BUTTON, ICON_BUTTON, PRIMARY};
use crate::{app::Connection, browser, clock, icons::Glyph, modal::modal, workspace::Workspace};

const HIDDEN: &str = "cookie.update.hidden";
const WEEK: i64 = 7 * 86400;

fn hidden(offer: &UpdateOffer, stored: &str, now: i64) -> bool {
    if offer.nightly_built_at.is_some() {
        stored.parse::<i64>().is_ok_and(|until| now < until)
    } else {
        offer.tag == stored
    }
}

fn version(offer: &UpdateOffer) -> String {
    match offer.nightly_built_at {
        Some(time) => format!("the {} nightly", time.strftime("%b %-d")),
        None => offer.tag.trim_start_matches('v').to_owned(),
    }
}

pub(super) fn restart_title(workspace: Workspace) -> Option<String> {
    let offer = workspace.update.get().offer?;
    matches!(offer.state.known(), Some(UpdateState::Installed))
        .then(|| format!("Restart to use {}", version(&offer)))
}

pub(super) fn row(w: Workspace) -> impl IntoView {
    let stored = RwSignal::new(browser::load(HIDDEN).unwrap_or_default());
    move || {
        let offer = w.update.get().offer?;
        let state = offer.state.known()?;
        let can_hide = matches!(state, UpdateState::Available | UpdateState::Failed { .. });
        if can_hide && hidden(&offer, &stored.get(), clock::now().as_second()) {
            return None;
        }
        let (icon, label) = match state {
            UpdateState::Available => (
                icondata::LuCircleArrowUp,
                format!("Update to {}", version(&offer)),
            ),
            UpdateState::Installing => (icondata::LuLoaderCircle, "Updating…".into()),
            UpdateState::Installed => (
                icondata::LuRefreshCw,
                format!("Restart to use {}", version(&offer)),
            ),
            UpdateState::Failed { .. } => (icondata::LuCircleAlert, "Couldn't update".into()),
        };
        let tone = if matches!(state, UpdateState::Failed { .. }) {
            "bg-warn-soft text-fg"
        } else {
            "bg-accent-soft text-accent"
        };
        let spin = if matches!(state, UpdateState::Installing) {
            "animate-spin text-base"
        } else {
            "text-base"
        };
        let nightly = offer.nightly_built_at.is_some();
        let title = if nightly {
            "Hide for 7 days"
        } else {
            "Hide until the next version"
        };
        let hide = move |_| {
            let value = if nightly {
                (clock::now().as_second() + WEEK).to_string()
            } else {
                offer.tag.clone()
            };
            browser::store(HIDDEN, &value);
            stored.set(value);
        };
        Some(view! {
            <div class="flex shrink-0 px-2 pb-1.5">
                <div class=format!("flex min-w-0 flex-1 items-center rounded-lg {tone}")>
                    <button
                        class="flex min-h-11 min-w-0 flex-1 items-center gap-2.5 rounded-lg px-2 text-left text-[0.8125rem] font-medium lg:min-h-8"
                        on:click=move |_| w.show_update()
                    >
                        <Glyph icon=icon class=spin /><span class="truncate">{label}</span>
                    </button>
                    {can_hide.then(|| view! {
                        <button
                            class="inline-flex size-11 shrink-0 items-center justify-center rounded-lg text-accent lg:size-8"
                            aria-label=title title=title on:click=hide
                        >
                            <Glyph icon=icondata::LuX class="text-sm" />
                        </button>
                    })}
                </div>
            </div>
        })
    }
}

pub(crate) fn about(w: Workspace, connection: Connection) -> impl IntoView {
    move || {
        let status = w.update.get();
        let checked =
            cookie_agent_client_state::format::relative_time(clock::now(), status.checked_at?);
        let Some(offer) = status.offer else {
            return Some(
                view! {
                    <div class="flex items-center gap-2 text-sm text-muted">
                        <Glyph icon=icondata::LuCheck class="text-ok" />
                        {format!("Up to date · checked {checked}")}
                    </div>
                }
                .into_any(),
            );
        };
        let channel = if offer.nightly_built_at.is_some() {
            "nightly"
        } else {
            "stable"
        };
        let name = version(&offer);
        let (title, action) = match offer.state.known()? {
            UpdateState::Available if offer.nightly_built_at.is_some() => {
                (format!("Update to {name}"), "Update…")
            }
            UpdateState::Available => (format!("cookie {name} is available"), "Update…"),
            UpdateState::Installing => ("Updating cookie…".into(), "Details"),
            UpdateState::Installed => (format!("Restart to use {name}"), "Restart…"),
            UpdateState::Failed { .. } => ("Couldn't update cookie".into(), "Details"),
        };
        Some(view! {
            <div class="flex flex-wrap items-center gap-3 rounded-xl bg-raised p-3 text-sm ring-1 ring-line">
                <div class="min-w-0 flex-1">
                    <p class="font-semibold">{title}</p>
                    <p class="text-xs text-muted">
                        {format!("This daemon runs {} ({channel}) · checked {checked}", connection.engine_version())}
                    </p>
                </div>
                <button class=PRIMARY on:click=move |_| w.show_update()>{action}</button>
            </div>
        }.into_any())
    }
}

pub(crate) fn dialog(w: Workspace, connection: Connection) -> impl IntoView {
    let close = move || w.update_dialog.set(false);
    move || {
        if !w.update_dialog.get() {
            return None;
        }
        let offer = w.update.get().offer?;
        let state = offer.state.known()?;
        let name = version(&offer);
        let available = matches!(state, UpdateState::Available);
        let docs = if offer.nightly_built_at.is_some() {
            "dev"
        } else {
            "latest"
        };
        let (title, body) = match state {
            UpdateState::Available => ("Update cookie?", view! {
                <p class="text-muted">
                    "Downloads the new version onto the daemon's machine. Your sessions keep running until you restart the daemon."
                </p>
            }.into_any()),
            UpdateState::Installing => ("Updating cookie", view! {
                <p class="flex items-center gap-2 text-muted">
                    <Glyph icon=icondata::LuLoaderCircle class="animate-spin text-accent" />
                    "Downloading and checking the new version…"
                </p>
            }.into_any()),
            UpdateState::Installed => ("Update installed", view! {
                <p class="text-muted">
                    "This daemon can't restart itself. Restart cookie on its machine to use the new version."
                </p>
            }.into_any()),
            UpdateState::Failed { reason } => ("Couldn't update cookie", view! {
                <p class="text-muted">
                    {reason.clone()}" Nothing was changed. Run this on the daemon's machine instead:"
                </p>
                <div class="flex items-center gap-2 rounded-lg bg-sunken py-1 pr-1 pl-3 font-mono text-xs">
                    <span class="min-w-0 flex-1">"cookie update"</span>
                    <button
                        class=ICON_BUTTON aria-label="Copy" title="Copy"
                        on:click=move |_| w.copy_code("cookie update".into())
                    >
                        <Glyph icon=icondata::LuCopy class="text-base" />
                    </button>
                </div>
            }.into_any()),
        };
        let can_install = available || matches!(state, UpdateState::Failed { .. });
        Some(view! {
            <div class="fixed inset-0 z-40 bg-scrim dark:bg-black/50" on:click=move |_| close()></div>
            <div
                role="dialog" use:modal aria-labelledby="update-title"
                on:keydown=move |e| if e.key() == "Escape" { close() }
                class="fixed inset-x-0 bottom-0 z-50 flex max-h-[85vh] flex-col gap-3 overflow-y-auto rounded-t-xl p-4 pb-[max(1rem,env(safe-area-inset-bottom))] text-sm sm:inset-x-auto sm:top-1/2 sm:bottom-auto sm:left-1/2 sm:w-[28rem] sm:max-w-[calc(100vw-2rem)] sm:-translate-x-1/2 sm:-translate-y-1/2 sm:rounded-xl bg-raised ring-1 ring-line shadow-menu"
            >
                <p id="update-title" class="font-bold">{title}</p>
                {matches!(state, UpdateState::Available | UpdateState::Installing).then(|| view! {
                    <p class="font-mono text-xs text-muted">
                        {format!("{} → {name}", connection.engine_version())}
                    </p>
                })}
                {body}
                {can_install.then(|| view! {
                    <a
                        class="inline-flex min-h-9 items-center gap-1.5 self-start text-sm text-accent underline underline-offset-2"
                        target="_blank" rel="noopener noreferrer"
                        href=format!("https://cookie-agent.github.io/doc/{docs}/changelog/")
                    >
                        {format!("What's new in {name}")}
                        <Glyph icon=icondata::LuExternalLink class="text-xs" />
                    </a>
                })}
                <div class="flex flex-col gap-2 sm:flex-row-reverse sm:flex-wrap">
                    {can_install.then(|| view! {
                        <button class=PRIMARY on:click=move |_| w.read_update(Some(offer.tag.clone()))>
                            {if available { "Update" } else { "Try again" }}
                        </button>
                    })}
                    <button class=BUTTON on:click=move |_| close()>
                        {if available { "Not now" } else { "Close" }}
                    </button>
                </div>
            </div>
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hide_stable_by_version_and_nightlies_for_one_week() {
        let mut offer = UpdateOffer {
            tag: "v0.5.0".into(),
            nightly_built_at: None,
            state: UpdateState::Available.into(),
        };
        assert!(hidden(&offer, "v0.5.0", WEEK));
        assert!(!hidden(&offer, "v0.4.0", 0));
        offer.nightly_built_at = Some(clock::now());
        assert!(hidden(&offer, "604800", WEEK - 1));
        assert!(!hidden(&offer, "604800", WEEK));
    }
}

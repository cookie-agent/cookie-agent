//! The page's one sidebar (docs/site/specs/quiet-ink.md, D3): the brand,
//! New session, the views under *Workspace*, the sessions by project, and
//! Settings, the connection, and the theme at its foot.
//!
//! A desktop pins it beside every view, or hides it (the sidebar button,
//! remembered in the browser). A narrower window shows it as the page,
//! over the view, while the sidebar button or Back has it open.
//! A phone's has a tab bar at its foot (the UX review of 2026-12-12, #34):
//! Chats, the sessions; Files; and More, the views' tiles and the foot.

use leptos::{ev, prelude::*};

use super::{SessionList, shell::view_icon};
use crate::{
    app::{Connection, ConnectionStatus, ThemeToggle},
    icons::Glyph,
    layout::View,
    theme::ThemePreference,
    workspace::Workspace,
};

/// One entry of the sidebar's navigation: an icon and a name in a 32 px
/// row, tinted and marked while it is the view shown.
pub(super) const NAV_ROW: &str = "hit-area group relative flex h-8 w-full items-center gap-2.5 rounded-lg px-2 text-left text-[0.8125rem] text-fg-2 transition-colors hover:bg-hover hover:text-fg active:bg-press aria-[current=page]:bg-sel aria-[current=page]:font-semibold aria-[current=page]:text-fg";

/// An icon-only button of the sidebar's foot.
const FOOT_BUTTON: &str = "inline-flex h-11 w-11 shrink-0 items-center justify-center rounded-lg text-muted transition-colors hover:bg-hover hover:text-fg active:bg-press lg:h-8 lg:w-8";

/// A view's entry on a phone, where the views are a grid of tiles so the
/// sessions keep the room.
/// A view's entry on a phone, where the views are a grid of tiles so the
/// sessions keep the room. (A row that scrolls sideways, as P7 of
/// docs/site/specs/web-polish.md had it, cuts targets off at the edge,
/// which the phone audit refuses.)
const NAV_TILE: &str = "group flex h-14 min-w-0 flex-col items-center justify-center gap-1 rounded-xl text-[0.6875rem] text-fg-2 transition-colors hover:bg-hover active:bg-press aria-[current=page]:bg-sel aria-[current=page]:text-fg";

/// The views the sidebar lists under *Workspace*: every view but Chat,
/// which is the session list itself, and Settings, at the foot.
const WORKSPACE_VIEWS: [View; 11] = [
    View::Agents,
    View::Skills,
    View::Memory,
    View::Assets,
    View::Files,
    View::Sharing,
    View::Machines,
    View::Mcp,
    View::Cron,
    View::Webhooks,
    View::Forwards,
];

/// The sidebar entry of `view`.
fn nav_entry(workspace: Workspace, view: View) -> impl IntoView {
    let current = move || workspace.view.get() == view;
    // Scheduled prompts need a daemon that keeps cron jobs.
    let offered = move || {
        (view != View::Cron || workspace.has_crons.get())
            && (view != View::Webhooks || workspace.has_webhooks.get())
            && (view != View::Forwards || workspace.has_forwards.get())
            && (view != View::Sharing || workspace.has_shares.get())
            && (view != View::Files || workspace.has_files.get())
    };
    let label = match view {
        // Short enough for the sidebar's two columns.
        View::Mcp => "MCP",
        _ => view.label(),
    };
    view! {
        <button
            type="button"
            class=move || if workspace.narrow.get() { NAV_TILE } else { NAV_ROW }
            data-view=view.id()
            data-workspace-view=view.id()
            aria-current=move || current().then_some("page")
            class:hidden=move || !offered()
            on:click=move |_| workspace.open_from_sidebar(view)
        >
            <Glyph
                icon=view_icon(view)
                class="text-base text-muted transition-colors group-hover:text-fg-2 group-aria-[current=page]:text-accent"
            />
            <span class="max-w-full truncate px-1">{label}</span>
        </button>
    }
}

/// The width the desktop sidebar was dragged to, kept in the browser and
/// put on the page as `--sidebar-w`, which the sidebar and the Settings
/// sections that take its place read.
fn sidebar_width() -> RwSignal<i32> {
    use crate::connect::{SIDEBAR_WIDTH_KEY, stored_sidebar_width};
    let width = RwSignal::new(stored_sidebar_width(
        crate::browser::load(SIDEBAR_WIDTH_KEY).as_deref(),
    ));
    Effect::new(move |_| {
        let width = width.get();
        if let Some(root) = document().document_element() {
            use wasm_bindgen::JsCast as _;
            if let Ok(root) = root.dyn_into::<web_sys::HtmlElement>() {
                let _ = root
                    .style()
                    .set_property("--sidebar-w", &format!("{width}px"));
            }
        }
    });
    width
}

/// The handle on the desktop sidebar's right edge: a drag sets its width,
/// the arrow keys move it 16 px (48 with Shift), Home and End go to the
/// narrowest and widest, and a double click or Enter goes back to the
/// default. The width is kept once the drag or key ends.
fn resize_handle(width: RwSignal<i32>) -> impl IntoView {
    use crate::connect::{
        SIDEBAR_WIDTH_DEFAULT, SIDEBAR_WIDTH_KEY, SIDEBAR_WIDTH_RANGE, sidebar_width,
    };
    let keep = move || crate::browser::store(SIDEBAR_WIDTH_KEY, &width.get_untracked().to_string());
    // Where a drag started: the pointer's x and the width then.
    let drag = StoredValue::new(None::<(f64, i32)>);
    let dragging = RwSignal::new(false);
    view! {
        <div
            role="separator"
            aria-orientation="vertical"
            aria-label="Resize the sidebar"
            aria-valuemin=SIDEBAR_WIDTH_RANGE.0
            aria-valuemax=SIDEBAR_WIDTH_RANGE.1
            aria-valuenow=move || width.get()
            title="Drag to resize · double-click for the default width"
            tabindex="0"
            class="group/resize absolute inset-y-0 -right-1.5 z-20 hidden w-3 cursor-col-resize touch-none select-none focus-visible:outline-none lg:block"
            data-sidebar-resize
            on:pointerdown=move |event: ev::PointerEvent| {
                if event.button() != 0 {
                    return;
                }
                event.prevent_default();
                if let Some(target) = event
                    .current_target()
                    .and_then(|target| wasm_bindgen::JsCast::dyn_into::<web_sys::Element>(target).ok())
                {
                    let _ = target.set_pointer_capture(event.pointer_id());
                }
                drag.set_value(Some((f64::from(event.client_x()), width.get_untracked())));
                dragging.set(true);
            }
            on:pointermove=move |event: ev::PointerEvent| {
                if let Some((from, start)) = drag.get_value() {
                    #[allow(clippy::cast_possible_truncation)]
                    let moved = (f64::from(event.client_x()) - from).round() as i32;
                    width.set(sidebar_width(start + moved));
                }
            }
            on:pointerup=move |_| {
                if drag.get_value().is_some() {
                    drag.set_value(None);
                    dragging.set(false);
                    keep();
                }
            }
            on:pointercancel=move |_| {
                drag.set_value(None);
                dragging.set(false);
                keep();
            }
            on:dblclick=move |_| {
                width.set(SIDEBAR_WIDTH_DEFAULT);
                keep();
            }
            on:keydown=move |event: ev::KeyboardEvent| {
                let step = if event.shift_key() { 48 } else { 16 };
                let next = match event.key().as_str() {
                    "ArrowLeft" => width.get_untracked() - step,
                    "ArrowRight" => width.get_untracked() + step,
                    "Home" => SIDEBAR_WIDTH_RANGE.0,
                    "End" => SIDEBAR_WIDTH_RANGE.1,
                    "Enter" => SIDEBAR_WIDTH_DEFAULT,
                    _ => return,
                };
                event.prevent_default();
                width.set(sidebar_width(next));
                keep();
            }
        >
            // A hairline over the border while hovered, dragged, or
            // focused from the keyboard.
            <span
                class="absolute inset-y-0 left-1/2 w-0.5 -translate-x-1/2 bg-accent opacity-0 transition-opacity group-hover/resize:opacity-60 group-focus-visible/resize:opacity-100"
                class:opacity-100=move || dragging.get()
            ></span>
        </div>
    }
}

/// The sidebar: what [`WorkspaceView`](super::WorkspaceView) shows beside
/// every view, or as the page below desktop widths.
#[component]
pub fn Sidebar(
    workspace: Workspace,
    connection: Connection,
    theme: RwSignal<ThemePreference>,
) -> impl IntoView {
    // Below desktop widths the sidebar is the page, over the view.
    let paged = move || workspace.sidebar_open.get();
    // A phone's sidebar has a tab bar at its foot: Chats, the sessions, its
    // home; Files, the view; More, the views' tiles, Settings, the
    // connection, and the theme. A wider window shows them all at once.
    let more = RwSignal::new(false);
    // Shown again, it opens on the tab of what shows behind it: Chats over
    // a conversation, More over another view.
    Effect::new(move |_| {
        if workspace.sidebar_open.get() {
            more.set(workspace.view.get_untracked() != View::Chat);
        }
    });
    let phone = move || workspace.narrow.get();
    let sessions_shown = move || !(phone() && more.get());
    let views_shown = move || !phone() || more.get();
    let width = sidebar_width();
    let nav = WORKSPACE_VIEWS
        .into_iter()
        .map(|view| nav_entry(workspace, view))
        .collect_view();
    view! {
        <aside
            id="sidebar"
            class="z-10 shrink-0 flex-col border-r border-line bg-surface-2 lg:w-(--sidebar-w)"
            class:hidden=move || !paged()
            class:flex=paged
            class:absolute=paged
            class:relative=move || !paged()
            class:inset-0=paged
            class:w-full=paged
            // Settings takes the sidebar's place on a desktop
            // (docs/site/specs/web-polish.md, P6).
            class:lg:flex=move || workspace.sidebar_pinned.get() && workspace.view.get() != View::Settings
            aria-label="Sidebar"
        >
            <div class="flex h-12 shrink-0 items-center gap-2 px-3">
                <img src="icons/icon.svg" alt="" class="h-6 w-6 shrink-0" />
                <span class="min-w-0 flex-1 truncate text-sm font-semibold tracking-tight">"Cookie Agent"</span>
                <Show when=paged>
                    <super::shell::SidebarButton workspace=workspace />
                </Show>
            </div>
            <nav aria-label="Views" class="flex shrink-0 flex-col gap-px px-2" data-sidebar-views>
                <button
                    type="button"
                    class=NAV_ROW
                    data-new-session
                    aria-current=move || {
                        (workspace.view.get() == View::Chat && workspace.new_session.get())
                            .then_some("page")
                    }
                    on:click=move |_| workspace.start_new_session()
                >
                    <Glyph icon=icondata::LuSquarePen class="text-base text-muted group-hover:text-fg-2 group-aria-[current=page]:text-accent" />
                    <span class="truncate">"New session"</span>
                </button>
                // Two columns on a desktop, so the sessions keep the room
                // (docs/site/specs/web-polish.md, P1); a phone's tiles, under
                // its More tab.
                <div
                    class=move || if workspace.narrow.get() { "mt-2 grid grid-cols-4 gap-1" } else { "mt-1.5 grid grid-cols-2 gap-x-1 gap-y-px" }
                    class:hidden=move || !views_shown()
                >
                    {nav}
                    <Show when=move || connection.offers_workspace_usage()>
                        {nav_entry(workspace, View::Usage)}
                    </Show>
                </div>
            </nav>
            <div class="flex min-h-0 flex-1 flex-col" class:hidden=move || !sessions_shown()>
                <SessionList workspace=workspace />
            </div>
            <div class="min-h-0 flex-1" class:hidden=move || sessions_shown()></div>
            <Show when=move || !phone()>{super::update::row(workspace)}</Show>
            <div class="flex shrink-0 items-center gap-1 border-t border-line px-2 py-1.5" class:hidden=move || !views_shown()>
                <button
                    type="button"
                    class=format!("{NAV_ROW} min-w-0 flex-1")
                    data-view=View::Settings.id()
                    aria-current=move || (workspace.view.get() == View::Settings).then_some("page")
                    on:click=move |_| workspace.open_from_sidebar(View::Settings)
                >
                    <Glyph icon=view_icon(View::Settings) class="text-base text-muted group-hover:text-fg-2 group-aria-[current=page]:text-accent" />
                    <span class="truncate">"Settings"</span>
                </button>
                <ConnectionStatus connection=connection compact=true primary=true />
                <ThemeToggle theme=theme class=FOOT_BUTTON />
            </div>
            <Show when=phone>
                {super::update::row(workspace)}
                {phone_tabs(workspace, more)}
            </Show>
            <Show when=move || !paged()>
                {resize_handle(width)}
            </Show>
        </aside>
    }
}

/// One tab of a phone sidebar's tab bar: an icon over its name, 56 px
/// tall, tinted while it is the one shown.
const PHONE_TAB: &str = "flex h-14 min-w-0 flex-1 flex-col items-center justify-center gap-0.5 text-[0.6875rem] text-muted transition-colors active:bg-press aria-[current=page]:font-semibold aria-[current=page]:text-accent";

/// A phone sidebar's tab bar: Chats (the sessions), Files (the view, when
/// the daemon has files), and More (`more`: the other views, Settings,
/// the connection, and the theme).
fn phone_tabs(workspace: Workspace, more: RwSignal<bool>) -> impl IntoView {
    view! {
        <nav
            aria-label="Sidebar tabs"
            class="flex shrink-0 border-t border-line bg-surface-2 pb-[env(safe-area-inset-bottom)]"
            data-phone-tabs
        >
            <button
                type="button"
                class=PHONE_TAB
                data-phone-tab="chats"
                aria-current=move || (!more.get()).then_some("page")
                on:click=move |_| more.set(false)
            >
                <Glyph icon=icondata::LuMessagesSquare class="text-lg" />
                <span>"Chats"</span>
            </button>
            <Show when=move || workspace.has_files.get()>
                <button
                    type="button"
                    class=PHONE_TAB
                    data-phone-tab="files"
                    on:click=move |_| workspace.open_from_sidebar(View::Files)
                >
                    <Glyph icon=view_icon(View::Files) class="text-lg" />
                    <span>"Files"</span>
                </button>
            </Show>
            <button
                type="button"
                class=PHONE_TAB
                data-phone-tab="more"
                aria-current=move || more.get().then_some("page")
                on:click=move |_| more.set(true)
            >
                <Glyph icon=icondata::LuEllipsis class="text-lg" />
                <span>"More"</span>
            </button>
        </nav>
    }
}

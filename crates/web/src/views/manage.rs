//! The management panels: the session's `/runtime` sheet, and the parts
//! of the daemon-wide views: `/mcp`, `/connect`, `/config`, and
//! `/plugins`. The machines are [`super::machines`], the agent documents
//! [`super::agents`], and `/memory` [`super::memory`].

use crate::modal::modal;
use cookie_agent_client_state::{
    catalog_refresh_status,
    mcp::{
        McpFields, McpTransport, PersistChoice, StateTone, edit_refusal, runtime_label, scope_note,
        server_definition_display, server_message, server_state_label, server_tone,
        server_tool_names, server_tools_label, source_label, state_label as mcp_state_label,
        waits_for_workspace,
    },
    plugins::{plugin_detail, state_label as plugin_state_label},
    providers::{
        ProviderOperation, ProviderRowState, action_name, catalog_status_line, credential_values,
        initial_auth_method, initial_setup_text, model_counts_summary, provider_models, row_state,
        setup_values, unusable_models_note,
    },
    runtimes::{RuntimeChoice, attach_parameters, runtime_choices, status_label},
};
use cookie_agent_protocol::{
    CatalogRefreshOutcome, McpServerInfo, McpServerState, ProviderDescriptor, RuntimeInstanceStatus,
};
use leptos::prelude::*;
use wasm_bindgen::JsCast as _;

use super::{
    BUTTON, ERROR, ICON_BUTTON, NOTE, PRIMARY, ROW, WARNING, empty_state, loading, with_code,
};
use crate::{
    browser,
    icons::Glyph,
    workspace::{CatalogRefresh, RUNTIMES_POLL, Workspace},
};

pub(super) const FIELD: &str = "min-h-11 w-full rounded-lg bg-surface px-3 font-mono text-[0.8125rem] shadow-[inset_0_0_0_1px_var(--color-line-2)] transition-shadow placeholder:text-muted hover:shadow-[inset_0_0_0_1px_var(--color-faint)] focus:shadow-[inset_0_0_0_1px_var(--color-accent),0_0_0_3px_var(--color-accent-soft)] focus:outline-none lg:min-h-9";
/// A document's text: it fills what its page leaves.
pub(super) const EDITOR: &str = "min-h-[12rem] w-full flex-1 resize-y rounded-lg bg-surface-2 p-3 font-mono text-[0.8125rem] leading-relaxed shadow-[inset_0_0_0_1px_var(--color-line)] focus:shadow-[inset_0_0_0_1px_var(--color-accent),0_0_0_3px_var(--color-accent-soft)] focus:outline-none";
/// A small label for a thing's state.
pub(super) const STATE: &str =
    "shrink-0 rounded-full bg-sunken px-2 py-0.5 text-[0.6875rem] font-medium text-fg-2";
/// An action of one row in a list, such as a runtime's MCP server: quiet
/// text, so a row's several actions stay out of its way, on a full touch
/// target.
pub(super) const ROW_ACTION: &str = "inline-flex min-h-11 min-w-11 items-center justify-center gap-1 rounded-lg px-2 text-xs font-medium text-accent transition-colors hover:bg-accent-soft active:bg-press lg:min-h-9 lg:min-w-9";
/// An editor's page: the text fills it and the actions stay at its foot.
pub(super) const EDITOR_PAGE: &str = "flex min-h-full flex-1 flex-col gap-2";
pub(super) const EDITOR_ACTIONS: &str = "sticky bottom-0 -mx-3 -mb-3 flex gap-2 border-t border-line bg-surface/90 px-3 py-2 backdrop-blur";
/// A confirmation before something cannot be undone.
pub(super) const CONFIRM: &str = "flex flex-col gap-2 rounded-xl bg-raised p-3 shadow-[0_0_0_1px_color-mix(in_srgb,var(--color-bad)_40%,transparent),0_0_0_4px_var(--color-bad-soft)]";

/// Calls `poll` every `every` while the sheet is open, as the TUI polls
/// its open `/runtime` and `/mcp` panels.
pub(super) fn poll_while_open(every: std::time::Duration, poll: impl Fn() + 'static) {
    let ticker = set_interval_with_handle(poll, every).ok();
    on_cleanup(move || {
        if let Some(ticker) = ticker {
            ticker.clear();
        }
    });
}

/// The value of the text field `id`, read once.
/// Sets the text of the field with `id`.
pub(super) fn set_field_value(id: &str, value: &str) {
    if let Some(input) = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.get_element_by_id(id))
        .and_then(|element| element.dyn_into::<web_sys::HtmlInputElement>().ok())
    {
        input.set_value(value);
    }
}

pub(super) fn field_value(id: &str) -> String {
    web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.get_element_by_id(id))
        .and_then(|element| element.dyn_into::<web_sys::HtmlInputElement>().ok())
        .map(|input| input.value())
        .unwrap_or_default()
}

/// The value of the text area `id`, read once.
pub(super) fn area_value(id: &str) -> String {
    web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.get_element_by_id(id))
        .and_then(|element| element.dyn_into::<web_sys::HtmlTextAreaElement>().ok())
        .map(|area| area.value())
        .unwrap_or_default()
}

// ---- /runtime --------------------------------------------------------------

/// The session's attached runtimes (`/runtime`); the daemon's machines and
/// runtimes are a view of their own.
pub fn runtimes_sheet(workspace: Workspace) -> impl IntoView {
    workspace.poll_session_tools();
    poll_while_open(RUNTIMES_POLL, move || {
        workspace.tick_runtimes();
        workspace.poll_session_tools();
    });
    view! {
        <Show when=move || workspace.is_guest()>
            <p class=NOTE data-owner-only>"Only the owner can change this."</p>
        </Show>
        {super::tool_groups::tools_summary(workspace)}
        {attachments_view(workspace)}
        <Show when=move || !workspace.is_guest()>
        <button
            type="button"
            id="runtime-open-machines"
            class=format!("{BUTTON} mt-2 self-start")
            on:click=move |_| workspace.open_view(crate::layout::View::Machines, None)
        >
            <Glyph icon=icondata::LuServer />
            "Machines & runtimes"
        </button>
        </Show>
    }
}

fn attachments_view(workspace: Workspace) -> impl IntoView {
    let search = RwSignal::new(String::new());
    let chosen = RwSignal::new(None::<RuntimeChoice>);
    let attaching = RwSignal::new(false);
    let chips_open = super::tool_groups::ChipsOpen::new();
    // Built again only when what a row shows changes: the rows read the
    // session store, which changes with every event of a working session,
    // and each build would start them over, closing what was open and
    // blinking the hover.
    let rows_key = move || {
        (
            workspace.runtime_rows(),
            workspace.mcp_servers.get(),
            workspace.homes(),
        )
    };
    let rows = move || {
        workspace
            .runtime_rows()
            .into_iter()
            .map(|row| {
                let status = row.instance.as_ref().map(|instance| instance.status);
                let message = row
                    .instance
                    .as_ref()
                    .and_then(|instance| instance.message.clone());
                let failed = status == Some(RuntimeInstanceStatus::Failed);
                let servers = workspace.mcp_servers.with(|listing| match listing {
                    Some(Ok(servers)) => row.mcp_servers(servers),
                    _ => Vec::new(),
                });
                let detach_name = row.attachment.name.clone();
                let retry_row = row.clone();
                let chips = super::tool_groups::group_chips(
                    workspace,
                    row.attachment.name.to_string(),
                    chips_open,
                );
                view! {
                    <div class="runtime-row flex flex-col gap-1 border-b border-line py-2" data-attachment=row.attachment.name.to_string()>
                        <div class="flex items-center gap-2">
                            <span class="min-w-0 flex-1 truncate text-sm font-semibold">
                                {format!("{} · {}", row.attachment.name, row.attachment.kind)}
                            </span>
                            // A guest does not read how the daemon's runtimes are.
                            <Show when=move || !workspace.is_guest()>
                                <span class=STATE class:text-bad=failed>
                                    {status_label(status)}
                                </span>
                            </Show>
                        </div>
                        <span class=NOTE data-runtime-place>
                            {format!(
                                "{}/{}{}",
                                row.attachment.runtime_id,
                                row.attachment.capability,
                                row.attachment
                                    .workspace
                                    .as_ref()
                                    .map(|path| format!(
                                        " at {}",
                                        workspace.homes().display(&row.attachment.runtime_id, path)
                                    ))
                                    .unwrap_or_default()
                            )}
                        </span>
                        {row.description.clone().map(|description| view! { <span class=NOTE>{description}</span> })}
                        {message.map(|message| view! { <span class=ERROR>{message}</span> })}
                        {chips}
                        {(!servers.is_empty()).then(|| runtime_mcp_servers(servers, None, None))}
                        <div class="flex gap-2" class:hidden=move || workspace.is_guest()>
                            <button type="button" class=BUTTON data-retry on:click=move |_| workspace.retry_runtime(retry_row.clone())>
                                <Glyph icon=icondata::LuRefreshCw />
                                "Retry"
                            </button>
                            <button type="button" class=BUTTON data-detach on:click=move |_| workspace.detach_runtime(detach_name.clone())>
                                <Glyph icon=icondata::LuUnlink />
                                "Detach"
                            </button>
                        </div>
                    </div>
                }
            })
            .collect_view()
    };
    let choices = move || {
        let runtimes = workspace
            .runtimes
            .with(|listing| listing.as_ref().map(|listing| listing.runtimes.clone()))
            .unwrap_or_default();
        runtime_choices(&runtimes, &search.get())
    };
    let attach = move |choice: RuntimeChoice, workspace_path: String| match attach_parameters(
        &choice,
        &workspace_path,
    ) {
        Ok((runtime_id, capability, path)) => {
            workspace.attach_runtime(runtime_id, capability, path);
            attaching.set(false);
            chosen.set(None);
        }
        Err(error) => workspace.status.set(error),
    };
    view! {
        {super::built_on(rows_key, rows)}
        <Show when=move || !workspace.is_guest()>
        <Show
            when=move || attaching.get()
            fallback=move || view! {
                <button type="button" id="runtime-attach" class=PRIMARY on:click=move |_| attaching.set(true)>
                    <Glyph icon=icondata::LuPlus />
                    "Attach a runtime"
                </button>
            }
        >
            {move || match chosen.get() {
                None => view! {
                    <input
                        type="search"
                        id="runtime-search"
                        class=FIELD
                        placeholder="Search runtimes"
                        prop:value=move || search.get()
                        on:input=move |event| search.set(event_target_value(&event))
                    />
                    {move || {
                        choices()
                            .into_iter()
                            .map(|choice| {
                                let picked = choice.clone();
                                view! {
                                    <button
                                        type="button"
                                        class=ROW
                                        data-choice=choice.label()
                                        on:click=move |_| {
                                            if picked.asks_workspace() {
                                                chosen.set(Some(picked.clone()));
                                            } else {
                                                attach(picked.clone(), String::new());
                                            }
                                        }
                                    >
                                        <span class="font-mono text-sm">{choice.label()}</span>
                                        <span class=NOTE>
                                            {choice
                                                .capability
                                                .as_ref()
                                                .map(|capability| capability.description.clone())
                                                .unwrap_or_else(|| if choice.connected { String::new() } else { "not connected".into() })}
                                        </span>
                                        {choice.message.clone().map(|message| view! { <span class=ERROR>{message}</span> })}
                                    </button>
                                }
                            })
                            .collect_view()
                    }}
                    <button type="button" class=BUTTON on:click=move |_| attaching.set(false)>
                        "Cancel"
                    </button>
                }
                    .into_any(),
                Some(choice) => {
                    let label = choice.label();
                    let optional = choice.capability.is_none();
                    let runtime_id = choice.runtime_id.clone();
                    let suggested = runtime_id.clone();
                    view! {
                        <p class="text-sm font-bold">{format!("Attach {label}")}</p>
                        <div class="flex items-center gap-1">
                            <input
                                type="text"
                                id="runtime-workspace"
                                class=FIELD
                                placeholder=if optional { "workspace path (optional)" } else { "workspace path" }
                            />
                            {super::folder_picker::folder_button(
                                workspace,
                                runtime_id,
                                move || {
                                    Some(field_value("runtime-workspace"))
                                        .filter(|typed| !typed.trim().is_empty())
                                        .or_else(|| workspace.workspace_suggestions(&suggested).into_iter().next())
                                        .unwrap_or_default()
                                },
                                Callback::new(|path: String| set_field_value("runtime-workspace", &path)),
                            )}
                        </div>
                        <div class="flex gap-2">
                            <button
                                type="button"
                                id="runtime-attach-confirm"
                                class=PRIMARY
                                on:click=move |_| attach(choice.clone(), field_value("runtime-workspace"))
                            >
                                "Attach"
                            </button>
                            <button type="button" class=BUTTON on:click=move |_| chosen.set(None)>
                                "Back"
                            </button>
                        </div>
                    }
                        .into_any()
                }
            }}
        </Show>
        </Show>
    }
}

/// A server's tools by its own names, collapsed under its tool count: those
/// it offers, then those its filters left out, dimmed and struck through.
/// With `manage`, each is a button that leaves it out or takes it back.
/// Nothing for a server that has listed none.
fn server_tools(
    server: &McpServerInfo,
    manage: Option<Workspace>,
) -> Option<impl IntoView + use<>> {
    let (offered, left_out) = server_tool_names(server);
    if offered.is_empty() && left_out.is_empty() {
        return None;
    }
    let chip = |name: &str, filtered: bool| {
        let label = name.to_owned();
        let chip = view! {
            <span
                class="rounded bg-sunken px-1.5 font-mono text-[0.7rem]"
                class:line-through=filtered
                class:opacity-50=filtered
            >
                {label}
            </span>
        };
        let tool = name.to_owned();
        let toggled = server.clone();
        view! {
            <li
                title=if filtered {
                    "left out by the server's include_tools or exclude_tools"
                } else {
                    "offered to agents"
                }
                data-mcp-tool=name.to_owned()
                data-mcp-tool-filtered=filtered.then_some("true")
            >
                {match manage {
                    Some(workspace) => view! {
                        <button
                            type="button"
                            class="rounded hover:outline hover:outline-1 hover:outline-accent"
                            aria-label=format!("{} {name}", if filtered { "Take back" } else { "Leave out" })
                            data-mcp-tool-toggle
                            on:click=move |_| workspace.toggle_mcp_tool(&toggled, &tool, !filtered)
                        >
                            {chip}
                        </button>
                    }
                    .into_any(),
                    None => chip.into_any(),
                }}
            </li>
        }
    };
    let chips = offered
        .iter()
        .map(|name| chip(name, false))
        .chain(left_out.iter().map(|name| chip(name, true)))
        .collect_view();
    Some(view! {
        <details class="pl-4" data-mcp-tools>
            <summary class=format!("cursor-pointer select-none {NOTE}")>
                {if manage.is_some() { "Tools (select one to leave it out or take it back)" } else { "Tools" }}
            </summary>
            <ul class="mt-1 flex flex-wrap gap-1">{chips}</ul>
        </details>
    })
}

/// The MCP servers a runtime row's instance uses: each one's name, tool
/// count, and state, `runtime-wide` for one its runtime shares across
/// workspaces, and under it why it failed or what it waits for. A server
/// that waits for a workspace says it starts with one. With `workspaces`,
/// the home of their runtime, a server one workspace hosts says which.
pub(crate) fn runtime_mcp_servers(
    servers: Vec<McpServerInfo>,
    workspaces: Option<Option<String>>,
    manage: Option<(Workspace, RwSignal<Option<McpEdit>>)>,
) -> impl IntoView {
    let items = servers
        .into_iter()
        .map(|server| {
            let tone = server_tone(&server);
            let (dot, dot_class) = match tone {
                StateTone::Ready => (icondata::LuCircle, "text-ok text-[0.625rem] [&_svg]:fill-current"),
                StateTone::Pending => (icondata::LuCircleDashed, "text-warn"),
                StateTone::Failed => (icondata::LuCircleAlert, "text-bad"),
                StateTone::Off => (icondata::LuCircle, "text-[0.625rem] opacity-60"),
            };
            let failed = tone == StateTone::Failed;
            let waiting = waits_for_workspace(&server);
            let at = workspaces.as_ref().and_then(|home| {
                server.workspace.as_deref().map(|workspace| {
                    format!(
                        "at {}",
                        cookie_agent_client_state::paths::display_path(workspace, home.as_deref())
                    )
                })
            });
            view! {
                <li
                    class="flex min-w-0 flex-col gap-0.5"
                    data-mcp-server=server.name.clone()
                    data-mcp-state=mcp_state_label(server.state)
                    data-mcp-scope=server.scope.map(|scope| scope.as_str())
                    data-mcp-waiting=waiting.then_some("true")
                >
                    <div class="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-0.5">
                        <Glyph icon=dot class=format!("shrink-0 text-[0.6rem] {dot_class}") />
                        <span class="min-w-16 flex-1 truncate font-mono text-sm">{server.name.clone()}</span>
                        {(!waiting).then(|| view! { <span class=format!("shrink-0 {NOTE}")>{server_tools_label(&server)}</span> })}
                        <span class=STATE class:text-bad=failed>{server_state_label(&server)}</span>
                    </div>
                    {scope_note(&server).map(|note| view! {
                        <span class=format!("pl-4 {NOTE}") data-mcp-scope-note>
                            <span class="rounded bg-sunken px-1.5 text-[0.7rem]">{note}</span>
                            " one process every workspace of the runtime shares"
                        </span>
                    })}
                    {at.map(|at| view! { <span class=format!("pl-4 {NOTE} truncate")>{at}</span> })}
                    {server_tools(&server, manage.map(|(workspace, _)| workspace))}
                    {manage.filter(|_| edit_refusal(&server).is_none()).map(|(workspace, form)| {
                        let (edited, toggled, removed) = (server.clone(), server.clone(), server.clone());
                        let enable = !server.definition.enabled;
                        view! {
                            <div class="flex flex-wrap gap-1 pl-3" data-mcp-actions>
                                <button type="button" class=ROW_ACTION data-mcp-edit on:click=move |_| form.set(Some(McpEdit::edit(&edited)))>
                                    "Edit"
                                </button>
                                <button type="button" class=ROW_ACTION data-mcp-toggle on:click=move |_| workspace.toggle_mcp(&toggled, enable)>
                                    {if enable { "Enable" } else { "Disable" }}
                                </button>
                                <button type="button" class=ROW_ACTION data-mcp-remove on:click=move |_| workspace.remove_mcp(&removed)>
                                    "Remove"
                                </button>
                            </div>
                        }
                    })}
                    {server_message(&server).map(|message| view! {
                        <span
                            class=if failed {
                                "pl-4 text-xs whitespace-pre-wrap break-words text-bad"
                            } else {
                                "pl-4 text-xs whitespace-pre-wrap break-words opacity-80"
                            }
                            data-mcp-message
                        >
                            {message}
                        </span>
                    })}
                </li>
            }
        })
        .collect_view();
    view! {
        <div class="runtime-mcp flex flex-col gap-1 rounded-md bg-surface-2 px-2 py-1.5" data-runtime-mcp>
            <span class="text-xs font-bold opacity-70">"MCP servers"</span>
            <ul class="flex flex-col gap-1">{items}</ul>
        </div>
    }
}

/// An edit form over the page, so it opens in view however far the page
/// was scrolled: a centered dialog over the dimmed page on a wider screen,
/// and on a phone a page of its own, one level deeper, whose arrow goes
/// back. Escape and the backdrop close it as the form's Cancel does.
pub(crate) fn edit_dialog(
    id: &'static str,
    close: impl Fn() + Copy + Send + Sync + 'static,
    body: impl IntoView + 'static,
) -> impl IntoView {
    view! {
        <div class="fixed inset-0 z-40 hidden bg-scrim sm:block dark:bg-black/50" on:click=move |_| close()></div>
        <div
            id=id
            role="dialog"
            use:modal
            data-edit-dialog
            class="fixed inset-0 z-50 flex flex-col overflow-y-auto bg-surface pb-[env(safe-area-inset-bottom)] sm:inset-auto sm:top-1/2 sm:left-1/2 sm:max-h-[85vh] sm:w-[36rem] sm:max-w-[calc(100vw-2rem)] sm:-translate-x-1/2 sm:-translate-y-1/2 sm:rounded-xl sm:border sm:border-line sm:pb-0 sm:shadow-lg"
            on:keydown=move |event| {
                if event.key() == "Escape" {
                    close();
                }
            }
        >
            <div class="sticky top-0 z-10 flex items-center border-b border-line bg-surface-2 p-1 sm:justify-end sm:border-0 sm:bg-surface">
                <button type="button" class=ICON_BUTTON aria-label="Close" title="Close" data-edit-dialog-close on:click=move |_| close()>
                    <span class="inline-flex sm:hidden"><Glyph icon=icondata::LuArrowLeft /></span>
                    <span class="hidden sm:inline-flex"><Glyph icon=icondata::LuX /></span>
                </button>
            </div>
            <div class="flex flex-col gap-2 px-3 pt-3 pb-3 sm:pt-0">{body}</div>
        </div>
    }
}

// ---- /mcp ------------------------------------------------------------------

pub fn mcp_sheet(workspace: Workspace) -> impl IntoView {
    poll_while_open(RUNTIMES_POLL, move || workspace.poll_mcp());
    // The form: its fields, the server it edits, and where it is kept.
    let form = RwSignal::new(None::<McpEdit>);
    let persist = RwSignal::new(PersistChoice::Runtime);
    let error = RwSignal::new(None::<String>);
    // The one open ⋯ menu among the servers' rows.
    let menu = RwSignal::new(None::<String>);
    let list = move || {
        match workspace.mcp_servers.get() {
        None => loading("Reading MCP servers…").into_any(),
        Some(Err(message)) => view! { <p class=ERROR>{message}</p> }.into_any(),
        Some(Ok(servers)) if servers.is_empty() => {
            empty_state(icondata::LuServer, "No MCP servers are configured.").into_any()
        }
        Some(Ok(servers)) => servers
            .into_iter()
            .map(|server| {
                let refusal = Workspace::mcp_refusal(&server);
                let needs_auth = server.state == McpServerState::NeedsAuth;
                // Not running: never started, or stopped as no session uses
                // it. Connecting it is also how a server that wants OAuth
                // comes to ask for the sign-in.
                let idle = matches!(server.state, McpServerState::Disconnected | McpServerState::Stopped);
                let name = server.name.clone();
                let edited = server.clone();
                let removed = server.clone();
                let toggled = (server.clone(), !server.definition.enabled);
                let reconnected = server.clone();
                let editable = refusal.is_none();
                // Edit, turn off, and remove in the row's ⋯
                // (docs/site/specs/web-polish.md, P5).
                let items = {
                    let (edited, toggled, removed) = (edited.clone(), toggled.clone(), removed.clone());
                    move || {
                        use super::row_menu::MenuItem;
                        if !editable {
                            return Vec::new();
                        }
                        let (edited, toggled, removed) = (edited.clone(), toggled.clone(), removed.clone());
                        vec![
                            MenuItem {
                                id: "edit",
                                label: "Edit",
                                icon: icondata::LuPencil,
                                act: Callback::new(move |()| {
                                    error.set(None);
                                    form.set(Some(McpEdit::edit(&edited)));
                                }),
                                danger: false,
                                note: None,
                            },
                            MenuItem {
                                id: if toggled.1 { "enable" } else { "disable" },
                                label: if toggled.1 { "Turn on" } else { "Turn off" },
                                icon: if toggled.1 { icondata::LuPlay } else { icondata::LuPause },
                                act: Callback::new(move |()| workspace.toggle_mcp(&toggled.0, toggled.1)),
                                danger: false,
                                note: None,
                            },
                            MenuItem {
                                id: "remove",
                                label: "Remove",
                                icon: icondata::LuTrash2,
                                act: Callback::new(move |()| workspace.remove_mcp(&removed)),
                                danger: true,
                                note: None,
                            },
                        ]
                    }
                };
                view! {
                    <div class="mcp-server flex flex-col gap-1 border-b border-line px-1 py-3 last:border-b-0" data-server=name.clone()>
                        <div class="flex items-center gap-2">
                            <Glyph icon=icondata::LuPlug class="shrink-0 text-muted" />
                            <span class="min-w-0 truncate text-sm font-semibold">{name.clone()}</span>
                            <span class=format!("mcp-state {STATE}")>{mcp_state_label(server.state)}</span>
                            <span class="flex-1"></span>
                            <button type="button" class=format!("{BUTTON} h-8 text-xs") data-mcp-reconnect on:click=move |_| workspace.reconnect_mcp(&reconnected)>
                                {if idle { "Connect" } else { "Reconnect" }}
                            </button>
                            {super::row_menu::row_menu(menu, name.clone(), name.clone(), name.clone(), ICON_BUTTON, items)}
                        </div>
                        <span class=NOTE>
                            {format!(
                                "{} · {} · {}",
                                runtime_label(&server),
                                source_label(server.source),
                                server_tools_label(&server)
                            )}
                        </span>
                        <span class=format!("{NOTE} font-mono whitespace-pre-wrap break-all")>{server_definition_display(&server)}</span>
                        {server.message.clone().map(|message| if needs_auth || idle {
                            // Why it waits for a sign-in or stopped, not a
                            // failure.
                            view! { <span class=format!("{NOTE} whitespace-pre-wrap break-words") data-mcp-message>{message}</span> }.into_any()
                        } else {
                            view! { <span class=ERROR data-mcp-message>{message}</span> }.into_any()
                        })}
                        {needs_auth.then(|| sign_in_offer(workspace, &server))}
                        {refusal.clone().map(|refusal| view! { <span class=NOTE>{refusal}</span> })}
                    </div>
                }
            })
            .collect_view()
            .into_any(),
    }
    };
    view! {
        {super::view_header(
            "MCP servers",
            "Tools from outside cookie, offered to every session; a session can turn any of them off.",
            view! {
                <button
                    type="button"
                    id="mcp-new"
                    class=PRIMARY
                    on:click=move |_| {
                        error.set(None);
                        form.set(Some(McpEdit::add(None)));
                    }
                >
                    <Glyph icon=icondata::LuPlus />
                    "Add a server"
                </button>
            },
        )}
        {move || sign_in_outcome(workspace)}
        {move || sign_ins(workspace)}
        <div class="flex flex-col rounded-xl bg-raised px-3 shadow-[0_0_0_1px_var(--color-line)]" data-mcp-list>{list}</div>
        {move || form.get().map(|edit| {
            edit_dialog("mcp-form", move || form.set(None), mcp_form(workspace, form, persist, error, edit))
        })}
    }
}

/// What a server that needs authorization offers: signing in from the
/// page when the daemon takes the page as the redirect, else the commands
/// that can.
fn sign_in_offer(workspace: Workspace, server: &cookie_agent_protocol::McpServerInfo) -> AnyView {
    let name = server.name.clone();
    if !cookie_agent_client_state::mcp::is_global(server) {
        return view! {
            <span class="mcp-auth text-sm">
                "Only the daemon's own (global) MCP servers can sign in."
            </span>
        }
        .into_any();
    }
    if !workspace.can_sign_in.get_untracked() {
        return view! {
            <span class="mcp-auth text-sm">
                {format!(
                    "This server needs authorization: run `cookie mcp auth {name}` on a machine with a browser, or authorize it from the TUI."
                )}
            </span>
        }
        .into_any();
    }
    let warns = browser::page_href().is_some_and(|page| crate::oauth::warns_about_http(&page));
    let waiting = workspace
        .sign_ins
        .get_untracked()
        .iter()
        .any(|(_, waiting)| *waiting == name);
    view! {
        <div class="mcp-auth flex flex-col items-start gap-2">
            <span class="text-sm">
                {if waiting {
                    "Waiting for you to finish signing in, above."
                } else {
                    "This server needs you to sign in."
                }}
            </span>
            {warns.then(|| view! {
                <p class=format!("{NOTE} flex items-start gap-1.5") data-https-warning>
                    <Glyph icon=icondata::LuTriangleAlert class="mt-0.5 shrink-0 text-accent" />
                    <span>
                        "This page is on plain http away from this machine, and most sign-in servers refuse to send you back to such an address. Put the daemon behind https, for example with "
                        <code>"tailscale serve"</code>
                        ", as the "
                        <a
                            href=format!("{}daemon/remote-access/", crate::machines::DOCS)
                            target="_blank"
                            rel="noopener noreferrer"
                            class="font-bold text-accent underline-offset-2 hover:underline"
                        >
                            "remote access guide"
                        </a>
                        " shows. Some servers allow it, so you can still try."
                    </span>
                </p>
            })}
            <button
                type="button"
                class=if waiting { BUTTON } else { PRIMARY }
                data-mcp-sign-in
                on:click=move |_| workspace.sign_in_mcp(name.clone())
            >
                <Glyph icon=icondata::LuLogIn />
                {if waiting { "Open the sign-in again" } else { "Sign in" }}
            </button>
        </div>
    }
    .into_any()
}

/// How the last sign-in ended, above the servers.
fn sign_in_outcome(workspace: Workspace) -> impl IntoView {
    workspace.sign_in_outcome.get().map(|outcome| {
        let ok = outcome.is_ok();
        let text = match outcome {
            Ok(server) => view! { "Signed in to " <code class="font-mono font-bold">{server}</code> }.into_any(),
            Err(error) => error.into_any(),
        };
        view! {
            <div
                id="mcp-sign-in-outcome"
                role="status"
                data-outcome=if ok { "signed-in" } else { "failed" }
                class=if ok {
                    "flex items-start gap-2 rounded-md border border-accent bg-surface-2 px-3 py-2 text-sm"
                } else {
                    ERROR
                }
            >
                {ok.then(|| view! { <Glyph icon=icondata::LuCircleCheck class="mt-0.5 shrink-0 text-accent" /> })}
                <span class="min-w-0 flex-1 whitespace-pre-wrap break-words">{text}</span>
            </div>
        }
    })
}

/// The sign-ins this browser started that still wait: each can be
/// finished with the address the browser landed on, or cancelled.
fn sign_ins(workspace: Workspace) -> impl IntoView {
    let waiting = workspace.sign_ins.get();
    (!waiting.is_empty()).then(|| {
        let entries = waiting
            .into_iter()
            .map(|(state, server)| {
                let pasted = RwSignal::new(String::new());
                let finish = {
                    let (server, state) = (server.clone(), state.clone());
                    move || {
                        let address = pasted.get_untracked().trim().to_owned();
                        if !address.is_empty() {
                            workspace.finish_sign_in(server.clone(), address, Some(state.clone()));
                        }
                    }
                };
                let submit = finish.clone();
                let cancelled = (server.clone(), state.clone());
                view! {
                    <div class=format!("{CONFIRM} mb-2") data-sign-in=server.clone()>
                        <span class="flex items-center gap-2 text-sm font-bold">
                            <Glyph icon=icondata::LuRefreshCw class="animate-spin text-accent" />
                            {format!("Signing in to {server}")}
                        </span>
                        <span class=NOTE>
                            "Finish in the tab that opened. If the sign-in ends on a page that cannot continue here, such as another browser or a phone's browser, paste the address you landed on."
                        </span>
                        <label class="flex flex-col gap-1">
                            <span class="sr-only">"Paste the address you landed on"</span>
                            <input
                                type="url"
                                class=FIELD
                                data-sign-in-paste
                                placeholder="Paste the address you landed on"
                                autocomplete="off"
                                spellcheck="false"
                                prop:value=move || pasted.get()
                                on:input=move |event| pasted.set(event_target_value(&event))
                                on:keydown=move |event| {
                                    if event.key() == "Enter" {
                                        submit();
                                    }
                                }
                            />
                        </label>
                        <div class="flex flex-wrap gap-2">
                            <button
                                type="button"
                                class=PRIMARY
                                data-sign-in-finish
                                disabled=move || pasted.get().trim().is_empty()
                                on:click=move |_| finish()
                            >
                                "Finish sign-in"
                            </button>
                            <button
                                type="button"
                                class=BUTTON
                                data-sign-in-cancel
                                on:click=move |_| workspace.cancel_sign_in(cancelled.0.clone(), cancelled.1.clone())
                            >
                                "Cancel"
                            </button>
                        </div>
                    </div>
                }
            })
            .collect_view();
        view! { <section id="mcp-sign-ins" aria-label="Sign-ins in progress">{entries}</section> }
    })
}

/// An MCP server form open: its fields, the server it edits, and, for a
/// new one, the runtime it goes to (`global` when `None`).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct McpEdit {
    pub(crate) fields: McpFields,
    pub(crate) editing: Option<cookie_agent_protocol::McpServerInfo>,
    pub(crate) runtime: Option<cookie_agent_protocol::RuntimeId>,
}

impl McpEdit {
    pub(crate) fn add(runtime: Option<cookie_agent_protocol::RuntimeId>) -> Self {
        Self {
            fields: McpFields::add(),
            editing: None,
            runtime,
        }
    }

    pub(crate) fn edit(server: &cookie_agent_protocol::McpServerInfo) -> Self {
        Self {
            fields: McpFields::edit(server),
            editing: Some(server.clone()),
            runtime: Some(server.runtime_id.clone()),
        }
    }

    /// The runtime other than `global` the server is on, if it is.
    fn table_runtime(&self) -> Option<&cookie_agent_protocol::RuntimeId> {
        self.runtime
            .as_ref()
            .filter(|runtime| runtime.as_str() != cookie_agent_protocol::RuntimeId::GLOBAL)
    }
}

pub(crate) fn mcp_form(
    workspace: Workspace,
    form: RwSignal<Option<McpEdit>>,
    persist: RwSignal<PersistChoice>,
    error: RwSignal<Option<String>>,
    edit: McpEdit,
) -> impl IntoView {
    let McpEdit {
        fields,
        editing,
        runtime,
    } = edit.clone();
    let on_runtime = edit.table_runtime().cloned();
    let transport = RwSignal::new(fields.transport);
    let enabled = RwSignal::new(fields.enabled);
    let always_load = RwSignal::new(fields.always_load);
    let instructions = RwSignal::new(fields.instructions);
    let extras = RwSignal::new(fields.extras.clone());
    // One copy for the runtime, shared by its workspaces.
    let shared = RwSignal::new(
        editing
            .as_ref()
            .and_then(|server| server.definition.scope)
            .is_some_and(|scope| scope == cookie_agent_protocol::McpServerScope::Runtime),
    );
    let editing_name = editing.as_ref().map(|server| server.name.clone());
    let submit = move || {
        let mut fields = McpFields {
            name: field_value("mcp-name"),
            transport: fields.transport,
            endpoint: field_value("mcp-endpoint"),
            extras: field_value("mcp-extras"),
            environment: field_value("mcp-env"),
            cwd: field_value("mcp-cwd"),
            enabled: enabled.get_untracked(),
            include_tools: field_value("mcp-include-tools"),
            exclude_tools: field_value("mcp-exclude-tools"),
            always_load: always_load.get_untracked(),
            always_load_tools: field_value("mcp-always-load-tools"),
            instructions: instructions.get_untracked(),
        };
        fields.transport = transport.get_untracked();
        if fields.transport == McpTransport::Http {
            fields.environment = "{}".into();
        }
        let scope = Some(if shared.get_untracked() {
            cookie_agent_protocol::McpServerScope::Runtime
        } else {
            cookie_agent_protocol::McpServerScope::Workspace
        });
        match workspace.submit_mcp(
            fields,
            editing.clone(),
            persist.get_untracked(),
            runtime.clone(),
            scope,
        ) {
            Ok(()) => form.set(None),
            Err(message) => error.set(Some(message)),
        }
    };
    view! {
        <p class="text-sm font-bold">
            {match (editing_name.is_some(), &on_runtime) {
                (true, Some(runtime)) => format!("Edit MCP server on {runtime}"),
                (true, None) => "Edit MCP server".to_owned(),
                (false, Some(runtime)) => format!("New MCP server on {runtime}"),
                (false, None) => "New MCP server".to_owned(),
            }}
        </p>
        <label class="flex flex-col gap-1 text-sm">
            <span>"Name"</span>
            <input type="text" id="mcp-name" class=FIELD value=fields.name.clone() />
            {editing_name.is_some().then(|| view! { <span class=NOTE>"A new name renames the server."</span> })}
        </label>
        <label class="flex flex-col gap-1 text-sm">
            <span>"Transport"</span>
            <select
                id="mcp-transport"
                class=FIELD
                on:change=move |event| {
                    let next = if event_target_value(&event) == "http" { McpTransport::Http } else { McpTransport::Stdio };
                    if next != transport.get_untracked() {
                        transport.set(next);
                        extras.set(next.extras().1.to_owned());
                    }
                }
            >
                <option value="stdio" selected=fields.transport == McpTransport::Stdio>"stdio"</option>
                <option value="http" selected=fields.transport == McpTransport::Http>"http"</option>
            </select>
        </label>
        <label class="flex flex-col gap-1 text-sm">
            <span>{move || if transport.get() == McpTransport::Stdio { "Command" } else { "URL" }}</span>
            <input type="text" id="mcp-endpoint" class=FIELD value=fields.endpoint.clone() />
        </label>
        <label class="flex flex-col gap-1 text-sm">
            <span>{move || transport.get().extras().0}</span>
            <input type="text" id="mcp-extras" class=FIELD prop:value=move || extras.get() on:input=move |event| extras.set(event_target_value(&event)) />
        </label>
        <Show when=move || transport.get() == McpTransport::Stdio>
            <label class="flex flex-col gap-1 text-sm">
                <span>"Environment JSON object"</span>
                <input type="text" id="mcp-env" class=FIELD value=fields.environment.clone() />
            </label>
            <label class="flex flex-col gap-1 text-sm">
                <span>"Working directory"</span>
                <input type="text" id="mcp-cwd" class=FIELD value=fields.cwd.clone() />
            </label>
        </Show>
        <label class="flex flex-col gap-1 text-sm">
            <span>"Include tools"</span>
            <input type="text" id="mcp-include-tools" class=FIELD placeholder="every tool" value=fields.include_tools.clone() />
            <span class=NOTE>"Patterns over the server's tool names, comma-separated; * and ? match like permission patterns"</span>
        </label>
        <label class="flex flex-col gap-1 text-sm">
            <span>"Exclude tools"</span>
            <input type="text" id="mcp-exclude-tools" class=FIELD value=fields.exclude_tools.clone() />
        </label>
        <label class="flex flex-col gap-1 text-sm">
            <span>"Always load tools"</span>
            <input type="text" id="mcp-always-load-tools" class=FIELD value=fields.always_load_tools.clone() />
            <span class=NOTE>"Tools sent up front rather than deferred, as patterns"</span>
        </label>
        <label class="flex min-h-11 items-center gap-2 text-sm">
            <input type="checkbox" id="mcp-always-load" class="h-5 w-5" prop:checked=move || always_load.get() on:change=move |_| always_load.update(|on| *on = !*on) />
            <span>"Always load every tool"</span>
        </label>
        <label class="flex min-h-11 items-center gap-2 text-sm">
            <input type="checkbox" id="mcp-instructions" class="h-5 w-5" prop:checked=move || instructions.get() on:change=move |_| instructions.update(|on| *on = !*on) />
            <span>"Show the server's instructions with its tools"</span>
        </label>
        <label class="flex min-h-11 items-center gap-2 text-sm">
            <input type="checkbox" id="mcp-enabled" class="h-5 w-5" prop:checked=move || enabled.get() on:change=move |_| enabled.update(|on| *on = !*on) />
            <span>"Enabled"</span>
        </label>
        {on_runtime.is_some().then(|| view! {
            <label class="flex min-h-11 items-center gap-2 text-sm">
                <input type="checkbox" id="mcp-shared" class="h-5 w-5" prop:checked=move || shared.get() on:change=move |_| shared.update(|on| *on = !*on) />
                <span>"One for the runtime, shared by its workspaces (a browser, say)"</span>
            </label>
        })}
        <label class="flex flex-col gap-1 text-sm" class:hidden=on_runtime.is_some()>
            <span>"Keep it"</span>
            <select
                id="mcp-persist"
                class=FIELD
                on:change=move |event| {
                    persist.set(if event_target_value(&event) == "user" { PersistChoice::User } else { PersistChoice::Runtime });
                }
            >
                <option value="runtime" selected=move || persist.get() == PersistChoice::Runtime>{PersistChoice::Runtime.label()}</option>
                <option value="user" selected=move || persist.get() == PersistChoice::User>{PersistChoice::User.label()}</option>
            </select>
        </label>
        {move || error.get().map(|message| view! { <p class=ERROR>{message}</p> })}
        <div class="flex gap-2">
            <button type="button" id="mcp-save" class=PRIMARY on:click=move |_| submit()>
                "Save"
            </button>
            <button type="button" class=BUTTON on:click=move |_| form.set(None)>
                "Cancel"
            </button>
        </div>
    }
}

// ---- /connect --------------------------------------------------------------

/// The same page-wide request from Settings and the Cookie model menu.
pub(super) fn refresh_models(workspace: Workspace, alongside: Option<AnyView>) -> impl IntoView {
    let in_menu = alongside.is_some();
    let pending = move || {
        workspace
            .catalog_refresh
            .with(|state| matches!(state, CatalogRefresh::Pending))
    };
    let status = Memo::new(move |_| {
        workspace.catalog_refresh.with(|state| match state {
            CatalogRefresh::Idle => ("idle", String::new(), NOTE),
            CatalogRefresh::Pending => ("pending", "Refreshing models…".into(), NOTE),
            CatalogRefresh::Finished(Ok(result)) => {
                let unavailable = result.models_dev == CatalogRefreshOutcome::Unavailable
                    || result.chatgpt == CatalogRefreshOutcome::Unavailable;
                (
                    if unavailable {
                        "unavailable"
                    } else {
                        "finished"
                    },
                    catalog_refresh_status(result),
                    if unavailable { WARNING } else { NOTE },
                )
            }
            CatalogRefresh::Finished(Err(error)) => {
                ("failed", format!("Model refresh failed: {error}"), WARNING)
            }
        })
    });
    view! {
        <div class="flex flex-col items-start gap-1">
            <div class="flex w-full items-start">
                {alongside}
                <Show when=move || workspace.supports_catalog_refresh.get()>
                    // aria-disabled keeps the button focused while the request runs.
                    <button
                        type="button"
                        class=if in_menu { format!("{ICON_BUTTON} mr-1 gap-1 px-2 text-xs font-medium") } else { PRIMARY.into() }
                        class:cursor-progress=pending
                        aria-disabled=move || pending().to_string()
                        aria-label="Refresh models"
                        title="Refresh models"
                        data-refresh-models
                        on:click=move |_| workspace.refresh_model_catalog()
                    >
                        <span class=move || if pending() { "animate-spin motion-reduce:animate-none" } else { "" }>
                            <Glyph icon=icondata::LuRefreshCw />
                        </span>
                        <span class=in_menu.then_some("max-sm:sr-only")>"Refresh models"</span>
                    </button>
                </Show>
            </div>
            <Show when=move || workspace.supports_catalog_refresh.get()>
                <p role="status" aria-atomic="true"
                    data-refresh-status=move || status.with(|(state, _, _)| *state)
                    class=move || status.with(|(_, _, class)| *class)
                >
                    {move || status.with(|(_, text, _)| text.clone())}
                </p>
            </Show>
        </div>
    }
}

/// The providers a first run offers before the rest, by id, with what each
/// is: ChatGPT's sign-in and OpenAI's API key are separate providers. Only
/// those the catalog has show.
const FEATURED_PROVIDERS: [(&str, &str, &str); 6] = [
    ("anthropic", "Claude models · API key", "#c96442"),
    (
        "chatgpt",
        "Sign in with your ChatGPT plan · no API key",
        "#0d0d0d",
    ),
    ("openai", "GPT models · API key", "#10a37f"),
    ("google", "Gemini models · API key", "#4285f4"),
    ("openrouter", "One key, many providers", "#6467f2"),
    (
        "lmstudio",
        "Models on this machine, through LM Studio",
        "#3f3f46",
    ),
];

/// The featured providers as rows: a tile with the provider's initial (a
/// chip for a local one), its name and what it is, and what a press does
/// (Connect, Sign in, Set up, or Manage once connected).
fn featured_rows(
    workspace: Workspace,
    open: RwSignal<Option<ProviderDescriptor>>,
    confirm_disconnect: RwSignal<bool>,
) -> impl IntoView {
    move || {
        let providers = workspace.providers();
        FEATURED_PROVIDERS
            .iter()
            .filter_map(|(id, what, colour)| {
                let provider = providers.iter().find(|provider| provider.id.as_str() == *id)?.clone();
                let state = row_state(&provider, &[], None);
                let connected = matches!(state, ProviderRowState::ConnectedReconnect | ProviderRowState::Configured);
                let action = if connected {
                    "Manage"
                } else if cookie_agent_client_state::providers::sign_in_method(&provider).is_some() {
                    "Sign in"
                } else if *id == "lmstudio" {
                    "Set up"
                } else {
                    "Connect"
                };
                let name = provider.display_name.to_string();
                let initial = name.chars().next().unwrap_or('?').to_uppercase().to_string();
                let local = *id == "lmstudio";
                let picked = provider.clone();
                Some(view! {
                    <button
                        type="button"
                        class="flex min-h-14 w-full items-center gap-3 rounded-xl border border-line bg-raised px-3 py-2.5 text-left transition-colors hover:bg-hover active:bg-press"
                        data-provider=provider.id.to_string()
                        data-featured-provider
                        on:click=move |_| {
                            confirm_disconnect.set(false);
                            open.set(Some(picked.clone()));
                        }
                    >
                        <span
                            class="inline-flex size-9 shrink-0 items-center justify-center rounded-lg text-sm font-bold text-white"
                            style=format!("background: {colour}")
                            aria-hidden="true"
                        >
                            {if local {
                                view! { <Glyph icon=icondata::LuCpu /> }.into_any()
                            } else {
                                initial.into_any()
                            }}
                        </span>
                        <span class="flex min-w-0 flex-1 flex-col">
                            <span class="flex min-w-0 items-center gap-1.5 text-sm font-semibold">
                                <span class="truncate">{name}</span>
                                {connected.then(|| view! { <Glyph icon=icondata::LuCircleCheck class="text-ok" /> })}
                            </span>
                            <span class="truncate text-xs text-muted">
                                {if connected { "Connected".to_owned() } else { (*what).to_owned() }}
                            </span>
                        </span>
                        <span
                            class=if action == "Sign in" && !connected {
                                "shrink-0 rounded-lg bg-accent px-3 py-1.5 text-xs font-semibold text-on-accent"
                            } else {
                                "shrink-0 rounded-lg border border-line-2 px-3 py-1.5 text-xs font-medium"
                            }
                            aria-hidden="true"
                        >
                            {action}
                        </span>
                    </button>
                })
            })
            .collect_view()
    }
}

/// The provider list: every provider of the catalog, searchable, each
/// opening its connect form. `featured` (the first run's) shows the common
/// providers first and the rest behind **All providers…**.
pub fn connect_sheet(workspace: Workspace, refresh: bool, featured: bool) -> impl IntoView {
    let search = RwSignal::new(String::new());
    let open = RwSignal::new(None::<ProviderDescriptor>);
    let confirm_disconnect = RwSignal::new(false);
    let all = RwSignal::new(!featured);
    view! {
        {move || match open.get() {
            Some(provider) => provider_view(workspace, provider, open, confirm_disconnect).into_any(),
            None if !all.get() => view! {
                <div class="flex flex-col gap-2" data-featured-providers>
                    {featured_rows(workspace, open, confirm_disconnect)}
                    <button
                        type="button"
                        class="inline-flex min-h-11 items-center justify-center gap-2 self-center rounded-lg px-3 text-sm text-fg-2 hover:bg-hover active:bg-press"
                        data-all-providers
                        on:click=move |_| all.set(true)
                    >
                        <Glyph icon=icondata::LuSearch />
                        "All providers…"
                    </button>
                </div>
            }
            .into_any(),
            None => view! {
                {refresh.then(|| refresh_models(workspace, None))}
                <input
                    type="search"
                    id="provider-search"
                    class=FIELD
                    placeholder="Search providers"
                    prop:value=move || search.get()
                    on:input=move |event| search.set(event_target_value(&event))
                />
                {move || workspace
                    .with_runtime(|runtime| runtime.snapshot().map(catalog_status_line))
                    .map(|line| view! { <p class=NOTE>{line}</p> })}
                {move || {
                    let query = search.get().trim().to_lowercase();
                    let operations = workspace.provider_operations.get();
                    workspace
                        .providers()
                        .into_iter()
                        .filter(|provider| {
                            query.is_empty()
                                || provider.id.as_str().to_lowercase().contains(&query)
                                || provider.display_name.to_string().to_lowercase().contains(&query)
                        })
                        .map(|provider| {
                            let operation = operations.get(&provider.id).cloned();
                            let state = row_state(&provider, &[], operation.as_ref());
                            let detail = match (&operation, state) {
                                (Some(ProviderOperation::InProgress(action)), _) => {
                                    format!("{} in progress…", action_name(*action))
                                }
                                (Some(ProviderOperation::Error { message, .. }), _) => format!("error · {message}"),
                                (_, ProviderRowState::Unsupported) => "unsupported".into(),
                                (_, ProviderRowState::ConnectedReconnect) => "connected".into(),
                                (_, ProviderRowState::Configured) => "configured in config.toml".into(),
                                (_, ProviderRowState::Removed) => "removed from the current catalog".into(),
                                _ => "disconnected".into(),
                            };
                            let note = unusable_models_note(&provider);
                            let picked = provider.clone();
                            view! {
                                <button
                                    type="button"
                                    class=ROW
                                    data-provider=provider.id.to_string()
                                    on:click=move |_| {
                                        confirm_disconnect.set(false);
                                        open.set(Some(picked.clone()));
                                    }
                                >
                                    <span class="flex w-full items-center gap-2">
                                        <span class="min-w-0 flex-1 truncate text-sm font-bold">
                                            {provider.display_name.to_string()}
                                            " "
                                            <span class=PROVIDER_ID>{provider.id.to_string()}</span>
                                        </span>
                                        {matches!(state, ProviderRowState::ConnectedReconnect | ProviderRowState::Configured).then(|| view! {
                                            <Glyph icon=icondata::LuPlug class="text-ok" />
                                        })}
                                    </span>
                                    <span class=NOTE>{detail}</span>
                                    {note.map(|note| view! { <span class=NOTE>{note}</span> })}
                                </button>
                            }
                        })
                        .collect_view()
                }}
            }
                .into_any(),
        }}
    }
}

/// A provider id beside its name, in small type.
const PROVIDER_ID: &str = "font-mono text-xs font-normal text-muted";

/// A provider's name with its id beside it.
fn provider_heading(provider: &ProviderDescriptor) -> impl IntoView + use<> {
    view! {
        <p class="text-sm font-bold">
            {provider.display_name.to_string()}
            " "
            <span class=PROVIDER_ID>{provider.id.to_string()}</span>
        </p>
    }
}

/// The usable models a provider offers, each by name with its id beside it;
/// nothing while it offers none.
fn provider_models_list(workspace: Workspace, provider: ProviderDescriptor) -> impl IntoView {
    move || {
        let models = workspace.models();
        let listed = provider_models(&provider, &models);
        (!listed.is_empty()).then(|| {
            let rows = listed
                .iter()
                .map(|model| {
                    let id = model.key.model_id().to_string();
                    let name = (model.display_name != id).then(|| model.display_name.clone());
                    view! {
                        <li class="flex min-w-0 items-baseline gap-2 py-0.5" data-model=model.key.to_string()>
                            {name.map(|name| view! { <span class="min-w-0 truncate text-sm">{name}</span> })}
                            <span class="min-w-0 truncate font-mono text-xs text-muted">{id}</span>
                        </li>
                    }
                })
                .collect_view();
            view! {
                <section class="flex flex-col gap-1" id="provider-models">
                    <h3 class="text-xs font-bold uppercase tracking-wide text-muted">
                        {format!("Models ({})", listed.len())}
                    </h3>
                    <ul class="max-h-64 overflow-y-auto rounded-lg px-3 py-1 shadow-[inset_0_0_0_1px_var(--color-line-2)]">
                        {rows}
                    </ul>
                </section>
            }
        })
    }
}

/// A provider whose connection is a browser sign-in: the sign-in button,
/// then either "finish in the new tab" or the paste-back field.
fn sign_in_view(
    workspace: Workspace,
    provider: ProviderDescriptor,
    method: cookie_agent_protocol::SignInMethodDescriptor,
    open: RwSignal<Option<ProviderDescriptor>>,
    confirm_disconnect: RwSignal<bool>,
) -> impl IntoView {
    use crate::workspace::{PASTE_BACK_STEPS, ProviderSignIn, page_on_loopback};

    let summary = model_counts_summary(&provider);
    let status = cookie_agent_client_state::providers::sign_in_status(&provider)
        .unwrap_or_else(|| "not signed in".to_owned());
    let connected = provider.durable_connection.is_some();
    let state = RwSignal::new(ProviderSignIn::Idle);
    let pastes_back = !page_on_loopback();
    let begin_provider = provider.clone();
    let finish_id = provider.id.clone();
    let cancel_id = provider.id.clone();
    let disconnect_provider = provider.clone();
    // A sign-in the daemon caught itself ends when the account shows up.
    let watched = provider.id.clone();
    let was_connected = provider
        .sign_in_account
        .as_ref()
        .filter(|account| !account.sign_in_required)
        .and_then(|account| account.email.clone());
    Effect::new(move |_| {
        let account = workspace.providers().into_iter().find_map(|listed| {
            (listed.id == watched)
                .then(|| listed.sign_in_account.clone())
                .flatten()
        });
        if matches!(
            state.get_untracked(),
            ProviderSignIn::Waiting {
                caught_by_daemon: true,
                ..
            }
        ) && account
            .is_some_and(|account| !account.sign_in_required && account.email != was_connected)
        {
            state.set(ProviderSignIn::Idle);
            open.set(None);
        }
    });
    view! {
        {provider_heading(&provider)}
        <p class=NOTE>{summary}</p>
        {provider_models_list(workspace, provider.clone())}
        <p class="text-sm" id="provider-sign-in-status">{status}</p>
        {move || match state.get() {
            // Told before the sign-in starts, so the tab that fails to load
            // is no surprise.
            ProviderSignIn::Idle => pastes_back.then(|| view! {
                <p class=NOTE id="provider-sign-in-steps">{PASTE_BACK_STEPS}</p>
            }.into_any()),
            ProviderSignIn::Waiting { caught_by_daemon: true, authorization_url } => Some(view! {
                <p class=NOTE>"Finish signing in in the new tab. "
                    <a class="underline" href=authorization_url target="_blank" rel="noopener">"Open it again"</a>
                </p>
            }.into_any()),
            ProviderSignIn::Waiting { caught_by_daemon: false, authorization_url } => Some(view! {
                <p class=NOTE>"Sign in in the new tab. "
                    <a class="underline" href=authorization_url target="_blank" rel="noopener">"Open it again"</a>
                </p>
                <p class=NOTE id="provider-sign-in-steps">{PASTE_BACK_STEPS}</p>
                <label class="flex flex-col gap-1 text-sm">
                    <span>"Address the tab could not load"</span>
                    <input type="text" id="provider-sign-in-callback" class=FIELD autocomplete="off" spellcheck="false" />
                </label>
                <button type="button" id="provider-sign-in-finish" class=PRIMARY on:click={
                    let provider_id = finish_id.clone();
                    move |_| {
                        let pasted = field_value("provider-sign-in-callback");
                        if !pasted.trim().is_empty() {
                            workspace.finish_provider_sign_in(provider_id.clone(), pasted.trim().to_owned(), state, move || open.set(None));
                        }
                    }
                }>"Finish sign-in"</button>
            }.into_any()),
            ProviderSignIn::Failed(message) => Some(view! {
                <p class=ERROR id="provider-error">{message}</p>
            }.into_any()),
        }}
        <div class="flex flex-wrap gap-2">
            <button type="button" id="provider-sign-in" class=PRIMARY on:click={
                let provider = begin_provider.clone();
                move |_| workspace.sign_in_provider(provider.clone(), state)
            }>
                <Glyph icon=icondata::LuPlug />
                {if connected { format!("{} again", method.display_name) } else { method.display_name.to_string() }}
            </button>
            <button type="button" class=BUTTON on:click=move |_| {
                if matches!(state.get_untracked(), ProviderSignIn::Waiting { .. }) {
                    workspace.cancel_provider_sign_in(cancel_id.clone(), state);
                }
                open.set(None);
            }>"Cancel"</button>
            <Show when=move || connected>
                <button type="button" id="provider-disconnect" class=BUTTON on:click=move |_| confirm_disconnect.set(true)>
                    "Sign out"
                </button>
            </Show>
        </div>
        <Show when=move || confirm_disconnect.get()>
            <div class=CONFIRM>
                <p class="text-sm">"Sign out and revoke this sign-in?"</p>
                <div class="flex gap-2">
                    <button type="button" id="provider-disconnect-confirm" class=PRIMARY on:click={
                        let provider = disconnect_provider.clone();
                        move |_| {
                            confirm_disconnect.set(false);
                            open.set(None);
                            workspace.disconnect_provider(provider.clone());
                        }
                    }>
                        "Sign out"
                    </button>
                    <button type="button" class=BUTTON on:click=move |_| confirm_disconnect.set(false)>"Keep it"</button>
                </div>
            </div>
        </Show>
    }
}

/// A provider's connect form, or its details when it cannot be connected.
/// Credentials stay in their password fields: they are read once when the
/// form is sent and never kept in the page's state.
fn provider_view(
    workspace: Workspace,
    provider: ProviderDescriptor,
    open: RwSignal<Option<ProviderDescriptor>>,
    confirm_disconnect: RwSignal<bool>,
) -> impl IntoView {
    let state = row_state(&provider, &[], None);
    let summary = model_counts_summary(&provider);
    let back = move |_| open.set(None);
    if state == ProviderRowState::Unsupported {
        let reason = provider
            .support
            .reason
            .as_ref()
            .map_or_else(|| "unsupported".to_owned(), ToString::to_string);
        return view! {
            {provider_heading(&provider)}
            <p class="text-sm">{reason}</p>
            <p class=NOTE>{summary}</p>
            <button type="button" class=BUTTON on:click=back>"Back"</button>
        }
        .into_any();
    }
    if let Some(method) = cookie_agent_client_state::providers::sign_in_method(&provider).cloned() {
        return sign_in_view(workspace, provider, method, open, confirm_disconnect).into_any();
    }
    let Some(initial) = initial_auth_method(&provider).cloned() else {
        return view! {
            <p class="text-sm">"This provider has no store-backed authentication form."</p>
            <button type="button" class=BUTTON on:click=back>"Back"</button>
        }
        .into_any();
    };
    let method = RwSignal::new(initial.id.clone());
    let error = RwSignal::new(None::<String>);
    let submitted = RwSignal::new(false);
    let reconnect = provider.durable_connection.is_some();
    // Credentials from config.toml win over any stored connection: the form
    // only stores one for when they are removed.
    let configured = (state == ProviderRowState::Configured)
        .then(|| cookie_agent_client_state::providers::configured_in_config_note(&provider));
    let provider_id = provider.id.clone();
    // A connect that finished without an error closes the form.
    Effect::new(move |_| {
        let operation = workspace
            .provider_operations
            .with(|operations| operations.get(&provider_id).cloned());
        if !submitted.get_untracked() {
            return;
        }
        match operation {
            None => {
                submitted.set(false);
                open.set(None);
            }
            Some(ProviderOperation::Error { message, .. }) => {
                submitted.set(false);
                error.set(Some(message));
            }
            Some(ProviderOperation::InProgress(_)) => {}
        }
    });
    let methods = provider.auth_methods.clone();
    let credential_methods = provider.auth_methods.clone();
    let setup_fields = provider.setup_fields.clone();
    let form_provider = provider.clone();
    let submit = move || {
        let provider = form_provider.clone();
        let Some(auth) = provider
            .auth_methods
            .iter()
            .find(|candidate| candidate.id == method.get_untracked())
            .cloned()
        else {
            return;
        };
        let typed_setup = provider
            .setup_fields
            .iter()
            .enumerate()
            .map(|(index, field)| (field, field_value(&format!("setup-{index}"))))
            .collect::<Vec<_>>();
        let setup = match setup_values(
            &typed_setup
                .iter()
                .map(|(field, value)| (*field, value.as_str()))
                .collect::<Vec<_>>(),
        ) {
            Ok(values) => values,
            Err(message) => {
                error.set(Some(format!("Invalid public setup: {message}")));
                return;
            }
        };
        let typed = auth
            .credentials
            .iter()
            .enumerate()
            .map(|(index, field)| (field, field_value(&format!("credential-{index}"))))
            .collect::<Vec<_>>();
        let credentials = credential_values(
            &typed
                .iter()
                .map(|(field, value)| (*field, value.as_str()))
                .collect::<Vec<_>>(),
        );
        drop(typed);
        let credentials = match credentials {
            Ok(values) => values,
            Err(message) => {
                error.set(Some(format!("Invalid credentials: {message}")));
                return;
            }
        };
        error.set(None);
        match workspace.connect_provider(provider, auth.id.clone(), setup, credentials, reconnect) {
            Ok(()) => submitted.set(true),
            Err(message) => error.set(Some(message)),
        }
    };
    let disconnect_provider = provider.clone();
    let stores_only = configured.is_some();
    view! {
        {provider_heading(&provider)}
        <p class=NOTE>{summary}</p>
        {provider_models_list(workspace, provider.clone())}
        {configured.map(|note| view! { <p class="text-sm" id="provider-configured">{note}</p> })}
        <p class=NOTE>{cookie_agent_client_state::providers::DURABLE_PROVIDER_COPY}</p>
        <Show when={
            let count = methods.len();
            move || count > 1
        }>
            <label class="flex flex-col gap-1 text-sm">
                <span>"Authentication"</span>
                <select
                    id="provider-auth-method"
                    class=FIELD
                    on:change=move |event| {
                        if let Ok(id) = cookie_agent_protocol::AuthMethodId::new(event_target_value(&event)) {
                            method.set(id);
                        }
                    }
                >
                    {methods
                        .iter()
                        .map(|candidate| {
                            let id = candidate.id.clone();
                            view! {
                                <option value=candidate.id.to_string() selected=move || method.get() == id>
                                    {candidate.display_name.to_string()}
                                </option>
                            }
                        })
                        .collect_view()}
                </select>
            </label>
        </Show>
        {move || {
            let current = method.get();
            credential_methods
                .iter()
                .find(|candidate| candidate.id == current)
                .map(|auth| {
                    auth.credentials
                        .iter()
                        .enumerate()
                        .map(|(index, field)| view! {
                            <label class="flex flex-col gap-1 text-sm">
                                <span>{format!("{}{}", field.display_name, if field.required { "" } else { " (optional)" })}</span>
                                <input
                                    type="password"
                                    id=format!("credential-{index}")
                                    class=FIELD
                                    autocomplete="off"
                                    spellcheck="false"
                                />
                                <span class=NOTE>{field.help.to_string()}</span>
                            </label>
                        })
                        .collect_view()
                })
        }}
        {setup_fields
            .iter()
            .enumerate()
            .map(|(index, field)| view! {
                <label class="flex flex-col gap-1 text-sm">
                    <span>{format!("{}{}", field.display_name, if field.required { "" } else { " (optional)" })}</span>
                    <input
                        type="text"
                        id=format!("setup-{index}")
                        class=FIELD
                        value=initial_setup_text(&disconnect_provider, field)
                    />
                    <span class=NOTE>{field.help.to_string()}</span>
                </label>
            })
            .collect_view()}
        {move || error.get().map(|message| view! { <p class=ERROR id="provider-error">{message}</p> })}
        <div class="flex flex-wrap gap-2">
            <button type="button" id="provider-connect" class=PRIMARY on:click=move |_| submit()>
                <Glyph icon=icondata::LuPlug />
                {if stores_only {
                    "Store a connection"
                } else if reconnect {
                    "Reconnect"
                } else {
                    "Connect"
                }}
            </button>
            <button type="button" class=BUTTON on:click=back>"Cancel"</button>
            <Show when=move || reconnect>
                <button type="button" id="provider-disconnect" class=BUTTON on:click=move |_| confirm_disconnect.set(true)>
                    "Disconnect"
                </button>
            </Show>
        </div>
        <Show when=move || confirm_disconnect.get()>
            <div class=CONFIRM>
                <p class="text-sm">"Remove the stored connection and its credentials?"</p>
                <div class="flex gap-2">
                    <button type="button" id="provider-disconnect-confirm" class=PRIMARY on:click={
                        let provider = provider.clone();
                        move |_| {
                            confirm_disconnect.set(false);
                            open.set(None);
                            workspace.disconnect_provider(provider.clone());
                        }
                    }>
                        "Disconnect"
                    </button>
                    <button type="button" class=BUTTON on:click=move |_| confirm_disconnect.set(false)>"Keep it"</button>
                </div>
            </div>
        </Show>
    }
    .into_any()
}

// ---- /config ---------------------------------------------------------------

/// `config.toml`: the Settings view's Configuration section. The agent
/// documents are the Agents view ([`super::agents`]).
pub fn config_sheet(workspace: Workspace) -> impl IntoView {
    move || {
        if let Some(edit) = workspace
            .config_edit
            .get()
            .filter(|edit| edit.path == "config.toml")
        {
            let path = edit.path.clone();
            return view! {
                <div class=EDITOR_PAGE>
                <p class="font-mono text-sm font-bold" id="config-path">{path}</p>
                {move || workspace.config_error.get().map(|error| view! { <p class=ERROR id="config-error">{error}</p> })}
                <crate::code_editor::CodeArea
                    id="config-text"
                    text=Signal::stored(edit.text.clone())
                    language="toml"
                    line_numbers=true
                    class=EDITOR
                    on_save=Callback::new(move |()| workspace.apply_config(area_value("config-text")))
                />
                <div class=EDITOR_ACTIONS>
                    <button
                        type="button"
                        id="config-apply"
                        class=PRIMARY
                        on:click=move |_| workspace.apply_config(area_value("config-text"))
                    >
                        "Apply"
                    </button>
                    <button type="button" class=BUTTON on:click=move |_| workspace.config_edit.set(None)>
                        "Cancel"
                    </button>
                </div>
                </div>
            }
            .into_any();
        }
        let config = match workspace.config.get() {
            None => {
                return loading("Reading the configuration…").into_any();
            }
            Some(Err(error)) => return view! { <p class=ERROR>{error}</p> }.into_any(),
            Some(Ok(config)) => config,
        };
        let draft = workspace
            .config_drafts
            .with(|drafts| drafts.contains_key("config.toml"));
        view! {
            <div class="mx-auto flex w-full max-w-3xl flex-1 flex-col gap-2.5">
            <div class="flex flex-wrap items-center gap-2">
                <p class="mr-auto font-mono text-sm font-bold" id="config-path">"config.toml"</p>
                <div class="flex items-center gap-2" data-config-path="config.toml">
                    <button type="button" class=BUTTON on:click=move |_| workspace.edit_config("config.toml")>
                        <Glyph icon=icondata::LuFileText />
                        "Edit the file"
                        {draft.then(|| view! { <span class="text-xs text-accent">"not applied"</span> })}
                    </button>
                </div>
                <button type="button" id="config-reload" class=BUTTON on:click=move |_| workspace.reload_config()>
                    <Glyph icon=icondata::LuRefreshCw />
                    "Reload from disk"
                </button>
                // Beside the reload, so the parts it cannot apply are
                // applied where the configuration was changed; it
                // stands out while some wait for a restart.
                {move || workspace.can_restart.get().then(|| {
                    let needed = move || workspace.config_status.with(|status| {
                        status.as_ref().is_some_and(|status| !status.restart_required.is_empty())
                    });
                    view! {
                        <button
                            type="button"
                            id="restart-daemon"
                            class=move || if needed() { PRIMARY } else { BUTTON }
                            data-restart-needed=move || needed().then_some("")
                            on:click=move |_| workspace.ask_restart()
                        >
                            <Glyph icon=icondata::LuPower />
                            "Restart daemon"
                        </button>
                    }
                })}
            </div>
            {move || workspace.can_restart.get().then(|| {
                let parts = move || workspace.config_status.with(|status| {
                    status.as_ref().map(cookie_agent_client_state::restart::restart_parts).unwrap_or_default()
                });
                move || (!parts().is_empty()).then(|| view! { <p class=NOTE>{format!("Waiting for a restart: {}.", parts())}</p> })
            })}
            {move || workspace.config_error.get().map(|error| view! { <p class=ERROR id="config-error">{error}</p> })}
            {config.status.error.clone().map(|error| view! { <p class=ERROR>{format!("The running configuration has an error: {error}")}</p> })}
            // Diagnostics are amber callouts with their code drawn as code;
            // what the daemon's records mark is a quiet note
            // (docs/site/specs/web-polish.md, B5).
            {(!config.status.diagnostics.is_empty()).then(|| view! {
                <div class="flex flex-col gap-2" id="config-diagnostics">
                    {config.status.diagnostics.iter().map(|line| view! {
                        <div class=WARNING role="note">
                            <Glyph icon=icondata::LuTriangleAlert class="mt-0.5 shrink-0 text-warn" />
                            <p class="min-w-0 wrap-anywhere">{with_code(line)}</p>
                        </div>
                    }).collect_view()}
                </div>
            })}
            {(!config.status.native_compaction.is_empty() || !config.status.deferred_tools.is_empty()).then(|| view! {
                <ul class="flex flex-col gap-1 text-xs text-muted wrap-anywhere" id="config-records">
                    {cookie_agent_client_state::config::record_lines(&config.status).into_iter().map(|line| view! { <li>{line}</li> }).collect_view()}
                </ul>
            })}
            {super::config_form::config_form(workspace)}
            </div>
        }
        .into_any()
    }
}

// ---- /plugins --------------------------------------------------------------

pub fn plugins_sheet(workspace: Workspace) -> impl IntoView {
    move || {
        match workspace.plugins.get() {
        None => loading("Reading plugins…").into_any(),
        Some(Err(error)) => view! { <p class=ERROR>{error}</p> }.into_any(),
        Some(Ok(plugins)) if plugins.is_empty() => empty_state(
            icondata::LuPuzzle,
            "No plugins are configured. Add one under [plugins.<name>] in the config.",
        )
        .into_any(),
        Some(Ok(_)) if workspace.plugin_page.with(Option::is_some) => {
            plugin_page_frame(workspace).into_any()
        }
        Some(Ok(_)) if workspace.plugin_settings.with(Option::is_some) => {
            plugin_settings_sheet(workspace).into_any()
        }
        Some(Ok(plugins)) => plugins
            .into_iter()
            .map(|plugin| {
                let name = plugin.name.clone();
                // Pages open below the page only from the daemon serving it.
                let pages = plugin
                    .ui_path
                    .clone()
                    .filter(|_| workspace.plugin_pages_here.get());
                let open = pages.clone().map(|path| {
                    let name = plugin.name.clone();
                    view! {
                        <button type="button" class=BUTTON data-plugin-open on:click=move |_| workspace.plugin_page.set(Some((name.clone(), path.clone())))>
                            <Glyph icon=icondata::LuAppWindow />
                            "Open"
                        </button>
                        <a class=BUTTON href=pages.clone() target="_blank" data-plugin-open-tab>
                            <Glyph icon=icondata::LuExternalLink />
                            "Open in new tab"
                        </a>
                    }
                });
                view! {
                    <div class="plugin flex flex-col gap-1 border-b border-line py-2" data-plugin=plugin.name.clone()>
                        <div class="flex items-center gap-2">
                            <span class="min-w-0 flex-1 truncate text-sm font-semibold">{plugin.name.clone()}</span>
                            <span class=format!("plugin-state {STATE}")>{plugin_state_label(plugin.state)}</span>
                        </div>
                        <pre class=format!("{NOTE} whitespace-pre-wrap font-mono")>{plugin_detail(&plugin, crate::browser::page_href().filter(|_| workspace.plugin_pages_here.get()).as_deref())}</pre>
                        <div class="flex flex-wrap gap-2">
                            {open}
                            {plugin.has_settings.then(|| {
                                let name = plugin.name.clone();
                                let missing = plugin.settings_missing;
                                view! {
                                    <button type="button" class=BUTTON data-plugin-settings on:click=move |_| workspace.open_plugin_settings(name.clone())>
                                        <Glyph icon=icondata::LuSettings />
                                        "Settings"
                                        {missing.then(|| view! { <span class="h-2 w-2 rounded-full bg-accent" title="required values missing" data-settings-missing></span> })}
                                    </button>
                                }
                            })}
                            <button type="button" class=BUTTON data-plugin-restart on:click=move |_| workspace.restart_plugin(name.clone())>
                                <Glyph icon=icondata::LuRefreshCw />
                                "Restart"
                            </button>
                        </div>
                    </div>
                }
            })
            .collect_view()
            .into_any(),
    }
    }
}

/// A plugin's settings form, filled in with what is stored: a secret that
/// is set shows empty and keeps its value unless one is typed.
fn plugin_settings_sheet(workspace: Workspace) -> impl IntoView {
    let back = move |_| workspace.plugin_settings.set(None);
    move || {
        let Some((name, read)) = workspace.plugin_settings.get() else {
            return ().into_any();
        };
        let head = {
            let name = name.clone();
            view! {
                <div class="flex flex-wrap items-center gap-2">
                    <button type="button" class=BUTTON data-plugin-settings-back on:click=back>
                        <Glyph icon=icondata::LuArrowLeft />
                        "Plugins"
                    </button>
                    <span class="min-w-0 flex-1 truncate text-sm font-semibold">{name}</span>
                </div>
            }
        };
        let body = match read {
            None => loading("Reading the settings…").into_any(),
            Some(Err(error)) => view! { <p class=ERROR>{error}</p> }.into_any(),
            Some(Ok(settings)) => {
                let form = cookie_agent_client_state::plugins::settings_form(&settings);
                let draft = RwSignal::new(Some(
                    cookie_agent_client_state::plugins::settings_draft(&form, &settings.values),
                ));
                let problem = RwSignal::new(None);
                let failed = RwSignal::new(None::<String>);
                let id = format!("plugin-{name}");
                let fields = super::questions::form_view(&id, &form, draft, problem).into_any();
                let save = move |_| {
                    failed.set(None);
                    let Some(content) = draft
                        .with_untracked(|draft| draft.as_ref().map(|draft| draft.content(&form)))
                    else {
                        return;
                    };
                    match content {
                        Ok(content) => workspace.save_plugin_settings(
                            name.clone(),
                            cookie_agent_client_state::plugins::settings_changes(&form, &content),
                            failed,
                        ),
                        Err(field) => problem.set(Some(field)),
                    }
                };
                view! {
                    <form class="flex flex-col gap-3" data-plugin-settings-form on:submit=move |event| { event.prevent_default(); }>
                        {fields}
                        {move || failed.get().map(|error| view! { <p class=ERROR role="alert" data-plugin-settings-error>{error}</p> })}
                        <div class="flex flex-wrap gap-2">
                            <button type="button" class=PRIMARY data-plugin-settings-save on:click=save>"Save"</button>
                            <button type="button" class=BUTTON on:click=back>"Cancel"</button>
                        </div>
                        <p class=NOTE>"Saving restarts the plugin, unless it takes new settings while it runs."</p>
                    </form>
                }
                .into_any()
            }
        };
        view! { {head} {body} }.into_any()
    }
}

/// A plugin's pages in a frame of this page, which keeps the page's
/// cookie where a new tab may not have it (an installed app on iOS opens
/// one in Safari): *Back*, *Reload*, and *Open in new tab* above it.
fn plugin_page_frame(workspace: Workspace) -> impl IntoView {
    let frame = NodeRef::<leptos::html::Iframe>::new();
    let open = move || workspace.plugin_page.get().unwrap_or_default();
    let reload = move |_| {
        if let Some(frame) = frame.get() {
            frame.set_src(&open().1);
        }
    };
    view! {
        <div class="flex min-h-0 flex-1 flex-col gap-2" data-plugin-page=move || open().0>
            <div class="flex flex-wrap items-center gap-2">
                <button type="button" class=BUTTON data-plugin-page-back on:click=move |_| workspace.plugin_page.set(None)>
                    <Glyph icon=icondata::LuArrowLeft />
                    "Plugins"
                </button>
                <span class="min-w-0 flex-1 truncate text-sm font-semibold">{move || open().0}</span>
                <button type="button" class=BUTTON data-plugin-page-reload on:click=reload>
                    <Glyph icon=icondata::LuRefreshCw />
                    "Reload"
                </button>
                <a class=BUTTON href=move || open().1 target="_blank">
                    <Glyph icon=icondata::LuExternalLink />
                    "Open in new tab"
                </a>
            </div>
            <iframe
                node_ref=frame
                id="plugin-page-frame"
                class="min-h-[70vh] w-full flex-1 rounded-md border border-line bg-surface"
                title=move || format!("{} plugin", open().0)
                src=move || open().1
            ></iframe>
        </div>
    }
}

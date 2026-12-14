//! The Machines & runtimes view: each machine as a card with its runtimes,
//! the runtimes the daemon has placed on none, and the ways to add one.
//! A runtime moves to another machine by dragging it onto that machine's
//! card (a mouse drags at once; a finger presses for half a second
//! first, and a press let go in place opens "Move to…"), or with its
//! "Move to…" button, which the keyboard reaches. A machine lists the
//! offline runtimes it remembers under its connected ones, their names
//! dimmed but their settings as editable as a connected one's, with when
//! they were last seen and a Forget. A runtime the daemon starts connects
//! and disconnects by hand, to try that it starts. A runtime that hosts MCP
//! servers counts them by state. [`crate::machines`] holds the rules.

use std::time::Duration;

use cookie_agent_client_state::{
    mcp::PersistChoice,
    mcp::{runtime_servers, servers_badge},
    runtimes::{
        AcpAgentFields, ConnectionControl, MachineAction, MachineEntry, RuntimeAcpAgent,
        acp_agent_document, acp_template_document, agent_document_path, connection_control,
        machine_action_request, machine_entries, machine_form_title, machine_name_request,
        runtime_acp_agents,
    },
};
use cookie_agent_protocol::{
    AgentId, MachineName, MachinesListResult, McpServerInfo, RememberedRuntime,
    RuntimeAgentDeclaration, RuntimeId, RuntimeListing, RuntimesListResult,
};
use leptos::{ev, prelude::*, task::spawn_local};
use wasm_bindgen::JsCast as _;

use super::{
    BUTTON, ERROR, ICON_BUTTON, NOTE, PRIMARY, loading,
    manage::{
        CONFIRM, FIELD, McpEdit, ROW_ACTION, STATE, edit_dialog, field_value, mcp_form,
        poll_while_open,
    },
};
use crate::{
    browser,
    icons::Glyph,
    machines::{
        Drag, DragEnd, DragStep, GUIDES, SshTemplate, dial_in_command, drop_request, lifetime_icon,
        lifetime_label, masked_token, move_request, platform_icon,
    },
    workspace::Workspace,
};

/// How long a finger holds a runtime before it lifts to be dragged.
const LONG_PRESS: Duration = Duration::from_millis(500);

/// A drop target: a machine's card, named by its `data-machine-drop`.
const DROP: &str = "[data-machine-drop]";

/// A runtime as its row shows it.
#[derive(Clone, Debug, PartialEq)]
struct RuntimeCard {
    id: RuntimeId,
    /// The machine it is on; `None` for one the daemon placed on none.
    machine: Option<MachineName>,
    pinned: bool,
    connected: bool,
    listing: Option<RuntimeListing>,
    /// What the machine remembers of it while it is offline.
    remembered: Option<RememberedRuntime>,
    /// Its MCP servers counted by state, when it has any.
    mcp: Option<String>,
    /// Its MCP servers: its own (runtime-wide, or waiting for a workspace)
    /// and those its instances host.
    servers: Vec<McpServerInfo>,
    /// The ACP agent declarations it offers.
    agents: Vec<RuntimeAcpAgent>,
}

/// The open form: a machine's rename or merge, or a runtime's "Move to…".
#[derive(Clone, Debug, PartialEq)]
enum Form {
    Machine(MachineAction, MachineEntry),
    Move(Box<RuntimeCard>),
}

/// A drag under way, shared by the rows and the window's listeners.
#[derive(Clone, Copy)]
struct Dragging {
    gesture: StoredValue<Drag>,
    /// The row pressed, until the press ends.
    pressed: StoredValue<Option<RuntimeCard>>,
    /// The row lifted or dragged, which follows the pointer.
    dragged: RwSignal<Option<RuntimeId>>,
    offset: RwSignal<(f64, f64)>,
    /// The machine under the pointer.
    over: RwSignal<Option<String>>,
    timer: StoredValue<Option<TimeoutHandle>>,
}

impl Dragging {
    fn new() -> Self {
        Self {
            gesture: StoredValue::new(Drag::default()),
            pressed: StoredValue::new(None),
            dragged: RwSignal::new(None),
            offset: RwSignal::new((0.0, 0.0)),
            over: RwSignal::new(None),
            timer: StoredValue::new(None),
        }
    }

    fn stop_timer(self) {
        if let Some(timer) = self.timer.get_value() {
            timer.clear();
        }
        self.timer.set_value(None);
    }

    fn reset(self) {
        browser::set_pressing(false);
        self.stop_timer();
        self.gesture.update_value(Drag::cancel);
        self.pressed.set_value(None);
        self.dragged.set(None);
        self.offset.set((0.0, 0.0));
        self.over.set(None);
    }

    /// Follows the pointer and lets go of it, on the window, for as long
    /// as the view shows.
    fn follow(self, workspace: Workspace, form: RwSignal<Option<Form>>) {
        let moved = window_event_listener(ev::pointermove, move |event| {
            let (x, y) = (f64::from(event.client_x()), f64::from(event.client_y()));
            match self
                .gesture
                .try_update_value(|gesture| gesture.moved(x, y))
                .unwrap_or(DragStep::Nothing)
            {
                DragStep::Nothing => {}
                DragStep::Cancelled => {
                    browser::set_pressing(false);
                    self.stop_timer();
                    self.pressed.set_value(None);
                }
                DragStep::Started => {
                    self.stop_timer();
                    form.set(None);
                    self.dragged.set(
                        self.pressed
                            .with_value(|pressed| pressed.as_ref().map(|card| card.id.clone())),
                    );
                    self.over
                        .set(browser::attribute_at(x, y, DROP, "data-machine-drop"));
                }
                DragStep::Moved { dx, dy } => {
                    self.offset.set((dx, dy));
                    self.over
                        .set(browser::attribute_at(x, y, DROP, "data-machine-drop"));
                    browser::scroll_near_edge("#page [data-page-body]", y);
                }
            }
        });
        let released = window_event_listener(ev::pointerup, move |_| {
            let end = self
                .gesture
                .try_update_value(Drag::release)
                .unwrap_or(DragEnd::Nothing);
            let card = self.pressed.get_value();
            let over = self.over.get_untracked();
            self.reset();
            let Some(card) = card else {
                return;
            };
            match end {
                DragEnd::Nothing => {}
                DragEnd::Held => form.set(Some(Form::Move(Box::new(card)))),
                DragEnd::Dropped => {
                    if let Some(request) =
                        drop_request(&card.id, card.machine.as_ref(), over.as_deref())
                    {
                        workspace.change_machines(request);
                    }
                }
            }
        });
        let cancelled = window_event_listener(ev::pointercancel, move |_| self.reset());
        let unselectable = StoredValue::new_local(browser::hold_selection(move || {
            self.pressed
                .try_with_value(Option::is_some)
                .unwrap_or(false)
        }));
        let hold = StoredValue::new_local(browser::hold_touch_scroll(move || {
            self.gesture
                .try_with_value(Drag::holds_scroll)
                .unwrap_or(false)
        }));
        on_cleanup(move || {
            moved.remove();
            released.remove();
            cancelled.remove();
            if let Some(hold) = hold.try_update_value(Option::take).flatten() {
                hold.remove();
            }
            if let Some(hold) = unselectable.try_update_value(Option::take).flatten() {
                hold.remove();
            }
            browser::set_pressing(false);
        });
    }
}

/// Each runtime's ACP agent declarations, as the view last read them.
type RuntimeAgentsSignal =
    RwSignal<std::collections::BTreeMap<RuntimeId, Result<Vec<RuntimeAgentDeclaration>, String>>>;

/// What the view manages of each runtime: the MCP server or ACP agent form
/// open, and the runtimes' ACP agent declarations read so far. The forms
/// show above the cards, which render again as the lists change.
#[derive(Clone, Copy)]
pub(super) struct Manage {
    mcp: RwSignal<Option<McpEdit>>,
    mcp_error: RwSignal<Option<String>>,
    persist: RwSignal<PersistChoice>,
    agents: RuntimeAgentsSignal,
    acp: RwSignal<Option<AcpEdit>>,
    acp_error: RwSignal<Option<String>>,
}

/// An ACP agent declaration form open: the runtime, the fields, and the
/// key of the declaration it edits.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct AcpEdit {
    runtime: RuntimeId,
    fields: AcpAgentFields,
    editing: Option<AgentId>,
}

impl Manage {
    pub(super) fn new() -> Self {
        Self {
            mcp: RwSignal::new(None),
            mcp_error: RwSignal::new(None),
            persist: RwSignal::new(PersistChoice::Runtime),
            agents: RwSignal::new(std::collections::BTreeMap::new()),
            acp: RwSignal::new(None),
            acp_error: RwSignal::new(None),
        }
    }

    /// Reads the declarations of every runtime `ids` names that it has not
    /// read yet.
    pub(super) fn read_agents(
        self,
        workspace: Workspace,
        ids: impl IntoIterator<Item = RuntimeId>,
    ) {
        for id in ids {
            // `global`'s are those every runtime offers.
            if (id.as_str() != RuntimeId::GLOBAL || workspace.shares_acp_agents.get_untracked())
                && !self
                    .agents
                    .with_untracked(|agents| agents.contains_key(&id))
            {
                workspace.read_runtime_agents(id, self.agents);
            }
        }
    }
}

/// The daemon's machines and its runtimes: the Machines & runtimes view.
pub fn machines_page(workspace: Workspace) -> impl IntoView {
    poll_while_open(crate::workspace::RUNTIMES_POLL, move || {
        workspace.tick_runtimes()
    });
    let manage = Manage::new();
    // The agent documents the ACP agents link to.
    workspace.poll_config();
    let form = RwSignal::new(None::<Form>);
    let adding = RwSignal::new(false);
    let dragging = Dragging::new();
    dragging.follow(workspace, form);
    let machines = Memo::new(move |_| workspace.machines.get());
    let registry = Memo::new(move |_| workspace.runtimes.get());
    let mcp = Memo::new(move |_| workspace.mcp_servers.get().and_then(Result::ok));
    view! {
        {super::view_header(
            "Machines",
            "Where sessions can work. Drag a runtime onto another machine to move it there (on a touch screen, hold it first), or use its Move to… button.",
            view! {
                <button
                    type="button"
                    id="machines-add"
                    class=PRIMARY
                    aria-expanded=move || adding.get().to_string()
                    on:click=move |_| {
                        if !adding.get_untracked() {
                            workspace.poll_config();
                        }
                        adding.update(|adding| *adding = !*adding);
                    }
                >
                    <Glyph icon=Signal::derive(move || if adding.get() { icondata::LuMinus } else { icondata::LuPlus }) />
                    "Add a runtime"
                </button>
            },
        )}
        <Show when=move || adding.get()>
            {add_runtime(workspace, adding)}
        </Show>
        // The ACP agents every runtime offers are set in Agents.
        <Show when=move || workspace.shares_acp_agents.get()>
            <div class="flex flex-wrap items-center gap-2" data-shared-acp-moved>
                <p class=format!("{NOTE} min-w-0 flex-1")>
                    "ACP agents every runtime offers are set in Agents; each runtime's card shows them, and its own declaration of the same ID replaces one there."
                </p>
                <button
                    type="button"
                    class=BUTTON
                    on:click=move |_| workspace.open_view(crate::layout::View::Agents, None)
                >
                    <Glyph icon=icondata::LuBot />
                    "Open Agents"
                </button>
            </div>
        </Show>
        {open_forms(workspace, manage)}
        {move || {
            // The view reads both lists every second: only a change
            // renders the cards again, so an open form keeps its text.
            let machines = match machines.get() {
                None => return loading("Reading machines…").into_any(),
                Some(Err(error)) => return view! { <p class=ERROR>{error}</p> }.into_any(),
                Some(Ok(listing)) => listing,
            };
            let registry = registry.get();
            let mcp = mcp.get().unwrap_or_default();
            manage.read_agents(
                workspace,
                machines
                    .machines
                    .iter()
                    .flat_map(|machine| {
                        machine
                            .connected
                            .iter()
                            .map(|runtime| runtime.runtime_id.clone())
                            .chain(machine.remembered.iter().map(|runtime| runtime.runtime_id.clone()))
                    })
                    .chain(
                        registry
                            .iter()
                            .flat_map(|registry| registry.runtimes.iter().map(|runtime| runtime.runtime_id.clone())),
                    )
                    .chain(std::iter::once(RuntimeId::new(RuntimeId::GLOBAL).expect("`global` is a runtime ID")))
                    .collect::<Vec<_>>(),
            );
            machine_cards(workspace, &machines, registry.as_ref(), &mcp, form, dragging, manage).into_any()
        }}
    }
}

/// The ACP agents every runtime offers (`[acp.agents]`, `global`'s), with
/// the button that adds one: in the Agents view's list.
pub(super) fn shared_agents(workspace: Workspace, manage: Manage) -> impl IntoView {
    let global = RuntimeId::new(RuntimeId::GLOBAL).expect("`global` is a runtime ID");
    let listed = global.clone();
    view! {
        <section class="flex flex-col gap-2 rounded-xl bg-raised p-4 shadow-[0_0_0_1px_var(--color-line),0_1px_2px_rgb(0_0_0/0.03)]" data-shared-acp>
            <div class="flex flex-wrap items-center gap-2">
                <h3 class="min-w-0 flex-1 text-sm font-bold">"ACP agents on every runtime"</h3>
                <button
                    type="button"
                    class=BUTTON
                    data-shared-add-acp
                    on:click=move |_| {
                        manage.acp_error.set(None);
                        manage.acp.set(Some(AcpEdit {
                            runtime: global.clone(),
                            fields: AcpAgentFields::add(),
                            editing: None,
                        }));
                    }
                >
                    <Glyph icon=icondata::LuPlus />
                    "ACP agent"
                </button>
            </div>
            <p class=NOTE>
                "ACP agents every runtime offers, each run on the runtime's own machine. A runtime's own declaration of the same ID replaces it there."
            </p>
            {move || {
                let none = manage
                    .agents
                    .with(|agents| agents.get(&listed).is_some_and(|read| read.as_ref().is_ok_and(Vec::is_empty)));
                if none {
                    view! { <p class=NOTE data-shared-acp-empty>"None yet."</p> }.into_any()
                } else {
                    runtime_acp_agent_list(workspace, manage, listed.clone(), Vec::new()).into_any()
                }
            }}
        </section>
    }
}

/// The open MCP server or ACP agent form, over the page.
fn open_forms(workspace: Workspace, manage: Manage) -> impl IntoView {
    view! {
        {move || manage.mcp.get().map(|edit| edit_dialog(
            "machines-mcp-form",
            move || manage.mcp.set(None),
            view! {
                <div class="flex flex-col gap-2" data-machines-mcp-form>
                    {mcp_form(workspace, manage.mcp, manage.persist, manage.mcp_error, edit)}
                </div>
            },
        ))}
        {acp_dialog(workspace, manage, "machines-acp-form")}
    }
}

/// The open ACP agent form of `manage`, over the page, as `id`.
pub(super) fn acp_dialog(workspace: Workspace, manage: Manage, id: &'static str) -> impl IntoView {
    move || {
        manage.acp.get().map(|edit| {
            edit_dialog(
                id,
                move || manage.acp.set(None),
                view! {
                    <div class="flex flex-col gap-2" data-acp-form>
                        {acp_form(workspace, manage, edit)}
                    </div>
                },
            )
        })
    }
}

/// The form of one of a runtime's ACP agent declarations.
fn acp_form(workspace: Workspace, manage: Manage, edit: AcpEdit) -> impl IntoView {
    let AcpEdit {
        runtime,
        fields,
        editing,
    } = edit;
    let enabled = RwSignal::new(fields.enabled);
    let own_search = RwSignal::new(fields.searches_own_tools());
    let place = if runtime.as_str() == RuntimeId::GLOBAL {
        "every runtime".to_owned()
    } else {
        runtime.to_string()
    };
    let title = match &editing {
        Some(agent) => format!("Edit ACP agent {agent} on {place}"),
        None => format!("New ACP agent on {place}"),
    };
    let renames = editing.is_some();
    let cache_ttl = fields.cache_ttl.clone();
    let tool_search = fields.tool_search;
    let submit = move || {
        let mut fields = AcpAgentFields {
            cache_ttl: cache_ttl.clone(),
            tool_search,
            agent: field_value("acp-agent"),
            command: field_value("acp-command"),
            environment: field_value("acp-env"),
            description: field_value("acp-description"),
            enabled: enabled.get_untracked(),
        };
        fields.set_searches_own_tools(own_search.get_untracked());
        match workspace.submit_runtime_agent(
            runtime.clone(),
            &fields,
            editing.clone(),
            manage.agents,
        ) {
            Ok(()) => manage.acp.set(None),
            Err(message) => manage.acp_error.set(Some(message)),
        }
    };
    view! {
        <p class="text-sm font-bold">{title}</p>
        <label class="flex flex-col gap-1 text-sm">
            <span>"Agent ID"</span>
            <input type="text" id="acp-agent" class=FIELD value=fields.agent.clone() placeholder="claude" />
            <span class=NOTE>
                {if renames {
                    "A new ID renames the declaration, and its document when no other runtime declares the old ID."
                } else {
                    "The agent's ID on every runtime that declares it, and the name of its document."
                }}
            </span>
        </label>
        <label class="flex flex-col gap-1 text-sm">
            <span>"Command JSON array"</span>
            <input type="text" id="acp-command" class=FIELD value=fields.command.clone() placeholder=r#"["npx", "-y", "@agentclientprotocol/claude-agent-acp"]"# />
            <span class=NOTE>"Run without a shell on the runtime's machine."</span>
        </label>
        <label class="flex flex-col gap-1 text-sm">
            <span>"Environment JSON object"</span>
            <input type="text" id="acp-env" class=FIELD value=fields.environment.clone() />
        </label>
        <label class="flex flex-col gap-1 text-sm">
            <span>"Description"</span>
            <input type="text" id="acp-description" class=FIELD value=fields.description.clone() />
        </label>
        <label class="flex min-h-11 items-center gap-2 text-sm">
            <input type="checkbox" id="acp-enabled" class="h-5 w-5" prop:checked=move || enabled.get() on:change=move |_| enabled.update(|on| *on = !*on) />
            <span>"Enabled"</span>
        </label>
        <div class="flex flex-col">
            <label class="flex min-h-11 items-center gap-2 text-sm">
                <input type="checkbox" id="acp-own-search" class="h-5 w-5" prop:checked=move || own_search.get() on:change=move |_| own_search.update(|on| *on = !*on) />
                <span>"Searches its own tools"</span>
            </label>
            <span class=NOTE>"Claude Code and Codex do. Otherwise cookie serves deferred tools through tool_search and tool_call."</span>
        </div>
        {move || manage.acp_error.get().map(|message| view! { <p class=ERROR>{message}</p> })}
        <div class="flex gap-2">
            <button type="button" id="acp-save" class=PRIMARY on:click=move |_| submit()>
                "Save"
            </button>
            <button type="button" class=BUTTON on:click=move |_| manage.acp.set(None)>
                "Cancel"
            </button>
        </div>
    }
}

/// Each machine's card, then the runtimes on none.
fn machine_cards(
    workspace: Workspace,
    machines: &MachinesListResult,
    registry: Option<&RuntimesListResult>,
    mcp: &[McpServerInfo],
    form: RwSignal<Option<Form>>,
    dragging: Dragging,
    manage: Manage,
) -> impl IntoView {
    let mcp_badge = |id: &RuntimeId| servers_badge(&runtime_servers(mcp, id));
    let mcp_servers = |id: &RuntimeId| runtime_servers(mcp, id);
    let catalog = workspace.with_runtime(|runtime| {
        runtime
            .snapshot()
            .map(|snapshot| snapshot.agents.clone())
            .unwrap_or_default()
    });
    let acp_agents = |id: &RuntimeId| runtime_acp_agents(&catalog, id);
    let listing = |id: &RuntimeId| {
        registry.and_then(|registry| {
            registry
                .runtimes
                .iter()
                .find(|runtime| runtime.runtime_id == *id)
                .cloned()
        })
    };
    let mut groups: Vec<(MachineName, Vec<RuntimeCard>)> = Vec::new();
    for entry in machine_entries(machines) {
        match entry {
            MachineEntry::Machine(name) => groups.push((name, Vec::new())),
            MachineEntry::Runtime {
                machine,
                runtime,
                pinned,
                ..
            } => {
                let listed = listing(&runtime);
                let remembered = machines
                    .machines
                    .iter()
                    .find(|info| info.name == machine)
                    .and_then(|info| {
                        info.remembered
                            .iter()
                            .find(|remembered| remembered.runtime_id == runtime)
                            .cloned()
                    });
                // Remembered offline runtimes carry an assignment too, so
                // only the machine's connected list stands in for a missing
                // registry row: a dial-in runtime has none until it
                // connects to this daemon.
                let on_machine = machines.machines.iter().any(|info| {
                    info.name == machine
                        && info
                            .connected
                            .iter()
                            .any(|connected| connected.runtime_id == runtime)
                });
                let card = RuntimeCard {
                    mcp: mcp_badge(&runtime),
                    servers: mcp_servers(&runtime),
                    agents: acp_agents(&runtime),
                    remembered,
                    connected: listed
                        .as_ref()
                        .map_or(on_machine, |listed| listed.connected),
                    listing: listed,
                    id: runtime,
                    machine: Some(machine),
                    pinned,
                };
                if let Some((_, cards)) = groups.last_mut() {
                    cards.push(card);
                }
            }
        }
    }
    let placed = |id: &RuntimeId| {
        groups
            .iter()
            .any(|(_, cards)| cards.iter().any(|card| card.id == *id))
    };
    let unplaced = registry
        .map(|registry| {
            registry
                .runtimes
                .iter()
                .filter(|runtime| !placed(&runtime.runtime_id))
                .map(|runtime| RuntimeCard {
                    mcp: mcp_badge(&runtime.runtime_id),
                    servers: mcp_servers(&runtime.runtime_id),
                    agents: acp_agents(&runtime.runtime_id),
                    id: runtime.runtime_id.clone(),
                    machine: None,
                    pinned: false,
                    connected: runtime.connected,
                    listing: Some(runtime.clone()),
                    remembered: None,
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let names = groups
        .iter()
        .map(|(name, _)| name.clone())
        .collect::<Vec<_>>();
    let cards = groups
        .into_iter()
        .map(|(name, runtimes)| {
            let info = machines
                .machines
                .iter()
                .find(|machine| machine.name == name)
                .cloned();
            machine_card(
                workspace,
                name,
                info,
                runtimes,
                names.clone(),
                form,
                dragging,
                manage,
            )
        })
        .collect_view();
    view! {
        {cards}
        {(!unplaced.is_empty()).then(|| {
            let rows = unplaced
                .into_iter()
                .map(|card| runtime_row(workspace, card, names.clone(), form, dragging, manage))
                .collect_view();
            view! {
                <section class="rounded-xl bg-raised shadow-[0_0_0_1px_var(--color-line),0_1px_2px_rgb(0_0_0/0.03)]" data-unplaced>
                    <div class="flex items-center gap-3 border-b border-line px-3 py-2">
                        <span class="inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-lg bg-sunken">
                            <Glyph icon=icondata::LuCircleHelp class="text-lg" />
                        </span>
                        <div class="min-w-0 flex-1">
                            <p class="text-sm font-bold">"On no machine yet"</p>
                            <p class=NOTE>"Runtimes the daemon cannot place: drag one onto a machine to pin it there."</p>
                        </div>
                    </div>
                    <ul class="flex flex-col">{rows}</ul>
                </section>
            }
        })}
    }
}

/// A machine's card: its operating system's icon, its name, what it
/// holds, its rename, merge, and forget, and its runtimes. While a runtime
/// is dragged, the card takes it.
#[expect(clippy::too_many_arguments, reason = "the view's shared state")]
fn machine_card(
    workspace: Workspace,
    name: MachineName,
    info: Option<cookie_agent_protocol::MachineInfo>,
    runtimes: Vec<RuntimeCard>,
    names: Vec<MachineName>,
    form: RwSignal<Option<Form>>,
    dragging: Dragging,
    manage: Manage,
) -> impl IntoView {
    let platform = info.as_ref().and_then(|info| info.platform.clone());
    let memories = info.as_ref().map_or(0, |info| info.memories);
    let detail = [
        platform.clone(),
        Some(match runtimes.len() {
            1 => "1 runtime".to_owned(),
            count => format!("{count} runtimes"),
        }),
        Some(if memories == 1 {
            "1 memory".to_owned()
        } else {
            format!("{memories} memories")
        }),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    let entry = MachineEntry::Machine(name.clone());
    let act = move |entry: MachineEntry, action: MachineAction| match machine_action_request(
        &entry, action,
    ) {
        Ok(Some(request)) => workspace.change_machines(request),
        Ok(None) => form.set(Some(Form::Machine(action, entry))),
        Err(error) => workspace.status.set(error),
    };
    let actions = entry
        .actions()
        .into_iter()
        .map(|action| {
            let entry = entry.clone();
            let (icon, label) = match action {
                MachineAction::Rename => (icondata::LuPencil, "Rename the machine"),
                MachineAction::Merge => (icondata::LuGitMerge, "Merge into another machine"),
                _ => (icondata::LuTrash2, "Forget the machine"),
            };
            view! {
                <button
                    type="button"
                    class=ICON_BUTTON
                    aria-label=label
                    title=label
                    data-machine-action=action.label()
                    on:click=move |_| act(entry.clone(), action)
                >
                    <Glyph icon=icon />
                </button>
            }
        })
        .collect_view();
    let key = name.to_string();
    let over = {
        let key = key.clone();
        move || dragging.over.get().as_deref() == Some(key.as_str())
    };
    let over_ring = over.clone();
    // Another machine's runtime is dragged: this card can take it.
    let target = {
        let key = key.clone();
        let runtimes = runtimes
            .iter()
            .map(|card| card.id.clone())
            .collect::<Vec<_>>();
        move || {
            dragging
                .dragged
                .with(|dragged| dragged.as_ref().is_some_and(|id| !runtimes.contains(id)))
                && dragging.over.get().as_deref() != Some(key.as_str())
        }
    };
    let empty = runtimes.is_empty();
    let rows = runtimes
        .into_iter()
        .map(|card| runtime_row(workspace, card, names.clone(), form, dragging, manage))
        .collect_view();
    let form_entry = entry.clone();
    // Browse the machine's files (docs/site/specs/file-browsing.md section
    // 7.4): here while its runtimes share files, on each runtime's row
    // when they do not.
    let browse = {
        let name = name.clone();
        move || {
            if !workspace.has_files.get() {
                return None;
            }
            let place = workspace
                .files_places()
                .into_iter()
                .find(|place| place.machine == name && place.runtime.is_none())?;
            Some(browse_button(workspace, place))
        }
    };
    view! {
        <section
            class="machine-card rounded-xl border border-transparent bg-raised shadow-[0_0_0_1px_var(--color-line)] transition-colors"
            class:ring-2=over_ring
            class:ring-accent=over.clone()
            class:border-dashed=target.clone()
            class:border-accent=target
            data-machine-drop=key.clone()
        >
            <div class="machine-row flex items-center gap-3 border-b border-line py-1.5 pr-1 pl-3" data-machine-entry=key.clone()>
                <span class="inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-lg bg-sunken" title=platform.clone().unwrap_or_else(|| "operating system not reported".into())>
                    <Glyph icon=platform_icon(platform.as_deref()) class="text-lg" />
                </span>
                <div class="min-w-0 flex-1 py-1">
                    <p class="truncate text-sm font-semibold">{key.clone()}</p>
                    <p class=NOTE>{detail}</p>
                </div>
                {browse}
                {actions}
            </div>
            {move || match form.get() {
                Some(Form::Machine(action, entry)) if entry == form_entry => machine_form(workspace, action, entry, form).into_any(),
                _ => ().into_any(),
            }}
            <ul class="flex flex-col">{rows}</ul>
            {empty.then(|| view! { <p class=format!("{NOTE} px-3 py-3")>"No runtimes. Drop one here to pin it to this machine."</p> })}
        </section>
    }
}

/// A machine's rename or merge: the name it asks for.
fn machine_form(
    workspace: Workspace,
    action: MachineAction,
    entry: MachineEntry,
    form: RwSignal<Option<Form>>,
) -> impl IntoView {
    let title = machine_form_title(action, &entry);
    let submit = StoredValue::new_local(move || {
        match machine_name_request(action, &entry, &field_value("machine-name")) {
            Ok(request) => {
                form.set(None);
                workspace.change_machines(request);
            }
            Err(error) => workspace.status.set(error),
        }
    });
    let submit = move || submit.with_value(|submit| submit());
    view! {
        <div class="flex flex-col gap-2 border-b border-line p-3">
            <label class="flex flex-col gap-1 text-sm">
                <span>{title}</span>
                <input
                    type="text"
                    id="machine-name"
                    class=FIELD
                    on:keydown=move |event: ev::KeyboardEvent| {
                        if event.key() == "Enter" {
                            event.prevent_default();
                            submit();
                        }
                    }
                />
            </label>
            <div class="flex gap-2">
                <button type="button" id="machine-apply" class=PRIMARY on:click=move |_| submit()>
                    "Apply"
                </button>
                <button type="button" class=BUTTON on:click=move |_| form.set(None)>
                    "Cancel"
                </button>
            </div>
        </div>
    }
}

/// The buttons that add an MCP server or an ACP agent to a runtime.
fn runtime_manage_buttons(manage: Manage, runtime: RuntimeId) -> impl IntoView {
    let agents = runtime.as_str() != RuntimeId::GLOBAL;
    let for_server = runtime.clone();
    view! {
        <div class="flex flex-wrap gap-2" data-runtime-manage>
            <button
                type="button"
                class=BUTTON
                data-runtime-add-mcp
                on:click=move |_| {
                    manage.mcp_error.set(None);
                    manage.mcp.set(Some(McpEdit::add(Some(for_server.clone()))));
                }
            >
                <Glyph icon=icondata::LuPlus />
                "MCP server"
            </button>
            {agents.then(|| view! {
                <button
                    type="button"
                    class=BUTTON
                    data-runtime-add-acp
                    on:click=move |_| {
                        manage.acp_error.set(None);
                        manage.acp.set(Some(AcpEdit {
                            runtime: runtime.clone(),
                            fields: AcpAgentFields::add(),
                            editing: None,
                        }));
                    }
                >
                    <Glyph icon=icondata::LuPlus />
                    "ACP agent"
                </button>
            })}
        </div>
    }
}

/// The ACP agents a runtime offers. Its `[runtimes.<id>.acp.agents]`
/// declarations each show their key, whether a session that attaches the
/// runtime can run them now, their description and command, and their
/// documents, with Edit, Enable or Disable, Remove, and a link to create or
/// open their document; agents only the catalog lists, which a runtime of an
/// older cookie declares on its own machine, show as they are.
fn runtime_acp_agent_list(
    workspace: Workspace,
    manage: Manage,
    runtime: RuntimeId,
    catalog: Vec<RuntimeAcpAgent>,
) -> impl IntoView {
    let read = manage.agents.with(|agents| agents.get(&runtime).cloned());
    let declarations = match read {
        Some(Ok(declarations)) => declarations,
        Some(Err(error)) => {
            return view! { <p class=ERROR data-runtime-acp-error>{error}</p> }.into_any();
        }
        None => Vec::new(),
    };
    // Those every runtime offers that this one does not replace with its
    // own; `global`'s own list is those.
    let shared = if runtime.as_str() == RuntimeId::GLOBAL {
        Vec::new()
    } else {
        let global = RuntimeId::new(RuntimeId::GLOBAL).expect("`global` is a runtime ID");
        manage
            .agents
            .with(|agents| {
                agents
                    .get(&global)
                    .and_then(|read| read.as_ref().ok())
                    .cloned()
            })
            .unwrap_or_default()
    };
    let replaces = |agent: &AgentId| shared.iter().any(|offered| offered.agent == *agent);
    let shared_here = shared
        .iter()
        .filter(|offered| {
            !declarations
                .iter()
                .any(|declared| declared.agent == offered.agent)
        })
        .map(|offered| {
            let available = catalog
                .iter()
                .any(|listed| listed.agent == offered.agent && listed.available);
            (offered.clone(), available)
        })
        .collect::<Vec<_>>();
    let machine_only = catalog
        .into_iter()
        .filter(|offered| {
            !declarations
                .iter()
                .any(|declared| declared.agent == offered.agent)
                && !shared
                    .iter()
                    .any(|declared| declared.agent == offered.agent)
        })
        .collect::<Vec<_>>();
    if declarations.is_empty() && machine_only.is_empty() && shared_here.is_empty() {
        return ().into_any();
    }
    let dot = |available: bool| {
        if available {
            (
                icondata::LuCircle,
                "text-ok text-[0.625rem] [&_svg]:fill-current",
            )
        } else {
            (icondata::LuCircle, "text-[0.625rem] opacity-60")
        }
    };
    let declared = declarations
        .into_iter()
        .map(|declaration| {
            let (icon, icon_class) = dot(declaration.available);
            let agent = declaration.agent.clone();
            let own = agent_document_path(agent.as_str());
            let has_own = declaration.documents.contains(&own);
            let edited = AcpEdit {
                runtime: runtime.clone(),
                fields: AcpAgentFields::edit(&declaration),
                editing: Some(agent.clone()),
            };
            let toggled = {
                let mut fields = AcpAgentFields::edit(&declaration);
                fields.enabled = !fields.enabled;
                fields
            };
            let enable = toggled.enabled;
            let (toggle_runtime, remove_runtime) = (runtime.clone(), runtime.clone());
            let (toggle_agent, removed) = (agent.clone(), agent.clone());
            let description = declaration.definition.description.clone();
            let command = declaration.definition.command.join(" ");
            let documents = declaration
                .documents
                .iter()
                .map(|path| {
                    let opened = path.clone();
                    view! {
                        <button
                            type="button"
                            class="font-mono text-[0.7rem] text-accent underline-offset-2 hover:underline"
                            data-acp-document=path.clone()
                            on:click=move |_| workspace.open_agent_document(&opened, String::new())
                        >
                            {path.clone()}
                        </button>
                    }
                })
                .collect_view();
            let (created, created_description) = (own.clone(), description.clone());
            let template_of = agent.to_string();
            let replacing = replaces(&agent);
            view! {
                <li
                    class="flex min-w-0 flex-col gap-0.5"
                    data-acp-agent=agent.to_string()
                    data-acp-available=declaration.available.then_some("true")
                    data-acp-enabled=declaration.definition.enabled.then_some("true")
                >
                    <div class="flex min-w-0 items-center gap-2">
                        <Glyph icon=icon class=format!("shrink-0 text-[0.6rem] {icon_class}") />
                        <span class="min-w-16 flex-1 truncate text-sm font-medium">{agent.to_string()}</span>
                        <span class=STATE>
                            {if !declaration.definition.enabled {
                                "disabled"
                            } else if declaration.available {
                                "available"
                            } else {
                                "unavailable"
                            }}
                        </span>
                    </div>
                    {(!description.is_empty()).then(|| view! {
                        <span class=format!("pl-4 {NOTE} truncate")>{description.clone()}</span>
                    })}
                    <span class=format!("pl-4 {NOTE} truncate font-mono") data-acp-command>{command}</span>
                    {replacing.then(|| view! {
                        <span class=format!("pl-4 {NOTE}") data-acp-replaces>
                            "Replaces the one every runtime offers; Remove offers that one here again."
                        </span>
                    })}
                    <div class="flex flex-wrap items-center gap-2 pl-4">
                        {documents}
                        {(!has_own).then(|| view! {
                            <button
                                type="button"
                                class=ROW_ACTION
                                data-acp-create-document
                                on:click=move |_| workspace.open_agent_document(
                                    &created,
                                    acp_agent_document(template_of.as_str(), &created_description),
                                )
                            >
                                "Create document"
                            </button>
                        })}
                    </div>
                    <div class="flex flex-wrap gap-1 pl-3" data-acp-actions>
                        <button type="button" class=ROW_ACTION data-acp-edit on:click=move |_| {
                            manage.acp_error.set(None);
                            manage.acp.set(Some(edited.clone()));
                        }>
                            "Edit"
                        </button>
                        <button type="button" class=ROW_ACTION data-acp-toggle on:click=move |_| {
                            let _ = workspace.submit_runtime_agent(
                                toggle_runtime.clone(),
                                &toggled,
                                Some(toggle_agent.clone()),
                                manage.agents,
                            );
                        }>
                            {if enable { "Enable" } else { "Disable" }}
                        </button>
                        <button type="button" class=ROW_ACTION data-acp-template on:click={
                            let agent = agent.to_string();
                            move |_| workspace.open_agent_document(
                                &agent_document_path(&format!("{agent}-template")),
                                acp_template_document(&agent),
                            )
                        }>
                            "New template"
                        </button>
                        <button type="button" class=ROW_ACTION data-acp-remove on:click=move |_| {
                            workspace.remove_runtime_agent(remove_runtime.clone(), removed.clone(), manage.agents);
                        }>
                            "Remove"
                        </button>
                    </div>
                </li>
            }
        })
        .collect_view();
    let shared_rows = shared_here
        .into_iter()
        .map(|(declaration, available)| {
            let enabled = declaration.definition.enabled;
            let (icon, icon_class) = dot(available && enabled);
            let agent = declaration.agent.clone();
            let edited = AcpEdit {
                runtime: RuntimeId::new(RuntimeId::GLOBAL).expect("`global` is a runtime ID"),
                fields: AcpAgentFields::edit(&declaration),
                editing: Some(agent.clone()),
            };
            let off = {
                let mut fields = AcpAgentFields::edit(&declaration);
                fields.enabled = false;
                fields
            };
            let here = runtime.clone();
            let command = declaration.definition.command.join(" ");
            view! {
                <li
                    class="flex min-w-0 flex-col gap-0.5"
                    data-acp-agent=agent.to_string()
                    data-acp-shared
                    data-acp-available=(available && enabled).then_some("true")
                >
                    <div class="flex min-w-0 items-center gap-2">
                        <Glyph icon=icon class=format!("shrink-0 text-[0.6rem] {icon_class}") />
                        <span class="min-w-16 flex-1 truncate text-sm font-medium">{agent.to_string()}</span>
                        <span class=STATE>"every runtime"</span>
                        <span class=STATE>
                            {if !enabled {
                                "disabled"
                            } else if available {
                                "available"
                            } else {
                                "unavailable"
                            }}
                        </span>
                    </div>
                    <span class=format!("pl-4 {NOTE} truncate font-mono") data-acp-command>{command}</span>
                    <div class="flex flex-wrap gap-1 pl-3" data-acp-actions>
                        <button type="button" class=ROW_ACTION data-acp-edit on:click=move |_| {
                            manage.acp_error.set(None);
                            manage.acp.set(Some(edited.clone()));
                        }>
                            "Edit"
                        </button>
                        {enabled.then(|| view! {
                            <button type="button" class=ROW_ACTION data-acp-turn-off on:click=move |_| {
                                let _ = workspace.submit_runtime_agent(
                                    here.clone(),
                                    &off,
                                    None,
                                    manage.agents,
                                );
                            }>
                                "Turn off here"
                            </button>
                        })}
                    </div>
                </li>
            }
        })
        .collect_view();
    let offered = machine_only
        .into_iter()
        .map(|offered| {
            let (icon, icon_class) = dot(offered.available);
            view! {
                <li class="flex min-w-0 flex-col gap-0.5" data-acp-agent=offered.agent.to_string() data-acp-machine>
                    <div class="flex min-w-0 items-center gap-2">
                        <Glyph icon=icon class=format!("shrink-0 text-[0.6rem] {icon_class}") />
                        <span class="min-w-16 flex-1 truncate font-mono text-sm">{offered.agent.to_string()}</span>
                        <span class=STATE>{if offered.available { "available" } else { "unavailable" }}</span>
                    </div>
                    <span class=format!("pl-4 {NOTE}")>
                        {format!("declared on the runtime's machine, which runs an older cookie; declare it in [runtimes.{runtime}.acp] to manage it here")}
                    </span>
                </li>
            }
        })
        .collect_view();
    view! {
        // An indented list under its runtime, not a card inside the card
        // (docs/site/specs/web-polish.md, P5).
        <div class="ml-1 flex flex-col gap-1 border-l-2 border-line py-0.5 pl-3" data-runtime-acp>
            <span class="text-[0.6875rem] font-semibold text-muted">"ACP agents"</span>
            <ul class="flex flex-col gap-1">{declared}{shared_rows}{offered}</ul>
        </div>
    }
    .into_any()
}

/// A runtime's row: a grip, how it came to the daemon, its ID, whether it
/// is connected and pinned, what it offers, and why it last failed; then
/// "Move to…" and, when pinned, Unpin. Pressing the row drags it.
fn runtime_row(
    workspace: Workspace,
    card: RuntimeCard,
    names: Vec<MachineName>,
    form: RwSignal<Option<Form>>,
    dragging: Dragging,
    manage: Manage,
) -> impl IntoView {
    let id = card.id.clone();
    let lifetime = card.listing.as_ref().map(|listing| listing.lifetime);
    let message = card
        .listing
        .as_ref()
        .and_then(|listing| listing.message.clone())
        .filter(|_| !card.connected);
    let capabilities = card
        .listing
        .as_ref()
        .map(|listing| {
            listing
                .capabilities
                .iter()
                .map(|capability| capability.name.to_string())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let (status_icon, status_class, status) = if card.connected {
        (
            icondata::LuCircle,
            "text-ok text-[0.625rem] [&_svg]:fill-current",
            "connected",
        )
    } else if message.is_some() {
        (icondata::LuCircleAlert, "text-bad", "not connected")
    } else {
        (
            icondata::LuCircle,
            "text-[0.625rem] opacity-60",
            "not connected",
        )
    };
    // An offline runtime the machine remembers: when it was last seen.
    let remembered = card.remembered.clone().filter(|_| !card.connected);
    let detail = [
        Some(status.to_owned()),
        remembered.as_ref().map(|remembered| {
            format!(
                "last seen {}",
                cookie_agent_client_state::format::relative_time(
                    crate::clock::now(),
                    remembered.last_seen
                )
            )
        }),
        lifetime.map(|lifetime| lifetime_label(lifetime).to_owned()),
        card.listing
            .as_ref()
            .and_then(cookie_agent_client_state::runtimes::scope_label)
            .map(str::to_owned),
        card.listing
            .as_ref()
            .and_then(|listing| listing.platform.clone())
            .or_else(|| {
                remembered
                    .as_ref()
                    .and_then(|remembered| remembered.platform.clone())
            }),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    let pressed = card.clone();
    let on_pointerdown = move |event: ev::PointerEvent| {
        // The row's buttons are clicks, not drags.
        let on_button = event
            .target()
            .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
            .and_then(|target| target.closest("button").ok().flatten())
            .is_some();
        let touch = event.pointer_type() == "touch";
        if on_button || (!touch && event.button() != 0) {
            return;
        }
        let (x, y) = (f64::from(event.client_x()), f64::from(event.client_y()));
        dragging.stop_timer();
        dragging
            .gesture
            .update_value(|gesture| gesture.press(x, y, touch));
        dragging.pressed.set_value(Some(pressed.clone()));
        if touch {
            browser::set_pressing(true);
            let id = pressed.id.clone();
            let timer = set_timeout_with_handle(
                move || {
                    if dragging
                        .gesture
                        .try_update_value(Drag::elapse)
                        .unwrap_or(false)
                    {
                        dragging.dragged.set(Some(id.clone()));
                    }
                },
                LONG_PRESS,
            )
            .ok();
            dragging.timer.set_value(timer);
        } else {
            // No text selection while the mouse drags.
            event.prevent_default();
        }
    };
    let lifted = {
        let id = id.clone();
        move || {
            dragging
                .dragged
                .with(|dragged| dragged.as_ref() == Some(&id))
        }
    };
    let moving = card.clone();
    let unpinned = card.id.clone();
    let forgotten = card.id.clone();
    let offline = remembered.is_some();
    let picker_card = card.clone();
    // Offline is not read-only: the daemon keeps every runtime's settings,
    // and they reach the runtime when it connects.
    let connection = card
        .listing
        .as_ref()
        .and_then(connection_control)
        .map(|control| connection_button(workspace, card.id.clone(), control));
    // A right-click offers the row's actions where the pointer is.
    let context = RwSignal::new(None);
    let context_items = {
        let card = card.clone();
        let control = card.listing.as_ref().and_then(connection_control);
        move || {
            use super::row_menu::MenuItem;
            let mut items = Vec::new();
            if let Some(control) = control.clone() {
                let connect = control == ConnectionControl::Connect;
                if !matches!(control, ConnectionControl::Busy(_)) {
                    let id = card.id.clone();
                    items.push(MenuItem {
                        id: if connect { "connect" } else { "disconnect" },
                        label: if connect { "Connect" } else { "Disconnect" },
                        icon: if connect {
                            icondata::LuPlug
                        } else {
                            icondata::LuUnplug
                        },
                        act: Callback::new(move |()| {
                            workspace.set_runtime_connected(id.clone(), connect)
                        }),
                        danger: false,
                        note: None,
                    });
                }
            }
            let moving = card.clone();
            items.push(MenuItem {
                id: "move",
                label: "Move to…",
                icon: icondata::LuArrowRightLeft,
                act: Callback::new(move |()| form.set(Some(Form::Move(Box::new(moving.clone()))))),
                danger: false,
                note: None,
            });
            if card.pinned {
                let runtime = card.id.clone();
                items.push(MenuItem {
                    id: "unpin",
                    label: "Unpin",
                    icon: icondata::LuPinOff,
                    act: Callback::new(move |()| {
                        workspace.change_machines(
                            cookie_agent_client_state::runtimes::MachineRequest::Unassign {
                                runtime: runtime.clone(),
                            },
                        );
                    }),
                    danger: false,
                    note: None,
                });
            }
            if offline {
                let runtime = card.id.clone();
                items.push(MenuItem {
                    id: "forget",
                    label: "Forget",
                    icon: icondata::LuTrash2,
                    act: Callback::new(move |()| {
                        workspace.change_machines(
                            cookie_agent_client_state::runtimes::MachineRequest::ForgetRuntime {
                                runtime: runtime.clone(),
                            },
                        );
                    }),
                    danger: true,
                    note: None,
                });
            }
            items
        }
    };
    let offline_note = (!card.connected && card.listing.is_some()).then(|| {
        view! {
            <span class=NOTE data-runtime-offline-note>
                "Not connected. Its MCP servers and ACP agents can still be changed; the changes apply when it connects."
            </span>
        }
    });
    view! {
        <li
            class="runtime-entry no-callout relative flex cursor-grab touch-manipulation items-center gap-2 border-b border-line py-1.5 pr-1 pl-2 transition-colors select-none last:border-b-0 hover:bg-hover"
            class:z-30=lifted.clone()
            class:rounded-lg=lifted.clone()
            class:shadow-xl=lifted.clone()
            class:pointer-events-none=lifted.clone()
            class:bg-surface=lifted.clone()
            class:ring-2=lifted.clone()
            class:ring-accent=lifted.clone()
            data-offline=offline.then_some("true")
            style:transform={
                let lifted = lifted.clone();
                move || {
                    let (dx, dy) = dragging.offset.get();
                    if lifted() {
                        format!("translate({dx}px, {dy}px) scale(1.02)")
                    } else {
                        String::new()
                    }
                }
            }
            data-runtime=id.to_string()
            data-machine-entry=id.to_string()
            data-dragging=move || lifted().then_some("true")
            on:pointerdown=on_pointerdown
            on:contextmenu=move |event: ev::MouseEvent| {
                // A long press lifts the row; it is not the browser's menu.
                if dragging.pressed.with_value(Option::is_some) {
                    event.prevent_default();
                    return;
                }
                super::row_menu::on_context(context)(event);
            }
        >
            {super::row_menu::context_menu(context, (), id.to_string(), context_items)}
            <Glyph icon=icondata::LuGripVertical class="opacity-40" />
            <span
                class="inline-flex h-8 w-8 shrink-0 items-center justify-center rounded-md bg-sunken"
                class:opacity-60=!card.connected
                title=lifetime.map_or("not listed", lifetime_label)
            >
                <Glyph icon=lifetime_icon(lifetime) />
            </span>
            <div class="flex min-w-0 flex-1 flex-col gap-0.5 py-1">
                <span class="flex min-w-0 items-center gap-2" class:opacity-60=!card.connected>
                    <span class="min-w-0 truncate text-sm font-semibold">{id.to_string()}</span>
                    {card.pinned.then(|| view! {
                        <span class=format!("{STATE} inline-flex items-center gap-1") title="Pinned to this machine, whatever it reports">
                            <Glyph icon=icondata::LuPin />
                            "pinned"
                        </span>
                    })}
                </span>
                <span class=format!("flex min-w-0 items-center gap-1.5 {NOTE}")>
                    <Glyph icon=status_icon class=format!("text-[0.6rem] {status_class}") />
                    <span class="min-w-0 truncate">{detail}</span>
                </span>
                {(!capabilities.is_empty()).then(|| view! {
                    <span class="flex flex-wrap gap-1">
                        {capabilities.into_iter().map(|capability| view! {
                            <span class="rounded bg-sunken px-1.5 font-mono text-[0.7rem]">{capability}</span>
                        }).collect_view()}
                    </span>
                })}
                {card.mcp.clone().map(|mcp| view! {
                    <span class=format!("flex min-w-0 items-center gap-1.5 {NOTE}") data-runtime-mcp-count>
                        <Glyph icon=icondata::LuServer class="text-[0.6rem] opacity-70" />
                        <span class="min-w-0 truncate">{mcp}</span>
                    </span>
                })}
                {(!card.servers.is_empty()).then(|| {
                    let home = card.listing.as_ref().and_then(|listing| listing.home.clone());
                    crate::views::manage::runtime_mcp_servers(
                        card.servers.clone(),
                        Some(home),
                        Some((workspace, manage.mcp)),
                    )
                })}
                // `global` hosts no ACP agents: its declarations are those
                // every runtime offers, which the card above the machines
                // lists.
                {(card.id.as_str() != RuntimeId::GLOBAL).then(|| {
                    runtime_acp_agent_list(workspace, manage, card.id.clone(), card.agents.clone())
                })}
                {runtime_manage_buttons(manage, card.id.clone())}
                {offline_note}
                {message.map(|message| view! { <span class="text-xs break-words text-bad">{message}</span> })}
            </div>
            {
                let runtime = card.id.clone();
                move || {
                    if !workspace.has_files.get() {
                        return None;
                    }
                    let place = workspace
                        .files_places()
                        .into_iter()
                        .find(|place| place.runtime.as_ref() == Some(&runtime))?;
                    Some(browse_button(workspace, place))
                }
            }
            {connection}
            <button
                type="button"
                class=format!("{BUTTON} px-2")
                aria-label="Move to…"
                title="Move to another machine"
                data-machine-action=MachineAction::Move.label()
                on:click=move |_| form.set(Some(Form::Move(Box::new(moving.clone()))))
            >
                <Glyph icon=icondata::LuArrowRightLeft />
                <span class="hidden sm:inline">"Move to…"</span>
            </button>
            {card.pinned.then(|| view! {
                <button
                    type="button"
                    class=ICON_BUTTON
                    aria-label="Unpin"
                    title="Unpin: follow the machine it reports again"
                    data-machine-action=MachineAction::Unpin.label()
                    on:click=move |_| workspace.change_machines(
                        cookie_agent_client_state::runtimes::MachineRequest::Unassign { runtime: unpinned.clone() },
                    )
                >
                    <Glyph icon=icondata::LuPinOff />
                </button>
            })}
            {offline.then(|| view! {
                <button
                    type="button"
                    class=format!("{BUTTON} px-2")
                    aria-label="Forget"
                    title="Forget where this offline runtime ran: it leaves this machine until it connects again"
                    data-machine-action="forget-runtime"
                    on:click=move |_| workspace.change_machines(
                        cookie_agent_client_state::runtimes::MachineRequest::ForgetRuntime { runtime: forgotten.clone() },
                    )
                >
                    <Glyph icon=icondata::LuTrash2 />
                    <span class="hidden sm:inline">"Forget"</span>
                </button>
            })}
        </li>
        {move || match form.get() {
            Some(Form::Move(open)) if open.id == picker_card.id => move_picker(workspace, *open, names.clone(), form).into_any(),
            _ => ().into_any(),
        }}
    }
}

/// Connect or Disconnect, for a runtime the daemon starts; a runtime that is
/// in use cannot disconnect and says why.
fn connection_button(
    workspace: Workspace,
    id: RuntimeId,
    control: ConnectionControl,
) -> impl IntoView {
    let pending = {
        let id = id.clone();
        move || {
            workspace
                .connecting
                .with(|connecting| connecting.contains(&id))
        }
    };
    let connect = control == ConnectionControl::Connect;
    let (busy, title) = match &control {
        ConnectionControl::Connect => (
            false,
            "Start this runtime now, to try that it connects".to_owned(),
        ),
        ConnectionControl::Disconnect => (
            false,
            "Stop this runtime; the next session, run, or delegation that needs it starts it again"
                .to_owned(),
        ),
        ConnectionControl::Busy(reason) => {
            (true, format!("Cannot disconnect while it is {reason}"))
        }
    };
    let label = move |pending: bool| match (connect, pending) {
        (true, true) => "Connecting…",
        (true, false) => "Connect",
        (false, true) => "Disconnecting…",
        (false, false) => "Disconnect",
    };
    let (disabled, icon) = (pending.clone(), pending.clone());
    view! {
        <button
            type="button"
            class=format!("{BUTTON} px-2")
            aria-label=label(false)
            title=title
            data-runtime-connection=if connect { "connect" } else { "disconnect" }
            disabled=move || busy || disabled()
            on:click=move |_| workspace.set_runtime_connected(id.clone(), connect)
        >
            {
                move || if icon() {
                    view! { <Glyph icon=icondata::LuLoaderCircle class="animate-spin" /> }.into_any()
                } else if connect {
                    view! { <Glyph icon=icondata::LuPlug /> }.into_any()
                } else {
                    view! { <Glyph icon=icondata::LuUnplug /> }.into_any()
                }
            }
            <span class="hidden sm:inline">{move || label(pending())}</span>
        </button>
    }
}

/// "Move to…": the other machines, or a new machine's name.
fn move_picker(
    workspace: Workspace,
    card: RuntimeCard,
    names: Vec<MachineName>,
    form: RwSignal<Option<Form>>,
) -> impl IntoView {
    let targets = names
        .iter()
        .filter(|name| Some(*name) != card.machine.as_ref())
        .map(|name| {
            let request = cookie_agent_client_state::runtimes::MachineRequest::Assign {
                runtime: card.id.clone(),
                machine: name.clone(),
            };
            view! {
                <button
                    type="button"
                    class=BUTTON
                    data-move-target=name.to_string()
                    on:click=move |_| {
                        form.set(None);
                        workspace.change_machines(request.clone());
                    }
                >
                    <Glyph icon=icondata::LuServer />
                    <span class="font-mono">{name.to_string()}</span>
                </button>
            }
        })
        .collect_view();
    let runtime = card.id.clone();
    let submit = StoredValue::new_local(move || {
        match move_request(&runtime, &field_value("machine-name")) {
            Ok(request) => {
                form.set(None);
                workspace.change_machines(request);
            }
            Err(error) => workspace.status.set(error),
        }
    });
    let submit = move || submit.with_value(|submit| submit());
    view! {
        <li class=format!("{CONFIRM} m-2") data-move-picker=card.id.to_string()>
            <p class="text-sm font-bold">{format!("Move {} to", card.id)}</p>
            <div class="flex flex-wrap gap-2">{targets}</div>
            <label class="flex flex-col gap-1 text-sm">
                <span>"Or a new machine"</span>
                <input
                    type="text"
                    id="machine-name"
                    class=FIELD
                    placeholder="machine name"
                    on:keydown=move |event: ev::KeyboardEvent| {
                        if event.key() == "Enter" {
                            event.prevent_default();
                            submit();
                        }
                    }
                />
            </label>
            <div class="flex gap-2">
                <button type="button" id="machine-apply" class=PRIMARY on:click=move |_| submit()>
                    "Move"
                </button>
                <button type="button" class=BUTTON on:click=move |_| form.set(None)>
                    "Cancel"
                </button>
            </div>
        </li>
    }
}

/// "Add a runtime": a template the daemon starts over ssh, written into
/// `config.toml`; the command a runtime dials in with; and the guides.
fn add_runtime(workspace: Workspace, adding: RwSignal<bool>) -> impl IntoView {
    let id = RwSignal::new(String::new());
    let host = RwSignal::new(String::new());
    let root = RwSignal::new(String::new());
    let outcome = RwSignal::new(None::<Result<String, String>>);
    let dial_id = RwSignal::new(String::new());
    let template = move || SshTemplate::new(&id.get(), &host.get(), &root.get());
    let daemon_url = StoredValue::new(browser::load(crate::connect::DAEMON_URL_KEY));
    // The daemon's runtime token, never this page's own: it opens
    // `/runtime` and nothing else (`docs/site/specs/runtime-token.md`).
    let token = RwSignal::new(None::<String>);
    workspace.read_runtime_token(token);
    let show_token = RwSignal::new(false);
    let command = move || {
        daemon_url.with_value(|daemon_url| {
            token.with(|token| {
                dial_in_command(daemon_url.as_deref(), &dial_id.get(), token.as_deref())
            })
        })
    };
    let shown_command = move || {
        let command = command();
        if show_token.get() {
            command
        } else {
            token.with(|token| masked_token(&command, token.as_deref()))
        }
    };
    let field = |label: &'static str,
                 field_id: &'static str,
                 placeholder: &'static str,
                 value: RwSignal<String>| {
        view! {
            <label class="flex min-w-0 flex-1 flex-col gap-1 text-xs font-bold text-muted">
                <span>{label}</span>
                <input
                    type="text"
                    id=field_id
                    class=FIELD
                    placeholder=placeholder
                    autocomplete="off"
                    autocapitalize="off"
                    spellcheck="false"
                    prop:value=move || value.get()
                    on:input=move |event| value.set(event_target_value(&event))
                />
            </label>
        }
    };
    let guides = GUIDES
        .into_iter()
        .map(|guide| {
            view! {
                <li>
                    <a
                        href=guide.url()
                        target="_blank"
                        rel="noopener noreferrer"
                        class="flex min-h-11 items-start gap-2 rounded-md px-2 py-1.5 hover:bg-hover active:bg-press"
                        data-guide
                    >
                        <Glyph icon=icondata::LuExternalLink class="mt-1 text-xs opacity-70" />
                        <span class="flex min-w-0 flex-col">
                            <span class="text-sm font-bold text-accent underline-offset-2 hover:underline">{guide.title}</span>
                            <span class=NOTE>{guide.note}</span>
                        </span>
                    </a>
                </li>
            }
        })
        .collect_view();
    let heading = "flex items-center gap-2 text-sm font-bold";
    view! {
        <section id="add-runtime" class="rise-in flex flex-col gap-3 rounded-xl bg-raised p-4 shadow-[0_0_0_1px_var(--color-accent),0_0_0_4px_var(--color-accent-soft)]">
            <div class="flex items-center gap-2">
                <h3 class="min-w-0 flex-1 font-bold">"Add a runtime"</h3>
                <button type="button" class=ICON_BUTTON aria-label="Close" title="Close" on:click=move |_| adding.set(false)>
                    <Glyph icon=icondata::LuX class="text-lg" />
                </button>
            </div>
            <div class="flex flex-col gap-2" data-add="ssh">
                <h4 class=heading>
                    <Glyph icon=icondata::LuTerminal />
                    "Start one over ssh"
                </h4>
                <p class=NOTE>
                    "The daemon runs cookie runtime serve on the other machine when a session first needs it. Install the same cookie version there, and check that ssh <host> cookie --version works without a password."
                </p>
                <div class="flex flex-col gap-2 sm:flex-row">
                    {field("Runtime ID", "ssh-id", "labpc", id)}
                    {field("ssh host", "ssh-host", "labpc or me@labpc.lan", host)}
                </div>
                {field("Only workspaces under (optional)", "ssh-root", "~/src", root)}
                {move || match template() {
                    Ok(template) => view! {
                        <pre id="ssh-preview" class="overflow-x-auto rounded-lg bg-surface-2 p-3 font-mono text-xs shadow-[inset_0_0_0_1px_var(--color-line)]">{template.toml()}</pre>
                    }
                    .into_any(),
                    Err(error) => view! {
                        <p id="ssh-preview" class=NOTE>
                            {if id.get().trim().is_empty() || host.get().trim().is_empty() {
                                "Name the runtime and the host to see the template.".to_owned()
                            } else {
                                error
                            }}
                        </p>
                    }
                    .into_any(),
                }}
                <div class="flex flex-wrap items-center gap-2">
                    <button
                        type="button"
                        id="ssh-add"
                        class=PRIMARY
                        disabled=move || template().is_err()
                        on:click=move |_| {
                            if let Ok(template) = template() {
                                workspace.add_runtime_template(template, outcome);
                            }
                        }
                    >
                        <Glyph icon=icondata::LuFileCode />
                        "Add to config.toml"
                    </button>
                </div>
                {move || outcome.get().map(|outcome| match outcome {
                    Ok(done) => view! {
                        <p id="ssh-outcome" class="flex items-start gap-2 text-sm text-ok">
                            <Glyph icon=icondata::LuCheck class="mt-1" />
                            {done}
                        </p>
                    }
                    .into_any(),
                    Err(error) => view! { <p id="ssh-outcome" class=ERROR>{error}</p> }.into_any(),
                })}
            </div>
            <div class="flex flex-col gap-2 border-t border-line pt-3" data-add="dial-in">
                <h4 class=heading>
                    <Glyph icon=icondata::LuPlug />
                    "Let one dial in"
                </h4>
                <p class=NOTE>
                    {move || if token.with(Option::is_some) {
                        "Run this on the other machine: it connects to this daemon and stays connected. It carries the daemon's runtime token, which lets a machine serve as a runtime and nothing more; keep it private. If the address is a placeholder, use the daemon's address as that machine reaches it (the daemon listens there with cookie daemon --listen 0.0.0.0:7419)."
                    } else {
                        "Run this on the other machine: it connects to this daemon and stays connected. Replace the placeholders with the daemon's address as that machine reaches it (the daemon listens there with cookie daemon --listen 0.0.0.0:7419) and its runtime token (cookie machine runtime-token on the daemon's machine prints it)."
                    }}
                </p>
                {field("Runtime ID (optional; the host's name otherwise)", "dial-id", "labpc", dial_id)}
                <textarea
                    id="dial-in-command"
                    readonly
                    rows="2"
                    class="w-full resize-none rounded-lg bg-surface-2 p-3 font-mono text-xs shadow-[inset_0_0_0_1px_var(--color-line)]"
                    prop:value=shown_command
                ></textarea>
                <div class="flex flex-wrap gap-2">
                <button
                    type="button"
                    id="dial-in-copy"
                    class=BUTTON
                    on:click=move |_| {
                        let text = command();
                        spawn_local(async move {
                            let copied = browser::copy_text(&text).await;
                            workspace.status.set(if copied {
                                "copied the dial-in command".into()
                            } else {
                                // The selection must hold the token, not its mask.
                                show_token.set(true);
                                browser::select_text("dial-in-command");
                                "copying needs a secure page; the command is selected, copy it with the keyboard".into()
                            });
                        });
                    }
                >
                    <Glyph icon=icondata::LuCopy />
                    "Copy"
                </button>
                <Show when=move || token.with(Option::is_some)>
                    <button
                        type="button"
                        id="dial-in-reveal"
                        class=BUTTON
                        aria-pressed=move || show_token.get().to_string()
                        on:click=move |_| show_token.update(|shown| *shown = !*shown)
                    >
                        <Glyph icon=Signal::derive(move || if show_token.get() { icondata::LuEyeOff } else { icondata::LuEye }) />
                        {move || if show_token.get() { "Hide token" } else { "Show token" }}
                    </button>
                </Show>
                </div>
            </div>
            <div class="flex flex-col gap-1 border-t border-line pt-3" data-add="guides">
                <h4 class=heading>
                    <Glyph icon=icondata::LuBookOpen />
                    "Guides"
                </h4>
                <ul class="flex flex-col">{guides}</ul>
            </div>
        </section>
    }
}

/// *Browse*: the Files view on `place`, or why it cannot open.
fn browse_button(
    workspace: Workspace,
    place: cookie_agent_client_state::files::FilesPlace,
) -> impl IntoView {
    let key = place.key();
    let title = match (&place.unavailable, &place.connect) {
        (None, _) => "Browse its files".to_owned(),
        (Some(_), Some(runtime)) => format!("Connect runtime `{runtime}` and browse its files"),
        (Some(reason), None) => reason.clone(),
    };
    view! {
        <button
            type="button"
            class=format!("{BUTTON} px-2")
            disabled=!place.choosable()
            title=title
            data-machine-browse=key.clone()
            on:click=move |_| workspace.browse_place(key.clone())
        >
            <Glyph icon=icondata::LuFolderOpen />
            <span class="hidden sm:inline">"Browse"</span>
        </button>
    }
}

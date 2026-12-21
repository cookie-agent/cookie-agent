//! The Scheduled prompts view (`/cron`, client protocol 1.15): every job
//! with its title, schedule and its plain reading, next fire, target,
//! state, and last outcome; the selected job's details, actions (edit,
//! enable or disable, run now, delete), and history; and the job form,
//! which the ⋮ menu's "Schedule a prompt" opens for the open session.

use std::time::Duration;

use cookie_agent_client_state::job_model::JobLevels;
use cookie_agent_client_state::{
    cron::{
        CronDraft, CronDraftTarget, delivery_label, detail_lines, fire_outcome, job_title,
        last_outcome, local_minute, parse_max_runs, parse_schedule, schedule_reading,
        schedule_text, state_label, target_label, until,
    },
    session_actions::permission_mode_label,
};
use cookie_agent_protocol::{
    CronFire, CronJob, CronJobId, CronMaxRuns, PermissionMode, ProducerDeliveryMode,
};
use leptos::prelude::*;

use super::{
    BUTTON, ERROR, NOTE, PRIMARY, ROW, empty_state, loading,
    manage::{CONFIRM, EDITOR_ACTIONS, EDITOR_PAGE, FIELD, STATE},
};
use crate::{
    cron::{JobModelData, clock_title, session_name, zone_at},
    icons::Glyph,
    modes::MODES,
    workspace::{CronForm, Workspace},
};

/// A select, as the form's fields.
pub(super) const SELECT: &str = "min-h-11 w-full rounded-lg bg-surface px-2 text-sm hover:shadow-[inset_0_0_0_1px_var(--color-faint)] focus:shadow-[inset_0_0_0_1px_var(--color-accent),0_0_0_3px_var(--color-accent-soft)] focus:outline-none shadow-[inset_0_0_0_1px_var(--color-line-2)]";

/// A field's label above it.
pub(super) const LABEL: &str = "flex flex-col gap-1 text-sm";

/// A detail that opens a session.
pub(super) const LINK: &str =
    "text-left font-bold text-accent underline-offset-2 hover:underline focus-visible:underline";

pub fn cron_page(workspace: Workspace) -> impl IntoView {
    // "in 5 minutes" moves on while the view shows.
    let now = RwSignal::new(crate::clock::now());
    let ticker = set_interval_with_handle(
        move || now.set(crate::clock::now()),
        Duration::from_secs(30),
    )
    .ok();
    on_cleanup(move || {
        if let Some(ticker) = ticker {
            ticker.clear();
        }
    });
    let confirm_delete = RwSignal::new(None::<CronJobId>);
    // The form renders once per opening: its fields keep what is typed.
    let form = Memo::new(move |_| workspace.cron_form.get());
    move || {
        if let Some(form) = form.get() {
            return cron_form(workspace, form).into_any();
        }
        let listing = match workspace.crons.get() {
            None => return loading("Reading scheduled prompts…").into_any(),
            Some(Err(error)) => return view! { <p class=ERROR>{error}</p> }.into_any(),
            Some(Ok(listing)) => listing,
        };
        let rows = if listing.jobs.is_empty() {
            empty_state(
                icondata::LuClock,
                "No scheduled prompts. Schedule one here, or from a session's ⋮ menu.",
            )
            .into_any()
        } else {
            listing
                .jobs
                .into_iter()
                .map(|job| job_row(workspace, job, now, confirm_delete))
                .collect_view()
                .into_any()
        };
        view! {
            {super::view_header(
                "Schedules",
                "Prompts sent to a session on a schedule. Cron times are the daemon host's local time; the times shown here are this browser's.",
                view! {
                    <button type="button" id="cron-new" class=PRIMARY on:click=move |_| workspace.new_cron_job()>
                        <Glyph icon=icondata::LuPlus />
                        "New schedule"
                    </button>
                },
            )}
            {(!listing.firing).then(|| view! {
                <p class=ERROR id="cron-firing-off">
                    "Firing is off ([cron] enabled = false): jobs stay, and each fire is recorded as skipped."
                </p>
            })}
            {move || workspace.cron_error.get().map(|error| view! { <p class=ERROR id="cron-error">{error}</p> })}
            {rows}
        }
        .into_any()
    }
}

/// A job's row: a click shows or hides its details.
fn job_row(
    workspace: Workspace,
    job: CronJob,
    now: RwSignal<jiff::Timestamp>,
    confirm_delete: RwSignal<Option<CronJobId>>,
) -> impl IntoView {
    let id = job.id.clone();
    let selected = {
        let id = id.clone();
        Memo::new(move |_| {
            workspace
                .cron_selected
                .with(|selected| selected.as_ref() == Some(&id))
        })
    };
    let zone = zone_at(crate::clock::now());
    let title = job_title(&job);
    let reading = schedule_reading(&job.schedule, job.max_runs, &zone);
    let schedule = schedule_text(&job.schedule, &zone);
    let data = JobModelData::of(workspace);
    let target = workspace.projects.with_untracked(|projects| {
        target_label(&job.target, projects, &data.models(), |session| {
            workspace
                .sessions
                .with_untracked(|sessions| session_name(sessions, session))
        })
    });
    let state = state_label(&job);
    let outcome = last_outcome(&job);
    let next = job.next_fire;
    let enabled = job.enabled;
    let toggle = {
        let id = id.clone();
        move |_| {
            workspace.cron_selected.update(|selected| {
                *selected = if selected.as_ref() == Some(&id) {
                    None
                } else {
                    Some(id.clone())
                };
            });
        }
    };
    let details = {
        let job = job.clone();
        move || {
            selected
                .get()
                .then(|| job_details(workspace, job.clone(), now, confirm_delete))
        }
    };
    // A right-click offers the job's actions without opening it.
    let context = RwSignal::new(None);
    let context_items = {
        let job = job.clone();
        move || {
            use super::row_menu::MenuItem;
            let (edited, toggled, ran, asked) =
                (job.clone(), job.id.clone(), job.id.clone(), job.id.clone());
            let enabled = job.enabled;
            vec![
                MenuItem {
                    id: "edit",
                    label: "Edit",
                    icon: icondata::LuPencil,
                    act: Callback::new(move |()| workspace.edit_cron(edited.clone())),
                    danger: false,
                    note: None,
                },
                MenuItem {
                    id: if enabled { "disable" } else { "enable" },
                    label: if enabled { "Disable" } else { "Enable" },
                    icon: if enabled {
                        icondata::LuPause
                    } else {
                        icondata::LuPlay
                    },
                    act: Callback::new(move |()| {
                        workspace.set_cron_enabled(toggled.clone(), !enabled)
                    }),
                    danger: false,
                    note: None,
                },
                MenuItem {
                    id: "run",
                    label: "Run now",
                    icon: icondata::LuSkipForward,
                    act: Callback::new(move |()| workspace.run_cron(ran.clone())),
                    danger: false,
                    note: None,
                },
                MenuItem {
                    id: "delete",
                    label: "Delete…",
                    icon: icondata::LuTrash2,
                    act: Callback::new(move |()| {
                        // The confirmation is in the job's details.
                        workspace.cron_selected.set(Some(asked.clone()));
                        confirm_delete.set(Some(asked.clone()));
                    }),
                    danger: true,
                    note: None,
                },
            ]
        }
    };
    view! {
        {super::row_menu::context_menu(context, (), title.clone(), context_items)}
        <div
            on:contextmenu=super::row_menu::on_context(context)
            class=move || format!(
                "cron-job flex flex-col gap-1 rounded-xl p-1 transition-shadow {}",
                if selected.get() {
                    "bg-raised shadow-[0_0_0_1px_var(--color-accent),0_0_0_4px_var(--color-accent-soft)]"
                } else {
                    "bg-raised shadow-[0_0_0_1px_var(--color-line),0_1px_2px_rgb(0_0_0/0.03)]"
                }
            )
            data-cron-job=id.to_string()
            data-title=title.clone()
            data-enabled=enabled.to_string()
        >
            <div class="relative">
            // On or off, in the row (docs/site/specs/web-polish.md, P5).
            <button
                type="button"
                role="switch"
                class="absolute top-1 right-1 z-[1] inline-flex h-11 w-11 items-center justify-center rounded-full lg:top-2.5 lg:right-2.5 lg:h-7"
                aria-checked=enabled.to_string()
                aria-label=if enabled { "Turn the schedule off" } else { "Turn the schedule on" }
                title=if enabled { "On: click to pause it" } else { "Off: click to turn it on" }
                data-cron-switch
                on:click={
                    let id = id.clone();
                    move |_| workspace.set_cron_enabled(id.clone(), !enabled)
                }
            >
                <span class="effort-switch" class:effort-switch-on=enabled aria-hidden="true"></span>
            </button>
            <button
                type="button"
                class=format!("{ROW} pr-16")
                aria-expanded=move || selected.get().to_string()
                on:click=toggle
            >
                <span class="flex w-full items-center gap-2">
                    <Glyph
                        icon=if enabled { icondata::LuClock } else { icondata::LuTimerOff }
                        class=if enabled { "text-accent" } else { "opacity-50" }
                    />
                    <span class="min-w-0 flex-1 truncate text-sm font-bold" data-cron-title>{title.clone()}</span>
                    <span class=STATE data-cron-state>{state}</span>
                </span>
                // The schedule in words, its cron line quietly after it
                // (docs/site/specs/web-polish.md, P5).
                <span class="pl-6 text-[0.8125rem] text-fg-2" data-cron-reading>
                    {reading}
                    <span class="ml-2 font-mono text-[0.6875rem] text-muted">{schedule}</span>
                </span>
                <span class=format!("flex w-full flex-wrap gap-x-3 pl-6 {NOTE}")>
                    <span data-cron-next>
                        {move || match next {
                            Some(next) => format!("next {} ({})", local_minute(next, &zone_at(next)), until(next, now.get())),
                            None => "no next fire".to_owned(),
                        }}
                    </span>
                    <span data-cron-target>{target}</span>
                    <span data-cron-outcome>{format!("last: {outcome}")}</span>
                </span>
            </button>
            </div>
            {details}
        </div>
    }
}

/// The selected job: its details, actions, and history, newest first. The
/// target and the session that created the job link to their sessions.
fn job_details(
    workspace: Workspace,
    job: CronJob,
    now: RwSignal<jiff::Timestamp>,
    confirm_delete: RwSignal<Option<CronJobId>>,
) -> impl IntoView {
    let zone = zone_at(crate::clock::now());
    let title = |session| {
        workspace
            .sessions
            .with_untracked(|sessions| session_name(sessions, session))
    };
    let data = JobModelData::of(workspace);
    let lines = workspace
        .projects
        .with_untracked(|projects| {
            detail_lines(
                &job,
                now.get_untracked(),
                &zone,
                projects,
                &data.models(),
                title,
            )
        })
        .into_iter()
        .map(|detail| {
            let value = match detail.session {
                Some(session) => view! {
                    <button
                        type="button"
                        class=LINK
                        data-cron-session=session.to_string()
                        title="Open this session"
                        on:click=move |_| {
                            workspace.open_view(crate::layout::View::Chat, None);
                            workspace.open_session(session);
                        }
                    >
                        {detail.value}
                    </button>
                }
                .into_any(),
                None => detail.value.into_any(),
            };
            view! {
                <dt class="text-xs font-bold text-muted">{detail.label}</dt>
                <dd class="min-w-0 text-sm break-words" data-cron-detail=detail.label>{value}</dd>
            }
        })
        .collect_view();
    let prompt = job.prompt.clone();
    let history = if job.history.is_empty() {
        view! { <p class=NOTE>"It has not fired yet."</p> }.into_any()
    } else {
        job.history
            .iter()
            .rev()
            .map(|fire| fire_line(workspace, fire))
            .collect_view()
            .into_any()
    };
    let title = job_title(&job);
    let edited = job.clone();
    let (toggled, enabled) = (job.id.clone(), job.enabled);
    let ran = job.id.clone();
    let asked = job.id.clone();
    let confirming = {
        let id = job.id.clone();
        move || confirm_delete.get().as_ref() == Some(&id)
    };
    let deleted = (job.id.clone(), title.clone());
    view! {
        <div class="flex flex-col gap-3 px-3 pb-2" data-cron-details>
            <dl class="grid grid-cols-[auto_1fr] items-baseline gap-x-3 gap-y-1">{lines}</dl>
            <div class="flex flex-col gap-1">
                <span class="text-xs font-bold text-muted">"Prompt"</span>
                <p class="rounded-md bg-sunken px-3 py-2 text-sm whitespace-pre-wrap break-words" data-cron-prompt>
                    {prompt}
                </p>
            </div>
            <div class="flex flex-wrap gap-2" data-cron-actions>
                <button type="button" class=BUTTON data-cron-action="edit" on:click=move |_| workspace.edit_cron(edited.clone())>
                    <Glyph icon=icondata::LuPencil />
                    "Edit"
                </button>
                <button
                    type="button"
                    class=BUTTON
                    data-cron-action=if enabled { "disable" } else { "enable" }
                    on:click=move |_| workspace.set_cron_enabled(toggled.clone(), !enabled)
                >
                    <Glyph icon=if enabled { icondata::LuPause } else { icondata::LuPlay } />
                    {if enabled { "Disable" } else { "Enable" }}
                </button>
                <button type="button" class=BUTTON data-cron-action="run" on:click=move |_| workspace.run_cron(ran.clone())>
                    <Glyph icon=icondata::LuSkipForward />
                    "Run now"
                </button>
                <button
                    type="button"
                    class=BUTTON
                    data-cron-action="delete"
                    on:click=move |_| confirm_delete.set(Some(asked.clone()))
                >
                    <Glyph icon=icondata::LuTrash2 />
                    "Delete"
                </button>
            </div>
            <Show when=confirming.clone()>
                <div class=CONFIRM role="alertdialog" data-cron-confirm>
                    <p class="text-sm">{format!("Delete {title}? The sessions it started stay.")}</p>
                    <div class="flex gap-2">
                        <button type="button" id="cron-delete-confirm" class=PRIMARY on:click={
                            let deleted = deleted.clone();
                            move |_| {
                                confirm_delete.set(None);
                                workspace.delete_cron(deleted.0.clone(), deleted.1.clone());
                            }
                        }>
                            "Delete"
                        </button>
                        <button type="button" class=BUTTON on:click=move |_| confirm_delete.set(None)>
                            "Keep it"
                        </button>
                    </div>
                </div>
            </Show>
            <div class="flex flex-col gap-1" data-cron-history>
                <span class="text-xs font-bold text-muted">"History"</span>
                {history}
            </div>
        </div>
    }
}

/// One fire of the history: when, what it did, and the session it went
/// to, which a click opens.
fn fire_line(workspace: Workspace, fire: &CronFire) -> impl IntoView {
    let at = fire.fired_at;
    let when = local_minute(at, &zone_at(at));
    let outcome = fire_outcome(fire);
    let session = fire.session_id;
    view! {
        <div class="flex min-h-11 flex-wrap items-center gap-x-3 text-sm" data-cron-fire>
            <span class="font-mono text-xs">{when}</span>
            <span class="min-w-0 flex-1 break-words" data-cron-fire-outcome>{outcome}</span>
            {session.map(|session| view! {
                <button
                    type="button"
                    class=BUTTON
                    data-cron-fire-session=session.to_string()
                    on:click=move |_| {
                        workspace.open_view(crate::layout::View::Chat, None);
                        workspace.open_session(session);
                    }
                >
                    <Glyph icon=icondata::LuExternalLink />
                    "Open session"
                </button>
            })}
        </div>
    }
}

/// The job form: a new job, or an edit of one.
fn cron_form(workspace: Workspace, form: CronForm) -> impl IntoView {
    let CronForm {
        editing,
        draft,
        session,
        template,
    } = form;
    let name = RwSignal::new(draft.name.clone());
    let prompt = RwSignal::new(draft.prompt.clone());
    let schedule = RwSignal::new(draft.schedule.clone());
    let max_runs = RwSignal::new(draft.max_runs.clone());
    let delivery = RwSignal::new(draft.delivery);
    let new = RwSignal::new(draft.target.is_new());
    let agent = RwSignal::new(if draft.agent.is_empty() {
        template.agent.to_string()
    } else {
        draft.agent.clone()
    });
    let model = RwSignal::new(draft.model.clone());
    let effort = RwSignal::new(draft.effort);
    let mode = RwSignal::new(draft.permission_mode);
    let thread_key = RwSignal::new(draft.thread_key.clone());
    let thread_prompt = RwSignal::new(draft.thread_prompt.clone());
    let title = RwSignal::new(draft.title.clone());
    let title_auto = RwSignal::new(draft.title_auto);
    // A form opened on an in-session target offers the open session's
    // project for "A new session each run".
    let project = RwSignal::new(if draft.target.is_new() {
        draft.project.clone()
    } else {
        template.project.clone()
    });
    let creating = editing.is_none();
    // A new-session job with a thread key: its later fires take a delivery.
    let threaded = move || new.get() && !thread_key.with(|key| key.trim().is_empty());
    // A plain reading of what is typed, or why it is not a schedule.
    let reading = move || {
        let zone = zone_at(crate::clock::now());
        match parse_schedule(&schedule.get()) {
            Err(message) => Err(message),
            Ok(parsed) => parse_max_runs(&max_runs.get()).map(|runs| {
                schedule_reading(&parsed, runs.unwrap_or(CronMaxRuns::Count(1)), &zone)
            }),
        }
    };
    let target_note = editing.as_ref().map(|job| {
        let data = JobModelData::of(workspace);
        workspace.projects.with_untracked(|projects| {
            target_label(&job.target, projects, &data.models(), |id| {
                workspace
                    .sessions
                    .with_untracked(|sessions| session_name(sessions, id))
            })
        })
    });
    let this_session = session.map(|(id, subagent)| {
        let kind = if subagent {
            "this subagent"
        } else {
            "this session"
        };
        workspace
            .sessions
            .with_untracked(|sessions| session_name(sessions, id))
            .map_or_else(|| kind.to_owned(), |name| format!("{kind}: {name}"))
    });
    let agents = {
        let mut agents: Vec<String> = untrack(|| workspace.selectable_agents())
            .into_iter()
            .map(|agent| agent.id.to_string())
            .collect();
        if !agents.contains(&agent.get_untracked()) {
            agents.insert(0, agent.get_untracked());
        }
        agents
    };
    let build = {
        let draft = draft.clone();
        let template = template.clone();
        move || {
            let mut draft = CronDraft {
                name: name.get_untracked(),
                prompt: prompt.get_untracked(),
                schedule: schedule.get_untracked(),
                max_runs: max_runs.get_untracked(),
                delivery: delivery.get_untracked(),
                permission_mode: mode.get_untracked(),
                model: model.get_untracked(),
                effort: effort.get_untracked(),
                agent: agent.get_untracked(),
                thread_key: thread_key.get_untracked(),
                thread_prompt: thread_prompt.get_untracked(),
                title: if new.get_untracked() {
                    title.get_untracked()
                } else {
                    String::new()
                },
                title_auto: new.get_untracked() && title_auto.get_untracked(),
                project: project.get_untracked(),
                ..draft.clone()
            };
            if creating {
                draft.target = match (new.get_untracked(), session) {
                    (false, Some((session, subagent))) => {
                        CronDraftTarget::Session { session, subagent }
                    }
                    _ => CronDraftTarget::New {
                        template: template.clone(),
                    },
                };
            }
            draft
        }
    };
    // Which thread the next fire goes to, as the schedule and key read now.
    let thread_preview = {
        let build = build.clone();
        Signal::derive(move || {
            schedule.track();
            thread_key.track();
            new.track();
            let now = crate::clock::now();
            build().thread_preview(now, &zone_at(now))
        })
    };
    let heading = match &editing {
        Some(job) => format!("Edit {}", job_title(job)),
        None => "Schedule a prompt".to_owned(),
    };
    view! {
        <div class=EDITOR_PAGE id="cron-form">
            <h2 class="text-sm font-bold">{heading}</h2>
            <label class=LABEL>
                <span class="font-bold">"Name"</span>
                <input
                    type="text"
                    id="cron-name"
                    class=FIELD
                    maxlength="80"
                    placeholder="optional; lists show the prompt's start without one"
                    prop:value=move || name.get()
                    on:input=move |event| name.set(event_target_value(&event))
                />
            </label>
            <label class=LABEL>
                <span class="font-bold">"Prompt"</span>
                <crate::code_editor::CodeArea
                    id="cron-prompt"
                    class="min-h-[8rem] w-full resize-y rounded-lg bg-surface p-2 text-sm hover:shadow-[inset_0_0_0_1px_var(--color-faint)] focus:shadow-[inset_0_0_0_1px_var(--color-accent),0_0_0_3px_var(--color-accent-soft)] focus:outline-none shadow-[inset_0_0_0_1px_var(--color-line-2)]"
                    frame="min-h-[8rem] w-full overflow-hidden rounded-lg shadow-[inset_0_0_0_1px_var(--color-line-2)] focus-within:shadow-[inset_0_0_0_1px_var(--color-accent),0_0_0_3px_var(--color-accent-soft)]"
                    language="markdown"
                    prose=true
                    text=prompt
                    on_input=Callback::new(move |text| prompt.set(text))
                />
            </label>
            <div class="grid gap-2 sm:grid-cols-[2fr_1fr]">
                <label class=LABEL>
                    <span class="font-bold">"Schedule"</span>
                    <input
                        type="text"
                        id="cron-schedule"
                        class=FIELD
                        placeholder="0 3 * * *  or  in 20m"
                        prop:value=move || schedule.get()
                        on:input=move |event| schedule.set(event_target_value(&event))
                    />
                </label>
                <label class=LABEL>
                    <span class="font-bold">"Runs"</span>
                    <input
                        type="text"
                        id="cron-max-runs"
                        class=FIELD
                        placeholder="1"
                        prop:value=move || max_runs.get()
                        on:input=move |event| max_runs.set(event_target_value(&event))
                    />
                </label>
            </div>
            <p class=NOTE id="cron-reading" data-valid=move || reading().is_ok().to_string()>
                {move || {
                    if schedule.with(|text| text.trim().is_empty()) {
                        return "Five cron fields (minute hour day month weekday) in the daemon host's time, or a delay such as in 20m. Runs: a whole number, 0 or less for no limit; 1 when empty.".to_owned();
                    }
                    reading().unwrap_or_else(|message| message)
                }}
            </p>
            {match target_note {
                Some(target) => view! {
                    <p class="text-sm" id="cron-target">{format!("Target: {target}")}</p>
                }
                .into_any(),
                None => view! {
                    <div class="flex flex-col gap-1" role="radiogroup" aria-label="Target">
                        <span class="text-sm font-bold">"Target"</span>
                        <div class="flex flex-wrap gap-2">
                            {this_session.clone().map(|label| view! {
                                <button
                                    type="button"
                                    id="cron-target-session"
                                    role="radio"
                                    class=move || format!("{BUTTON} {}", if new.get() { "" } else { "bg-sunken" })
                                    aria-checked=move || (!new.get()).to_string()
                                    on:click=move |_| new.set(false)
                                >
                                    {label}
                                </button>
                            })}
                            <button
                                type="button"
                                id="cron-target-new"
                                role="radio"
                                class=move || format!("{BUTTON} {}", if new.get() { "bg-sunken" } else { "" })
                                aria-checked=move || new.get().to_string()
                                on:click=move |_| new.set(true)
                            >
                                "A new session each run"
                            </button>
                        </div>
                    </div>
                }
                .into_any(),
            }}
            <Show when=move || !new.get() || threaded()>
                <label class=LABEL>
                    <span class="font-bold">"Delivery"</span>
                    <select
                        id="cron-delivery"
                        class=SELECT
                        on:change=move |event| delivery.set(if event_target_value(&event) == "steer" {
                            ProducerDeliveryMode::Steer
                        } else {
                            ProducerDeliveryMode::Queue
                        })
                    >
                        {[ProducerDeliveryMode::Queue, ProducerDeliveryMode::Steer].map(|choice| view! {
                            <option value=delivery_label(choice) selected=move || delivery.get() == choice>
                                {match choice {
                                    ProducerDeliveryMode::Queue => "queue: after the current turn",
                                    ProducerDeliveryMode::Steer => "steer: into the running turn",
                                }}
                            </option>
                        })}
                    </select>
                </label>
            </Show>
            <Show when=move || new.get()>
                <div class="grid gap-2 sm:grid-cols-2">
                    <label class=LABEL>
                        <span class="font-bold">"Agent"</span>
                        <select id="cron-agent" class=SELECT on:change=move |event| agent.set(event_target_value(&event))>
                            {agents.clone().into_iter().map(|id| {
                                let (chosen, value) = (id.clone(), id.clone());
                                view! { <option value=value selected=move || agent.get() == chosen>{id}</option> }
                            }).collect_view()}
                        </select>
                    </label>
                    <label class=LABEL>
                        <span class="font-bold">"Model"</span>
                        {model_select(workspace, "cron-model", "", agent, model)}
                    </label>
                    <label class=LABEL>
                        <span class="font-bold">"Permission mode"</span>
                        <select
                            id="cron-mode"
                            class=SELECT
                            on:change=move |event| {
                                let value = event_target_value(&event);
                                mode.set(MODES.iter().map(|choice| choice.mode).find(|choice| permission_mode_label(*choice) == value));
                            }
                        >
                            <option value="" selected=move || mode.get().is_none()>
                                {format!("{} (the default)", permission_mode_label(PermissionMode::AutoApproveN))}
                            </option>
                            {MODES.iter().map(|choice| {
                                let value = choice.mode;
                                view! {
                                    <option value=permission_mode_label(value) selected=move || mode.get() == Some(value)>
                                        {format!("{} ({}) — {}", choice.label, permission_mode_label(value), choice.description)}
                                    </option>
                                }
                            }).collect_view()}
                        </select>
                    </label>
                </div>
                {level_control(workspace, "cron-effort", agent, model, effort)}
                {project_field(workspace, "cron-project", project)}
                <p class=NOTE>"Each run starts a session of this agent in this project; only you can choose its permission mode, agents' jobs always start in auto-n; an agent may choose its model and level too."</p>
                <label class=LABEL>
                    <span class="font-bold">"Thread key"</span>
                    <input
                        type="text"
                        id="cron-thread-key"
                        class=FIELD
                        placeholder="%Y-%m-%d for a session per day; main for one session"
                        prop:value=move || thread_key.get()
                        on:input=move |event| thread_key.set(event_target_value(&event))
                    />
                </label>
                <p class=NOTE id="cron-thread-preview">
                    {move || match thread_preview.get() {
                        Some(key) => format!("The next fire goes to the session for {key}."),
                        None => "Fires with the same key go into one session, which the first of them starts. A time format (strftime of the fire's time) or a fixed word; blank for a new session each run.".to_owned(),
                    }}
                </p>
                <label class=LABEL>
                    <span class="font-bold">"Thread prompt"</span>
                    <crate::code_editor::CodeArea
                        id="cron-thread-prompt"
                        class="min-h-[6rem] w-full resize-y rounded-lg bg-surface p-2 text-sm hover:shadow-[inset_0_0_0_1px_var(--color-faint)] focus:shadow-[inset_0_0_0_1px_var(--color-accent),0_0_0_3px_var(--color-accent-soft)] focus:outline-none shadow-[inset_0_0_0_1px_var(--color-line-2)]"
                        frame="min-h-[8rem] w-full overflow-hidden rounded-lg shadow-[inset_0_0_0_1px_var(--color-line-2)] focus-within:shadow-[inset_0_0_0_1px_var(--color-accent),0_0_0_3px_var(--color-accent-soft)]"
                        language="markdown"
                        prose=true
                        placeholder="optional; sent as your message when a session starts, and again after each compaction"
                        text=thread_prompt
                        on_input=Callback::new(move |text| thread_prompt.set(text))
                    />
                </label>
                // What the sessions are called (docs/site/specs/webhooks-view.md
                // section 6).
                <label class=LABEL>
                    <span class="font-bold">"Session title"</span>
                    <input
                        type="text"
                        id="cron-title"
                        class=FIELD
                        maxlength="96"
                        placeholder="the job's name when empty; the thread key or the time follows it"
                        class:opacity-60=move || title_auto.get()
                        prop:value=move || title.get()
                        on:input=move |event| title.set(event_target_value(&event))
                    />
                </label>
                <button
                    type="button"
                    role="switch"
                    id="cron-title-auto"
                    class="inline-flex min-h-11 w-fit items-center gap-2 rounded-lg pr-2 text-[0.8125rem] text-fg-2 hover:text-fg lg:min-h-8"
                    aria-checked=move || title_auto.get().to_string()
                    on:click=move |_| title_auto.update(|auto| *auto = !*auto)
                >
                    <span class="effort-switch" class:effort-switch-on=move || title_auto.get() aria-hidden="true"></span>
                    "Let the model name each session after its first turn"
                </button>
            </Show>
            {move || workspace.cron_error.get().map(|error| view! { <p class=ERROR id="cron-error">{error}</p> })}
            <div class=EDITOR_ACTIONS>
                <button type="button" id="cron-save" class=PRIMARY disabled=move || workspace.cron_submitting.get() on:click=move |_| workspace.save_cron(build())>
                    {if creating { "Schedule" } else { "Save" }}
                </button>
                <button type="button" id="cron-cancel" class=BUTTON on:click=move |_| workspace.close_cron_form()>
                    "Cancel"
                </button>
            </div>
        </div>
    }
}

/// A run session's clock mark in the session list: a click opens the job
/// that started the session, while a press that moves drags the row like
/// the rest of it.
pub fn clock_mark(workspace: Workspace, cron: cookie_agent_protocol::SessionCron) -> impl IntoView {
    let job = cron.job_id.clone();
    let title = {
        let cron = cron.clone();
        move || {
            workspace.crons.with(|crons| {
                let jobs = crons
                    .as_ref()
                    .and_then(|crons| crons.as_ref().ok())
                    .map(|crons| crons.jobs.as_slice())
                    .unwrap_or_default();
                clock_title(&cron, jobs)
            })
        }
    };
    view! {
        <span
            class="hit-area relative inline-flex shrink-0 text-accent opacity-80 hover:opacity-100"
            role="link"
            tabindex="0"
            aria-label=title.clone()
            title=title
            data-session-cron=cron.job_id.to_string()
            on:click=move |event: leptos::ev::MouseEvent| {
                event.stop_propagation();
                workspace.open_cron_job(job.clone());
            }
        >
            <Glyph icon=icondata::LuClock class="text-xs" />
        </span>
    }
}

/// [`project_select`] with its label, for the cron form.
fn project_field(
    workspace: Workspace,
    id: &'static str,
    project: RwSignal<Option<cookie_agent_protocol::ProjectId>>,
) -> impl IntoView {
    view! {
        <label class=LABEL>
            <span class="font-bold">"Project"</span>
            {project_select(workspace, id, project)}
        </label>
    }
}

/// The model a new-session job's or webhook's sessions run: the agent's
/// own, `default_model`, `small_model`, `utility_model`, or a model key; for
/// an ACP agent, its own models. A value the list does not know stays as it
/// is.
pub(super) fn model_select(
    workspace: Workspace,
    id: &'static str,
    label: &'static str,
    agent: RwSignal<String>,
    model: RwSignal<String>,
) -> impl IntoView {
    let choices = move || {
        let agent = agent.get();
        let current = model.get_untracked();
        let data = JobModelData::of(workspace);
        data.models().choices(&agent, &current)
    };
    view! {
        <select id=id class=SELECT aria-label=label on:change=move |event| model.set(event_target_value(&event))>
            {move || choices().into_iter().map(|choice| {
                let chosen = choice.value.clone();
                view! { <option value=choice.value selected=move || model.get() == chosen>{choice.label}</option> }
            }).collect_view()}
        </select>
    }
}

/// The level of the model the job resolves to now, as a session's model
/// chip offers it; the user sees level names, and picking one saves the
/// middle of its band (`docs/site/specs/delegate-model-effort.md` section
/// 8.4). Nothing is shown while no levels are known. Another model keeps
/// the stored number, which lands on its levels.
pub(super) fn level_control(
    workspace: Workspace,
    id: &'static str,
    agent: RwSignal<String>,
    model: RwSignal<String>,
    effort: RwSignal<Option<i64>>,
) -> impl IntoView {
    move || {
        let (agent, model) = (agent.get(), model.get());
        let data = JobModelData::of(workspace);
        let levels = data
            .models()
            .levels(&agent, &model)
            .filter(JobLevels::choosable)?;
        let current = levels
            .selected(effort.get_untracked())
            .map(|level| level.id.clone());
        let shown = levels.levels.clone();
        let on_choose = Callback::new(move |level: String| effort.set(levels.effort_of(&level)));
        Some(view! {
            <div class="px-1" id=id>
                <super::effort::EffortControl
                    levels=shown
                    current
                    on_choose
                    large=workspace.narrow.get_untracked()
                />
            </div>
        })
    }
}

/// The project a new-session job's or webhook's sessions go in: none, or
/// one of the daemon's projects; one deleted since stays as its ID.
pub(super) fn project_select(
    workspace: Workspace,
    id: &'static str,
    project: RwSignal<Option<cookie_agent_protocol::ProjectId>>,
) -> impl IntoView {
    let choices = move || {
        let mut choices: Vec<(String, String)> = workspace.projects.with(|projects| {
            projects
                .iter()
                .map(|info| {
                    (
                        info.id.as_str().to_owned(),
                        cookie_agent_client_state::projects::project_label(Some(info)),
                    )
                })
                .collect()
        });
        if let Some(current) = project.get_untracked()
            && !choices.iter().any(|(id, _)| id == current.as_str())
        {
            choices.push((
                current.as_str().to_owned(),
                format!("{} (deleted)", current.as_str()),
            ));
        }
        choices
    };
    view! {
            <select
                id=id
                class=SELECT
                aria-label="Project"
                on:change=move |event| {
                    let value = event_target_value(&event);
                    let current = project.get_untracked();
                    project.set(if value.is_empty() {
                        None
                    } else {
                        workspace
                            .projects
                            .with_untracked(|projects| {
                                projects
                                    .iter()
                                    .find(|info| info.id.as_str() == value)
                                    .map(|info| info.id.clone())
                            })
                            .or(current.filter(|current| current.as_str() == value))
                    });
                }
            >
                <option value="" selected=move || project.with(Option::is_none)>
                    {cookie_agent_client_state::projects::NO_PROJECT}
                </option>
                {move || choices().into_iter().map(|(value, label)| {
                    let chosen = value.clone();
                    view! {
                        <option
                            value=value
                            selected=move || project.with(|project| project.as_ref().is_some_and(|project| project.as_str() == chosen))
                        >
                            {label}
                        </option>
                    }
                }).collect_view()}
            </select>
    }
}

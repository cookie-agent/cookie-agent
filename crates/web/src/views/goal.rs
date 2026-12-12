//! The strip above the composer and the Goal tab in the session panel.

use std::time::Duration;

use cookie_agent_client_state::rows::{goal_bar_shows, goal_elapsed, goal_status_label};
use cookie_agent_protocol::{GoalLifecycleAction, GoalState, GoalStatus};
use leptos::prelude::*;

use super::{NOTE, PRIMARY, built_on, depth::FIELD, empty_state};
use crate::{
    goal::{GoalCommand, action_label, goal_actions, goal_progress, requirement_mark},
    icons::Glyph,
    workspace::Workspace,
};

fn clock() -> RwSignal<jiff::Timestamp> {
    let now = RwSignal::new(jiff::Timestamp::now());
    let ticker = set_interval_with_handle(
        move || now.set(jiff::Timestamp::now()),
        Duration::from_secs(1),
    )
    .ok();
    on_cleanup(move || {
        if let Some(ticker) = ticker {
            ticker.clear();
        }
    });
    now
}

#[derive(Clone, Copy, PartialEq)]
struct State {
    key: &'static str,
    label: &'static str,
    icon: icondata::Icon,
}

fn shown_state(status: GoalStatus, waiting: bool) -> State {
    let (label, icon) = match status {
        GoalStatus::Active if waiting => {
            return State {
                key: "waiting",
                label: "Waiting",
                icon: icondata::LuClock,
            };
        }
        GoalStatus::Active => ("Active", icondata::LuTarget),
        GoalStatus::Paused => ("Paused", icondata::LuCirclePause),
        GoalStatus::Blocked => ("Blocked", icondata::LuTriangleAlert),
        GoalStatus::Completed => ("Completed", icondata::LuCircleCheck),
        GoalStatus::Cancelled => ("Cancelled", icondata::LuX),
    };
    State {
        key: goal_status_label(status),
        label,
        icon,
    }
}

fn controls(workspace: Workspace, status: GoalStatus, compact: bool) -> impl IntoView {
    let actions = goal_actions(status, !workspace.writable());
    let buttons = actions.iter().map(|&action| {
        let cancel = action == GoalLifecycleAction::Cancel;
        let icon = match action {
            GoalLifecycleAction::Pause => icondata::LuPause,
            GoalLifecycleAction::Resume => icondata::LuPlay,
            GoalLifecycleAction::Cancel => icondata::LuX,
        };
        let word = action_label(action);
        let label = format!("{word} goal");
        view! {
            <button
                type="button"
                class=if compact {
                    "goal-bar-control inline-flex shrink-0 items-center justify-center gap-1 rounded-md text-xs font-medium text-fg-2 hover:bg-hover hover:text-fg active:bg-press focus-visible:-outline-offset-2"
                } else if action == GoalLifecycleAction::Resume {
                    PRIMARY
                } else {
                    "inline-flex min-h-11 items-center gap-1.5 rounded-lg bg-sunken px-3 text-[0.8125rem] font-medium hover:bg-hover active:bg-press lg:min-h-9"
                }
                data-goal-action=word.to_lowercase()
                aria-label=label.clone()
                title=label
                on:click=move |_| workspace.goal_command(GoalCommand::Lifecycle(action))
            >
                {(!cancel || compact).then(|| view! { <Glyph icon=icon class="text-sm" /> })}
                {if compact {
                    (!cancel).then(|| view! { <span class="goal-bar-verb">{word}</span> }).into_any()
                } else {
                    (if cancel { "Cancel goal" } else { word }).into_any()
                }}
            </button>
        }
    }).collect_view();
    (!actions.is_empty()).then(|| view! {
        <div class=if compact { "goal-bar-controls flex shrink-0 items-center" } else { "mt-2 flex flex-wrap gap-2 border-t border-line pt-3" }>
            {buttons}
        </div>
    })
}

#[component]
pub(super) fn GoalBar(workspace: Workspace) -> impl IntoView {
    let goal = Memo::new(move |_| workspace.goal().filter(|goal| goal_bar_shows(goal.status)));
    let status = Memo::new(move |_| goal.with(|goal| goal.as_ref().map(|goal| goal.status)));
    view! {
        <Show when=move || status.get().is_some()>
            {goal_bar(workspace, goal, status)}
        </Show>
    }
}

fn goal_bar(
    workspace: Workspace,
    goal: Memo<Option<GoalState>>,
    status: Memo<Option<GoalStatus>>,
) -> impl IntoView {
    let now = clock();
    let waiting = Memo::new(move |_| {
        (status.get() == Some(GoalStatus::Active))
            .then(|| workspace.goal_wait())
            .flatten()
    });
    let state = Memo::new(move |_| {
        shown_state(
            status.get().unwrap_or(GoalStatus::Active),
            waiting.with(Option::is_some),
        )
    });
    let subject = move || {
        goal.with(|goal| {
            goal.as_ref().map(|goal| {
                let text = if goal.status == GoalStatus::Blocked {
                    goal.reason.as_deref().unwrap_or(&goal.objective)
                } else {
                    &goal.objective
                };
                waiting
                    .get()
                    .unwrap_or_else(|| text.split_whitespace().collect::<Vec<_>>().join(" "))
            })
        })
    };
    let progress = Memo::new(move |_| {
        goal.with(|goal| {
            goal.as_ref()
                .and_then(|goal| goal_progress(&goal.requirements))
        })
    });
    let elapsed = Memo::new(move |_| {
        goal.with(|goal| goal.as_ref().map(|goal| goal_elapsed(goal, now.get())))
    });
    view! {
        <div class="goal-bar mx-auto flex max-w-[44.25rem] items-center" id="goal-bar" data-goal-status=move || state.get().key>
            <button
                type="button"
                id="goal-open"
                class="goal-bar-open flex min-w-0 flex-1 items-center rounded-md text-left hover:bg-hover focus-visible:-outline-offset-2"
                aria-label="Open goal details"
                aria-describedby="goal-overview"
                title=subject
                on:click=move |_| workspace.goal_command(GoalCommand::Show)
            >
                <span class="goal-state flex shrink-0 items-center gap-1.5 font-semibold whitespace-nowrap">
                    <Glyph icon=Signal::derive(move || state.get().icon) class="text-sm" />
                    {move || state.get().label}
                </span>
                <span class="goal-bar-subject flex-1 truncate text-fg" data-goal-subject>{subject}</span>
                <span class="goal-bar-stats flex shrink-0 items-center text-xs whitespace-nowrap text-muted tabular-nums">
                    {move || progress.get().map(|(done, total)| view! {
                        <span class="flex items-center gap-1" data-goal-met=done data-goal-total=total title=format!("{done} of {total} requirements met")>
                            <Glyph icon=icondata::LuListChecks class="goal-bar-list-icon text-sm" />
                            {format!("{done}/{total}")}<span class="goal-bar-met-word">" met"</span>
                        </span>
                        <span aria-hidden="true">"·"</span>
                    })}
                    <span data-goal-elapsed>{move || elapsed.get()}</span>
                </span>
                <Glyph icon=icondata::LuChevronUp class="goal-bar-chevron text-sm text-muted" />
            </button>
            <span id="goal-overview" class="sr-only">
                {move || {
                    let status = state.get().label;
                    let subject = subject().unwrap_or_default();
                    let progress = progress.get().map_or_else(String::new, |(met, total)| format!(". {met} of {total} requirements met"));
                    let time = elapsed.get().unwrap_or_default();
                    format!("{status}: {subject}{progress}. {time} elapsed")
                }}
            </span>
            {built_on(move || (status.get(), workspace.writable()), move || status.get().map(|status| controls(workspace, status, true)))}
        </div>
    }
}

pub(super) fn goal_sheet(workspace: Workspace) -> impl IntoView {
    let goal = Memo::new(move |_| workspace.goal());
    let now = clock();
    let waiting = Memo::new(move |_| {
        goal.with(|goal| {
            goal.as_ref()
                .is_some_and(|goal| goal.status == GoalStatus::Active)
        })
        .then(|| workspace.goal_wait())
        .flatten()
    });
    let can_set = move || {
        workspace.viewing_root()
            && workspace.writable()
            && !goal.with(|goal| {
                goal.as_ref()
                    .is_some_and(|goal| goal_bar_shows(goal.status))
            })
    };
    view! {
        {built_on(move || (goal.get(), waiting.get(), workspace.writable()), move || {
            let Some(goal) = goal.get() else {
                return empty_state(icondata::LuTarget, "No goal is set.").into_any();
            };
            let waiting = waiting.get();
            let state = shown_state(goal.status, waiting.is_some());
            let status = goal.status;
            let progress = goal_progress(&goal.requirements);
            let elapsed = { let goal = goal.clone(); move || format!("{} elapsed", goal_elapsed(&goal, now.get())) };
            let requirements = goal.requirements.into_iter().map(|item| {
                let (icon, label, tone) = requirement_mark(item.status);
                let value = match item.status {
                    cookie_agent_protocol::GoalRequirementStatus::Pending => "pending",
                    cookie_agent_protocol::GoalRequirementStatus::InProgress => "in_progress",
                    cookie_agent_protocol::GoalRequirementStatus::Completed => "completed",
                    cookie_agent_protocol::GoalRequirementStatus::Unknown => "unknown",
                };
                view! {
                    <li class="flex items-start gap-2.5 py-1.5 text-[0.8125rem]" data-goal-requirement=value>
                        <Glyph icon=icon class=format!("mt-0.5 text-sm {tone}") />
                        <span class="min-w-0 flex-1 whitespace-pre-wrap wrap-anywhere">{item.description}</span>
                        <span class=format!("shrink-0 text-xs font-medium {tone}")>{label}</span>
                    </li>
                }
            }).collect_view();
            view! {
                <div class="flex flex-col gap-3 px-1 py-0.5" data-goal-detail data-goal-status=state.key>
                    <div class="flex items-center gap-2 text-xs text-muted">
                        <span class="goal-state flex items-center gap-1.5 font-semibold">
                            <Glyph icon=state.icon class="text-sm" />{state.label}
                        </span>
                        <span aria-hidden="true">"·"</span>
                        <span data-goal-elapsed>{elapsed}</span>
                    </div>
                    <h3 id="goal-objective" class="text-base leading-snug font-semibold whitespace-pre-wrap wrap-anywhere">{goal.objective}</h3>
                    {waiting.map(|wait| reason("Waiting for a result", wait))}
                    {goal.reason.map(|text| reason(match status {
                        GoalStatus::Completed => "Completion evidence",
                        GoalStatus::Blocked => "Needs your input",
                        GoalStatus::Active => "Previous blocker",
                        _ => "Reason",
                    }, text))}
                    {progress.map(|(done, total)| view! {
                        <section aria-labelledby="goal-requirements" class="mt-1">
                            <div class="mb-1 flex flex-wrap items-baseline gap-2 text-[0.8125rem]">
                                <h4 id="goal-requirements" class="font-semibold">"Requirements"</h4>
                                <span class="text-xs text-muted tabular-nums" data-goal-met=done data-goal-total=total>{format!("{done} of {total} met")}</span>
                            </div>
                            <ol role="list">{requirements}</ol>
                        </section>
                    })}
                    {controls(workspace, status, false)}
                </div>
            }.into_any()
        })}
        <Show when=can_set>
            <label class="mt-3 flex flex-col gap-1 text-sm">
                <span>"New objective"</span>
                <textarea
                    id="goal-input"
                    rows="3"
                    class=FIELD
                    prop:value=move || workspace.goal_draft.get()
                    on:input=move |event| workspace.goal_draft.set(event_target_value(&event))
                ></textarea>
            </label>
            <button
                type="button"
                id="goal-set"
                class=PRIMARY
                on:click=move |_| {
                    let objective = workspace.goal_draft.get_untracked();
                    if objective.trim().is_empty() {
                        workspace.status.set("goal objective must not be empty".into());
                        return;
                    }
                    workspace.goal_draft.set(String::new());
                    workspace.panel.set(None);
                    workspace.goal_command(GoalCommand::Objective(objective.trim().to_owned()));
                }
            >
                "Set the goal"
            </button>
        </Show>
        <Show when=move || !workspace.viewing_root()>
            <p class=NOTE>"Goals belong to root sessions."</p>
        </Show>
    }
}

fn reason(heading: &'static str, text: String) -> impl IntoView {
    view! {
        <div class="goal-reason rounded-lg px-3 py-2 text-[0.8125rem]" data-goal-reason>
            <h4 class="goal-state mb-0.5 font-semibold">{heading}</h4>
            <p class="text-fg-2 whitespace-pre-wrap wrap-anywhere">{text}</p>
        </div>
    }
}

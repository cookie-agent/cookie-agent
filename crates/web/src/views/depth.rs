//! The session-depth parts of the page: the goal and
//! background bars, the draft's files and the ways to attach them, and the
//! goal, background, skills, permissions, and message sheets.

use std::time::Duration;

use cookie_agent_client_state::{
    cut_points::CutPoint,
    format::format_clock_elapsed,
    media_type_word,
    permissions::{PermissionRow, parse_rule_key, rule_runtimes, takes_runtime},
    uploads::{ChipBadge, chip_badge},
};
use leptos::{ev, prelude::*};

use super::{
    BUTTON, EFFECTS, GoalCommand, ICON_BUTTON, NOTE, PRIMARY, PermissionEffect,
    PermissionRuleSource, ROW, action_label, built_on, effect_label, empty_state, goal_actions,
    loading, permission_actions, permission_rows, source_label, status_name,
};
use crate::{
    attach::{accept_attribute, accepts_images, camera_accept_attribute},
    files::{CAMERA_INPUT, FILE_INPUT, files_of, pick_files},
    icons::Glyph,
    workspace::{Confirm, PendingUpload, RuleRef, Workspace},
};

/// The attach and camera buttons, round inside the composer's box: 36 px
/// to see, 44 px to hit.
const ATTACH_BUTTON: &str = "hit-area inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-full text-muted hover:bg-hover hover:text-fg active:bg-press disabled:cursor-not-allowed disabled:opacity-40";
const BAR: &str = "flex flex-wrap items-center gap-2 border-t border-line px-3 py-1 text-sm";
pub(super) const FIELD: &str = "min-h-11 rounded-lg bg-surface px-3 font-mono text-[0.8125rem] shadow-[inset_0_0_0_1px_var(--color-line-2)] transition-shadow placeholder:text-faint hover:shadow-[inset_0_0_0_1px_var(--color-faint)] focus:shadow-[inset_0_0_0_1px_var(--color-accent),0_0_0_3px_var(--color-accent-soft)] focus:outline-none lg:min-h-9";

/// The draft's files as chips, each marked when the model sees only its
/// name (as `attachment.delivery` answers, else as the model's accepted
/// media say), and warned when nothing the model has can read it; and an
/// offer to downscale an image too large to attach or to attach a file that
/// could not be read as a file.
#[component]
pub fn DraftFiles(workspace: Workspace) -> impl IntoView {
    view! {
        {move || {
            workspace
                .attach_offer
                .get()
                .map(|offer| {
                    let downscale = offer.limits.is_some();
                    let question = if downscale { "Downscale and attach?" } else { "Attach it as a file?" };
                    view! {
                        <div id="downscale-offer" class=format!("{BAR} bg-surface-2")>
                            <Glyph icon=icondata::LuTriangleAlert class="text-accent" />
                            <span class="min-w-0 flex-1">
                                {format!("{}. {question}", offer.reason.trim_end_matches('.'))}
                            </span>
                            {if downscale {
                                view! {
                                    <button
                                        type="button"
                                        id="downscale-accept"
                                        class=PRIMARY
                                        on:click=move |_| workspace.accept_downscale()
                                    >
                                        "Downscale and attach"
                                    </button>
                                }
                                    .into_any()
                            } else {
                                view! {
                                    <button
                                        type="button"
                                        id="file-offer-accept"
                                        class=PRIMARY
                                        title="The model sees its name and size, and can copy it to a machine"
                                        on:click=move |_| workspace.accept_as_file()
                                    >
                                        "Attach as file"
                                    </button>
                                }
                                    .into_any()
                            }}
                            <button
                                type="button"
                                class=BUTTON
                                title=if downscale { "Attach it as it is: the model sees its name only" } else { "Drop it" }
                                on:click=move |_| workspace.dismiss_offer()
                            >
                                "Dismiss"
                            </button>
                        </div>
                    }
                })
        }}
        <Show when=move || { !workspace.attachments.with(Vec::is_empty) || workspace.draft_uploads() != 0 }>
            <div id="draft-files" class="flex flex-wrap gap-1 border-t border-line px-3 py-1">
                {move || {
                    let attached = workspace.attachments.get();
                    // A picture's chip shows it from its bytes in the page,
                    // kept while a draft attaches it.
                    workspace.prune_draft_thumbnails(&attached);
                    attached
                        .into_iter()
                        .map(|artifact| {
                            let sha256 = artifact.sha256.clone();
                            let accepted = workspace.accepted_media();
                            let delivery = workspace
                                .deliveries
                                .with(|deliveries| deliveries.get(&artifact.sha256).cloned());
                            let badge = chip_badge(&artifact, delivery.as_ref(), accepted.as_ref());
                            let thumbnail = crate::workspace::draft_thumbnail(&artifact.sha256);
                            let label = format!(
                                "{} · {} · {}",
                                artifact.display_name(),
                                media_type_word(&artifact.media_type),
                                cookie_agent_protocol::human_bytes(artifact.byte_length),
                            );
                            let pad = if thumbnail.is_some() { "pl-1" } else { "pl-3" };
                            view! {
                                <span
                                    class=format!("attachment-chip flex items-center gap-1.5 rounded-full bg-sunken {pad} font-mono text-xs")
                                    title=artifact.media_type.clone()
                                >
                                    {match thumbnail {
                                        Some(url) => view! {
                                            <img src=url alt="" draggable="false" class="size-8 shrink-0 rounded-full object-cover" data-chip-thumbnail />
                                        }
                                            .into_any(),
                                        None => view! { <Glyph icon=icondata::LuPaperclip class="opacity-70" /> }.into_any(),
                                    }}
                                    <span class="min-w-0 truncate">{label}</span>
                                    {badge.map(|badge| match badge {
                                        ChipBadge::NameOnly(reason) => view! {
                                            <span class="linked rounded-full bg-surface-2 px-2 text-muted" title=reason>
                                                "linked"
                                            </span>
                                        }
                                            .into_any(),
                                        ChipBadge::CantRead(reason) => view! {
                                            <span class="cant-read shrink-0 rounded-full bg-warn-soft px-2 text-warn" title=reason>
                                                "model can't read it"
                                            </span>
                                        }
                                            .into_any(),
                                    })}
                                    <button
                                        type="button"
                                        class="inline-flex min-h-11 min-w-11 items-center justify-center rounded-full hover:bg-press active:bg-press"
                                        aria-label="Remove"
                                        title="Remove"
                                        on:click=move |_| workspace.remove_attachment(&sha256)
                                    >
                                        <Glyph icon=icondata::LuX />
                                    </button>
                                </span>
                            }
                        })
                        .collect_view()
                }}
                <UploadChips workspace=workspace />
            </div>
        </Show>
    }
}

/// The chips of the files still going up for the shown draft: each says how
/// much of it is sent, with a bar along its foot, and its × cancels it.
#[component]
fn UploadChips(workspace: Workspace) -> impl IntoView {
    let shown = move || {
        let session_id = workspace
            .selected
            .get()
            .filter(|_| !workspace.new_session.get());
        workspace.uploads.with(|uploads| {
            uploads
                .iter()
                .filter(|upload| Some(upload.session_id) == session_id)
                .map(|upload| upload.id)
                .collect::<Vec<_>>()
        })
    };
    view! {
        <For each=shown key=|id| *id let:id>
            {
                let upload = Memo::new(move |_| {
                    workspace
                        .uploads
                        .with(|uploads| uploads.iter().find(|upload| upload.id == id).cloned())
                });
                let percent = move || upload.with(|upload| upload.as_ref().map_or(0, PendingUpload::percent));
                let label = upload.get_untracked().map_or_else(String::new, |upload| {
                    format!(
                        "{} · {}",
                        upload.name,
                        cookie_agent_protocol::human_bytes(upload.byte_length)
                    )
                });
                view! {
                    <span
                        class="attachment-chip relative flex items-center gap-1.5 overflow-hidden rounded-full bg-sunken pl-3 font-mono text-xs"
                        data-attach-state="uploading"
                    >
                        <Glyph icon=icondata::LuLoaderCircle class="animate-spin opacity-70" />
                        <span class="min-w-0 truncate">{label}</span>
                        <span class="shrink-0 text-muted" data-upload-progress>
                            {move || format!("uploading {}%", percent())}
                        </span>
                        <button
                            type="button"
                            class="inline-flex min-h-11 min-w-11 items-center justify-center rounded-full hover:bg-press active:bg-press"
                            aria-label="Cancel upload"
                            title="Cancel upload"
                            on:click=move |_| workspace.cancel_upload(id)
                        >
                            <Glyph icon=icondata::LuX />
                        </button>
                        <span
                            class="pointer-events-none absolute bottom-0 left-0 h-0.5 bg-accent transition-[width] duration-200"
                            style=move || format!("width: {}%", percent())
                        ></span>
                    </span>
                }
            }
        </For>
    }
}

/// The attach and camera buttons and their hidden file inputs, once a model
/// is selected: any file, and the camera for a model that takes images.
#[component]
pub fn AttachButtons(workspace: Workspace) -> impl IntoView {
    let media = Memo::new(move |_| {
        workspace
            .accepted_media()
            .map(|accepted| accepted.media)
            .unwrap_or_default()
    });
    let accept = move || accept_attribute(&media.get());
    let camera_accept = move || camera_accept_attribute(&media.get());
    let on_change = move |event: ev::Event| {
        let Some(input) = event.target().and_then(|target| {
            wasm_bindgen::JsCast::dyn_into::<web_sys::HtmlInputElement>(target).ok()
        }) else {
            return;
        };
        let files = files_of(input.files());
        input.set_value("");
        workspace.attach_files(files);
    };
    view! {
        // The inputs stay mounted whatever the buttons show: a phone's file
        // picker sends the page to the background, and what it picked comes
        // back to the input that opened it, as the page reconnects.
        <input
            type="file"
            id=FILE_INPUT
            class="hidden"
            multiple
            accept=accept
            on:change=on_change
        />
        <input
            type="file"
            id=CAMERA_INPUT
            class="hidden"
            accept=camera_accept
            capture="environment"
            on:change=on_change
        />
        <Show when=move || workspace.accepted_media().is_some()>
            <button
                type="button"
                id="attach"
                class=ATTACH_BUTTON
                aria-label="Attach a file"
                title="Attach a file"
                disabled=move || !workspace.writable()
                on:click=move |_| pick_files(false)
            >
                <Glyph icon=icondata::LuPaperclip class="text-base" />
            </button>
            <Show when=move || accepts_images(&media.get())>
                <button
                    type="button"
                    class=format!("{ATTACH_BUTTON} md:hidden")
                    aria-label="Take a photo"
                    title="Take a photo"
                    disabled=move || !workspace.writable()
                    on:click=move |_| pick_files(true)
                >
                    <Glyph icon=icondata::LuCamera class="text-base" />
                </button>
            </Show>
        </Show>
    }
}

/// Compacting the context: an optional focus, **Compact**, and, while it
/// compacts, the way to cancel it (as the composer's Stop does).
pub fn compact_sheet(workspace: Workspace) -> impl IntoView {
    let focus = RwSignal::new(String::new());
    let started = RwSignal::new(false);
    let compacting = move || workspace.compacting_now();
    view! {
        <p class=NOTE>
            "Replaces the history so far with a summary, so the session has room to go on. A focus says what the summary must keep."
        </p>
        <label class="flex flex-col gap-1 text-sm">
            <span class="font-bold">"Focus " <span class="font-normal text-muted">"(optional)"</span></span>
            <textarea
                id="compact-focus"
                rows="2"
                class=FIELD
                placeholder="e.g. keep the API decisions"
                prop:value=move || focus.get()
                on:input=move |event| focus.set(event_target_value(&event))
            ></textarea>
        </label>
        <div class="flex flex-wrap items-center gap-2">
            <button
                type="button"
                id="compact-run"
                class=PRIMARY
                disabled=move || compacting() || !workspace.writable()
                on:click=move |_| {
                    started.set(true);
                    workspace.compact(focus.get_untracked());
                }
            >
                <Glyph icon=icondata::LuMinimize2 />
                "Compact"
            </button>
            <Show when=compacting>
                <span class="inline-flex min-h-11 items-center gap-2 text-sm" role="status">
                    <Glyph icon=icondata::LuLoaderCircle class="animate-spin text-accent" />
                    "Compacting…"
                </span>
                <button
                    type="button"
                    id="compact-cancel"
                    class=BUTTON
                    on:click=move |_| workspace.cancel_compaction()
                >
                    "Cancel compaction"
                </button>
            </Show>
        </div>
        <Show when=move || started.get() && !compacting()>
            <p id="compact-outcome" class="text-sm" role="status">{move || workspace.status.get()}</p>
        </Show>
    }
}

/// The selected session's deferred tools prompt, when it has one.
fn deferred_prompt(workspace: Workspace) -> Option<String> {
    let session_id = workspace.selected.get()?;
    workspace.with_store(|store| {
        store
            .sessions
            .get(&session_id)
            .and_then(cookie_agent_client_state::rows::deferred_tools_prompt)
    })
}

/// The selected session's deferred tools prompt, as the model reads it.
pub fn deferred_prompt_sheet(workspace: Workspace) -> impl IntoView {
    built_on(
        move || deferred_prompt(workspace),
        move || {
            match deferred_prompt(workspace) {
                Some(prompt) => view! {
                    <pre
                        class="max-h-[70vh] overflow-auto whitespace-pre-wrap break-words rounded-md bg-surface-2 p-2 font-mono text-xs"
                        data-deferred-prompt
                    >
                        {prompt}
                    </pre>
                }
                .into_any(),
                None => view! { <p class=NOTE>"Nothing is deferred in this session."</p> }.into_any(),
            }
        },
    )
}

pub fn goal_sheet(workspace: Workspace) -> impl IntoView {
    built_on(
        move || (workspace.goal(), workspace.writable()),
        move || {
            let goal = workspace.goal();
            let current = match &goal {
                Some(goal) => {
                    let items = goal
                        .items
                        .iter()
                        .map(|item| {
                            view! {
                                <li class="flex items-start gap-2">
                                    <Glyph
                                        icon=if item.finished { icondata::LuSquareCheck } else { icondata::LuSquare }
                                        class="mt-0.5"
                                    />
                                    <span class="sr-only">{if item.finished { "finished: " } else { "open: " }}</span>
                                    <span>{item.description.clone()}</span>
                                </li>
                            }
                        })
                        .collect_view();
                    view! {
                        <p class="flex items-center gap-2 text-sm font-bold">
                            <Glyph icon=icondata::LuTarget class="text-accent" />
                            {format!("Goal ({})", status_name(goal.status))}
                        </p>
                        <p id="goal-objective" class="text-sm whitespace-pre-wrap">{goal.objective.clone()}</p>
                        <ul class="flex list-none flex-col gap-1 text-xs">{items}</ul>
                    }
                        .into_any()
                }
                None => empty_state(icondata::LuTarget, "No goal is set.").into_any(),
            };
            let controls = goal.map(|goal| {
                goal_actions(goal.status, !workspace.writable())
                    .iter()
                    .map(|action| {
                        let action = *action;
                        view! {
                            <button
                                type="button"
                                class=BUTTON
                                data-goal-action=action_label(action).to_lowercase()
                                on:click=move |_| workspace.goal_command(GoalCommand::Lifecycle(action))
                            >
                                {action_label(action)}
                            </button>
                        }
                    })
                    .collect_view()
            });
            view! {
                {current}
                <div class="flex flex-wrap gap-2">{controls}</div>
                <Show when=move || workspace.viewing_root() && workspace.writable()>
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
        },
    )
}

pub fn background_sheet(workspace: Workspace) -> impl IntoView {
    // The elapsed times tick while the sheet is open.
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
    // A row is built once for its call: only its time ticks, so neither
    // the clock nor the store, which changes with every event of a working
    // session, starts it over under the pointer about to press its Stop.
    let none = Memo::new(move |_| workspace.background_calls().is_empty());
    view! {
        <Show
            when=move || !none.get()
            fallback=|| empty_state(icondata::LuHourglass, "No calls are running in the background.")
        >
            <For
                each=move || workspace.background_calls()
                key=|call| (call.job.clone(), call.display.clone(), call.agent_task)
                children=move |call| untrack(|| background_row(workspace, call, now))
            />
        </Show>
    }
}

fn background_row(
    workspace: Workspace,
    call: cookie_agent_protocol::BackgroundCall,
    now: RwSignal<jiff::Timestamp>,
) -> impl IntoView {
    let job = call.job.clone();
    let detached_at = call.detached_at;
    let elapsed =
        move || u64::try_from(now.get().duration_since(detached_at).as_secs()).unwrap_or(0);
    view! {
        <div class="background-call flex items-center gap-2 border-b border-line py-2">
            <div class="min-w-0 flex-1">
                <p class="truncate font-mono text-sm">{format!("{} · {}", call.job, call.tool)}</p>
                <p class=format!("truncate {NOTE}")>
                    {call.display.clone().unwrap_or_default()}
                    {move || format!(" · {}", format_clock_elapsed(elapsed()))}
                </p>
            </div>
            // An ACP agent's own command: the agent runs it, and only the
            // agent can stop it. The user can forget one the agent lost.
            {if call.agent_task {
                let forget = job.clone();
                view! {
                    <span class=NOTE data-agent-task=call.job.clone()>"run by the agent"</span>
                    <button
                        type="button"
                        class=BUTTON
                        data-forget=call.job.clone()
                        title="Stop listing it, for a command the agent will not report the end of. It is not stopped."
                        on:click=move |_| workspace.forget_background(forget.clone())
                    >
                        <Glyph icon=icondata::LuEyeOff />
                        "Forget"
                    </button>
                }
                .into_any()
            } else {
                view! {
                    <button
                        type="button"
                        class=BUTTON
                        data-stop=call.job.clone()
                        on:click=move |_| workspace.stop_background(job.clone())
                    >
                        <Glyph icon=icondata::LuCircleStop />
                        "Stop"
                    </button>
                }
                .into_any()
            }}
        </div>
    }
}

pub fn skills_sheet(workspace: Workspace) -> impl IntoView {
    workspace.poll_session_tools();
    let list = move || match workspace.skills.get() {
        None => loading("Reading skills…").into_any(),
        Some(Err(error)) => view! { <p class=super::ERROR>{error}</p> }.into_any(),
        Some(Ok(skills)) => {
            let query = workspace.skill_query.get();
            let shown = crate::skills::matching_skills(&skills, &query)
                .into_iter()
                .cloned()
                .collect::<Vec<_>>();
            if shown.is_empty() {
                return empty_state(icondata::LuWandSparkles, "No matching skill.").into_any();
            }
            shown
                .into_iter()
                .map(|skill| {
                    let picked = skill.clone();
                    let name = skill.name.clone();
                    let current = move || {
                        workspace
                            .skill_pick
                            .with(|pick| pick.as_ref().is_some_and(|pick| pick.name == name))
                    };
                    // The switch sits over the row's corner, beside rather
                    // than inside its button.
                    view! {
                        <div class="relative">
                        <button
                            type="button"
                            class=ROW
                            class:bg-sel=current.clone()
                            data-skill=skill.name.clone()
                            on:click=move |_| workspace.skill_pick.set(Some(picked.clone()))
                        >
                            <span class="pr-20 text-sm font-semibold">{skill.name.clone()}</span>
                            {(skill.source == cookie_agent_protocol::SkillSource::Official)
                                .then(|| {
                                    view! {
                                        <span class="ml-2 text-xs" data-official-skill="">
                                            {cookie_agent_client_state::onboarding::skill_origin(&skill)}
                                        </span>
                                    }
                                })}
                            <span class=NOTE>{skill.description.clone()}</span>
                        </button>
                        <span class="absolute right-2 top-1.5">
                            {super::tool_groups::skill_switch(workspace, skill.name.clone())}
                        </span>
                        </div>
                    }
                })
                .collect_view()
                .into_any()
        }
    };
    view! {
        <input
            type="search"
            id="skill-search"
            class=FIELD
            placeholder="Search skills"
            prop:value=move || workspace.skill_query.get()
            on:input=move |event| workspace.skill_query.set(event_target_value(&event))
        />
        {list}
        {move || {
            workspace
                .skill_pick
                .get()
                .map(|skill| {
                    let hint = skill.argument_hint.clone().unwrap_or_else(|| "arguments".into());
                    view! {
                        <div class="mt-3 flex flex-col gap-2 border-t border-line pt-3">
                            <p class="text-sm font-semibold">{skill.name.clone()}</p>
                            <input
                                type="text"
                                id="skill-args"
                                class=FIELD
                                placeholder=hint
                                prop:value=move || workspace.skill_args.get()
                                on:input=move |event| workspace.skill_args.set(event_target_value(&event))
                                on:keydown=move |event: ev::KeyboardEvent| {
                                    if event.key() == "Enter" {
                                        event.prevent_default();
                                        workspace.run_skill();
                                    }
                                }
                            />
                            <button type="button" id="skill-run" class=PRIMARY on:click=move |_| workspace.run_skill()>
                                <Glyph icon=icondata::LuPlay />
                                "Run the skill"
                            </button>
                        </div>
                    }
                })
        }}
    }
}

/// Why the runtime field is off for an action that takes no runtime.
const NO_RUNTIME: &str = "message runs in the daemon itself, on no runtime, so its rules name none";

/// The new-rule form's fields, which an edited rule fills.
#[derive(Clone, Copy)]
struct RuleForm {
    action: RwSignal<String>,
    runtime: RwSignal<String>,
    pattern: RwSignal<String>,
    effect: RwSignal<PermissionEffect>,
    /// The session rule being edited, which the form's rule replaces.
    editing: RwSignal<Option<RuleRef>>,
}

impl RuleForm {
    fn new() -> Self {
        Self {
            action: RwSignal::new(String::new()),
            runtime: RwSignal::new(String::new()),
            pattern: RwSignal::new(String::new()),
            effect: RwSignal::new(PermissionEffect::Ask),
            editing: RwSignal::new(None),
        }
    }

    fn edit(self, row: &PermissionRow) {
        self.action.set(row.action.to_string());
        self.runtime.set(
            row.runtime
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_default(),
        );
        self.pattern.set(row.resource.clone());
        self.effect.set(row.effect);
        self.editing.set(RuleRef::of(row));
    }

    fn reset(self) {
        self.action.set(String::new());
        self.runtime.set(String::new());
        self.pattern.set(String::new());
        self.effect.set(PermissionEffect::Ask);
        self.editing.set(None);
    }

    /// Why the typed key is refused; none while the action is empty.
    fn key_error(self) -> Option<String> {
        let action = self.action.get();
        if action.trim().is_empty() {
            return None;
        }
        parse_rule_key(&action, &self.runtime.get()).err()
    }

    fn submit(self, workspace: Workspace) {
        let (action, runtime) =
            match parse_rule_key(&self.action.get_untracked(), &self.runtime.get_untracked()) {
                Ok(key) => key,
                Err(error) => {
                    workspace.status.set(error);
                    return;
                }
            };
        let pattern = self.pattern.get_untracked();
        if pattern.trim().is_empty() {
            workspace.status.set("a rule needs a pattern".into());
            return;
        }
        let replacing = self.editing.get_untracked();
        let effect = self.effect.get_untracked();
        self.reset();
        workspace.set_permission(action, runtime, &pattern, effect, replacing);
    }
}

/// A rule's key as the table shows it: the action, then `@runtime` when the
/// rule names one.
fn rule_key_view(row: &PermissionRow) -> impl IntoView + use<> {
    let runtime = row.runtime.as_ref().map(|runtime| {
        view! { <span class="text-muted" data-rule-runtime>{format!("@{runtime}")}</span> }
    });
    view! {
        <span class="font-bold">{row.action.to_string()}</span>
        {runtime}
    }
}

fn permission_row(
    workspace: Workspace,
    form: RuleForm,
    editable: bool,
    row: PermissionRow,
) -> impl IntoView {
    let name = format!("{} {}", row.key(), row.resource);
    let reviewer = row.source == PermissionRuleSource::ApprovalAgent;
    let effects = if reviewer {
        view! {
            <span class="rounded-full bg-sel px-2 py-0.5 text-xs font-semibold">{effect_label(row.effect)}</span>
        }.into_any()
    } else {
        let segments = EFFECTS.iter().map(|effect| {
            let effect = *effect;
            let action = row.action.clone();
            let runtime = row.runtime.clone();
            let resource = row.resource.clone();
            let active = effect == row.effect;
            view! {
                <button
                    type="button"
                    class="min-h-11 min-w-11 px-2 text-xs hover:bg-hover active:bg-press disabled:cursor-not-allowed disabled:opacity-50"
                    class:font-bold=active
                    class:bg-sel=active
                    aria-pressed=active.to_string()
                    data-effect=effect_label(effect)
                    disabled=!editable
                    on:click=move |_| {
                        if !active {
                            workspace.set_permission(action.clone(), runtime.clone(), &resource, effect, None);
                        }
                    }
                >{effect_label(effect)}</button>
            }
        }).collect_view();
        view! {
            <span class="inline-flex shrink-0 overflow-hidden rounded-md border border-line-2" role="group" aria-label="Effect">
                {segments}
            </span>
        }.into_any()
    };
    let edit = (editable && row.source == PermissionRuleSource::SessionOverlay).then(|| {
        let edited = row.clone();
        view! {
            <button type="button" class=ICON_BUTTON aria-label="Edit the override" title="Edit the override"
                data-edit=name.clone() on:click=move |_| form.edit(&edited)>
                <Glyph icon=icondata::LuPencil />
            </button>
        }
    });
    let remove = (editable && row.source.is_session_rule()).then(|| RuleRef::of(&row)).flatten().map(|rule| {
        let remove_label = if reviewer { "Revoke the approval agent’s rule" } else { "Remove the override" };
        view! {
            <button type="button" class=ICON_BUTTON aria-label=remove_label title=remove_label
                data-remove=name.clone() on:click=move |_| workspace.clear_permission(rule.clone())>
                <Glyph icon=icondata::LuTrash2 />
            </button>
        }
    });
    // Rows wrap rather than scroll, keeping the reason and controls legible.
    view! {
        <div class="permission-row flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1 border-b border-line py-2" data-rule=name>
            <div class="min-w-0 flex-1 basis-32 wrap-anywhere">
                <p class="font-mono text-xs">
                    {rule_key_view(&row)}
                    " "
                    {row.resource.clone()}
                </p>
                {row.reviewer.map(|reviewer| view! {
                    <p class=format!("mt-1 {NOTE}") data-reviewer-approval=reviewer.approval_id.to_string()>
                        {reviewer.reason}
                    </p>
                })}
            </div>
            <span class="flex min-w-0 flex-wrap items-center gap-2">
                {effects}
                <span class=format!("inline-flex items-center gap-1 rounded-full px-2 py-0.5 {}", if reviewer { "bg-accent-soft text-xs text-accent" } else { NOTE })>
                    {reviewer.then(|| view! { <Glyph icon=icondata::LuBot /> })}
                    {source_label(row.source)}
                </span>
                {edit}
                {remove}
            </span>
        </div>
    }
}

pub fn permissions_sheet(workspace: Workspace) -> impl IntoView {
    let form = RuleForm::new();
    let suggestions = RwSignal::new(false);
    let has_suggestions =
        move || workspace.supports_permission_suggestions.get() && !workspace.permissions_draft();
    let show_suggestions = move || has_suggestions() && suggestions.get();
    let table = move || match workspace.permissions.get() {
        None => loading("Reading permissions…").into_any(),
        Some(Err(error)) => view! { <p class=super::ERROR>{error}</p> }.into_any(),
        Some(Ok(permissions)) => {
            let editable = workspace.configurable();
            let (session, inherited): (Vec<_>, Vec<_>) = permission_rows(&permissions)
                .into_iter()
                .partition(|row| row.source.is_session_rule());
            let session = if session.is_empty() {
                view! { <p class=format!("{NOTE} py-1")>"No session rules."</p> }.into_any()
            } else {
                session
                    .into_iter()
                    .map(|row| permission_row(workspace, form, editable, row))
                    .collect_view()
                    .into_any()
            };
            view! {
                <div class="flex min-w-0 flex-col">
                    <h3 class="text-sm font-bold">"Session rules"</h3>
                    {session}
                    <h3 class="mt-4 text-sm font-bold">"Agent preset & defaults"</h3>
                    {inherited.into_iter().map(|row| permission_row(workspace, form, editable, row)).collect_view()}
                </div>
            }.into_any()
        }
    };
    let actions = move || {
        workspace.permissions.with(|permissions| {
            permission_actions(
                permissions
                    .as_ref()
                    .and_then(|permissions| permissions.as_ref().ok())
                    .map(Vec::as_slice),
            )
        })
    };
    let runtimes = move || {
        workspace
            .runtimes
            .with(|listing| listing.as_ref().map(rule_runtimes).unwrap_or_default())
    };
    let takes = move || takes_runtime(&form.action.get());
    view! {
        <Show when=move || workspace.is_guest()>
            <p class=NOTE data-owner-only>"Only the owner can change this."</p>
        </Show>
        <Show when=move || workspace.permissions_draft()>
            <p class=NOTE>"Rules for the new session, previewed against its agent; the first message creates the session with them."</p>
        </Show>
        <Show when=has_suggestions>
            <nav class="flex gap-1 border-b border-line" aria-label="Permission views">
                <button type="button" class="min-h-11 rounded-t-lg px-3 text-sm font-semibold hover:bg-hover aria-pressed:bg-sel lg:min-h-9"
                    aria-pressed=move || (!suggestions.get()).to_string() on:click=move |_| suggestions.set(false)>"Rules"</button>
                <button type="button" class="min-h-11 rounded-t-lg px-3 text-sm font-semibold hover:bg-hover aria-pressed:bg-sel lg:min-h-9"
                    aria-pressed=move || suggestions.get().to_string() on:click=move |_| suggestions.set(true)>"Suggestions"</button>
            </nav>
        </Show>
        <Show when=show_suggestions>
            {move || super::permission_suggestions::sheet(workspace)}
        </Show>
        <div hidden=show_suggestions>
        {table}
        <Show when=move || workspace.configurable()>
            <div id="permission-form" class="mt-3 flex flex-col gap-2 border-t border-line pt-3">
                <p class="text-sm font-bold">
                    {move || if form.editing.get().is_some() { "Edit the rule" } else { "New rule" }}
                </p>
                <div class="flex min-w-0 items-center gap-2">
                    <input
                        type="text"
                        id="permission-action"
                        class=format!("{FIELD} w-full min-w-0 flex-1")
                        list="permission-action-options"
                        placeholder="action, such as bash"
                        aria-label="Action"
                        autocomplete="off"
                        autocapitalize="off"
                        spellcheck="false"
                        aria-invalid=move || form.key_error().is_some().to_string()
                        prop:value=move || form.action.get()
                        on:input=move |event| {
                            let action = event_target_value(&event);
                            if !takes_runtime(&action) {
                                form.runtime.set(String::new());
                            }
                            form.action.set(action);
                        }
                    />
                    <span class="shrink-0 font-mono text-sm" aria-hidden="true">"@"</span>
                    <input
                        type="text"
                        id="permission-runtime"
                        class=format!("{FIELD} w-full min-w-0 flex-1 disabled:cursor-not-allowed disabled:opacity-50")
                        list="permission-runtime-options"
                        placeholder=move || if takes() { "any runtime" } else { "no runtime" }
                        aria-label="Runtime (empty for every runtime)"
                        title=move || if takes() { "The runtime the rule is limited to; empty for every runtime" } else { NO_RUNTIME }
                        autocomplete="off"
                        autocapitalize="off"
                        spellcheck="false"
                        disabled=move || !takes()
                        prop:value=move || form.runtime.get()
                        on:input=move |event| form.runtime.set(event_target_value(&event))
                    />
                </div>
                <datalist id="permission-action-options">
                    {move || actions().into_iter().map(|action| view! { <option value=action.to_string()></option> }).collect_view()}
                </datalist>
                <datalist id="permission-runtime-options">
                    {move || runtimes().into_iter().map(|runtime| view! { <option value=runtime.to_string()></option> }).collect_view()}
                </datalist>
                {move || form.key_error().map(|error| view! { <p class=NOTE data-key-error>{error}</p> })}
                <input
                    type="text"
                    id="permission-pattern"
                    class=FIELD
                    placeholder="pattern, such as git *"
                    aria-label="Pattern"
                    prop:value=move || form.pattern.get()
                    on:input=move |event| form.pattern.set(event_target_value(&event))
                    on:keydown=move |event: ev::KeyboardEvent| {
                        if event.key() == "Enter" {
                            event.prevent_default();
                            form.submit(workspace);
                        }
                    }
                />
                <div class="inline-flex self-start overflow-hidden rounded-md border border-line-2" role="group" aria-label="Effect">
                    {EFFECTS
                        .iter()
                        .map(|effect| {
                            let effect = *effect;
                            view! {
                                <button
                                    type="button"
                                    class="min-h-11 min-w-11 px-3 text-sm hover:bg-hover active:bg-press"
                                    class:font-bold=move || form.effect.get() == effect
                                    class:bg-sel=move || form.effect.get() == effect
                                    aria-pressed=move || (form.effect.get() == effect).to_string()
                                    data-new-effect=effect_label(effect)
                                    on:click=move |_| form.effect.set(effect)
                                >
                                    {effect_label(effect)}
                                </button>
                            }
                        })
                        .collect_view()}
                </div>
                <div class="flex flex-wrap gap-2">
                    <button
                        type="button"
                        id="permission-add"
                        class=PRIMARY
                        disabled=move || form.key_error().is_some()
                        on:click=move |_| form.submit(workspace)
                    >
                        {move || if form.editing.get().is_some() {
                            view! { <Glyph icon=icondata::LuCheck />"Save the rule" }.into_any()
                        } else {
                            view! { <Glyph icon=icondata::LuPlus />"Add the rule" }.into_any()
                        }}
                    </button>
                    <Show when=move || form.editing.get().is_some()>
                        <button type="button" id="permission-cancel" class=BUTTON on:click=move |_| form.reset()>
                            "Cancel"
                        </button>
                    </Show>
                </div>
            </div>
        </Show>
        <Show when=move || !workspace.permissions_draft()>
            <p class=format!("mt-3 flex items-start gap-2 rounded-lg border border-line bg-sunken p-3 {NOTE}")>
                <Glyph icon=icondata::LuInfo />
                <span>"Rules added by the approval agent stay in this session until you revoke them. They don’t override explicit denials."</span>
            </p>
        </Show>
        </div>
    }
}

pub fn message_sheet(workspace: Workspace) -> impl IntoView {
    move || {
        let Some(menu) = workspace.user_menu.get() else {
            // A long press on an agent's text: its text, to copy.
            return match workspace.text_menu.get() {
                Some(text) => view! {
                    <textarea id="message-text" readonly rows="4" class=FIELD>{text}</textarea>
                    <button type="button" id="text-copy" class=ROW on:click=move |_| workspace.copy_menu_text()>
                        <span class="flex items-center gap-2 text-sm font-bold">
                            <Glyph icon=icondata::LuCopy />
                            "Copy"
                        </span>
                        <span class=format!("pl-6 {NOTE}")>"copy the text as the model wrote it"</span>
                    </button>
                }
                .into_any(),
                None => ().into_any(),
            };
        };
        let writable = workspace.writable();
        let guest = workspace.is_guest();
        let point = menu.point.clone();
        // Opened from an icon, the confirmation is all there is: Cancel
        // closes it, and the message it acts on is right there.
        let direct = menu.anchor.is_some();
        let actions = if menu.confirming == Some(Confirm::Fork) {
            let (question, note) = match &point {
                CutPoint::UserMessage { .. } => (
                    "Edit this message in a new session?",
                    "A new session starts with the conversation up to before this message, and its text goes into that session's composer so you can edit and resend. This session stays as it is.",
                ),
                CutPoint::Text { .. } => (
                    "Fork a new session from this message?",
                    "A new session starts with the conversation up to this message, where its turn ends as interrupted, and opens. This session stays as it is.",
                ),
                _ => (
                    "Fork a new session from this reply?",
                    "A new session starts with the conversation up to the end of this reply, and opens. This session stays as it is.",
                ),
            };
            view! {
                <p class="text-sm font-bold">{question}</p>
                <p class=NOTE>{note}</p>
                <div class="flex flex-wrap gap-2">
                    <button type="button" id="fork-confirm" class=PRIMARY on:click=move |_| workspace.fork()>
                        <Glyph icon=icondata::LuGitBranch />
                        "Fork"
                    </button>
                    <button type="button" class=BUTTON on:click=move |_| workspace.confirm(None)>
                        {if direct { "Cancel" } else { "Back" }}
                    </button>
                </div>
            }
                .into_any()
        } else if menu.confirming == Some(Confirm::Revert) {
            let (question, note) = match &point {
                CutPoint::UserMessage { .. } => (
                    "Revert to before this message?",
                    "This message and everything after it will be removed from the conversation. Its text goes back into the composer so you can edit and resend. To keep both versions, fork instead.",
                ),
                CutPoint::ReplyEnd { .. } => (
                    "Revert to the end of this reply?",
                    "Everything after this reply will be removed from the conversation. To keep both versions, fork instead.",
                ),
                CutPoint::Text { .. } => (
                    "Revert to this message?",
                    "Everything after this message will be removed from the conversation, and its turn ends here as interrupted. To keep both versions, fork instead.",
                ),
                CutPoint::Compaction { .. } => (
                    "Revert to before this compaction?",
                    "The compaction and everything after it will be removed from the conversation, and the model reads the conversation it summarized again.",
                ),
            };
            view! {
                <p class="text-sm font-bold">{question}</p>
                <p class=NOTE>{note}</p>
                <div class="flex flex-wrap gap-2">
                    <button type="button" id="revert-confirm" class=PRIMARY on:click=move |_| workspace.revert()>
                        <Glyph icon=icondata::LuRotateCcw />
                        "Revert"
                    </button>
                    <button type="button" class=BUTTON on:click=move |_| workspace.confirm(None)>
                        {if direct { "Cancel" } else { "Back" }}
                    </button>
                </div>
            }
                .into_any()
        } else {
            let user = matches!(point, CutPoint::UserMessage { .. });
            let revertible = point.revertible();
            let forkable = point.forkable();
            let text_point = matches!(point, CutPoint::Text { .. });
            let (revert_note, fork_note) = if user {
                (
                    "remove this message and every later turn; edit and resend it",
                    "edit in a fork: a new session up to before this message, its text in the composer",
                )
            } else if text_point {
                (
                    "remove everything after this message; its turn ends here",
                    "a new session with the conversation up to this message",
                )
            } else {
                (
                    "remove every turn after this reply",
                    "a new session with the conversation up to the end of this reply",
                )
            };
            view! {
                <Show when=move || user>
                    <button type="button" id="message-copy" class=ROW on:click=move |_| workspace.copy_message()>
                        <span class="flex items-center gap-2 text-sm font-bold">
                            <Glyph icon=icondata::LuCopy />
                            "Copy"
                        </span>
                        <span class=format!("pl-6 {NOTE}")>"copy the message text"</span>
                    </button>
                </Show>
                <Show when=move || text_point>
                    <button type="button" id="text-copy" class=ROW on:click=move |_| workspace.copy_menu_text()>
                        <span class="flex items-center gap-2 text-sm font-bold">
                            <Glyph icon=icondata::LuCopy />
                            "Copy"
                        </span>
                        <span class=format!("pl-6 {NOTE}")>"copy the text as the model wrote it"</span>
                    </button>
                </Show>
                <Show when=move || writable>
                    <Show when=move || revertible>
                        <button type="button" id="message-revert" class=ROW on:click=move |_| workspace.confirm(Some(Confirm::Revert))>
                            <span class="flex items-center gap-2 text-sm font-bold">
                                <Glyph icon=icondata::LuRotateCcw />
                                "Revert"
                            </span>
                            <span class=format!("pl-6 {NOTE}")>{revert_note}</span>
                        </button>
                    </Show>
                    <Show when=move || forkable && !guest>
                        <button type="button" id="message-fork" class=ROW on:click=move |_| workspace.confirm(Some(Confirm::Fork))>
                            <span class="flex items-center gap-2 text-sm font-bold">
                                <Glyph icon=icondata::LuGitBranch />
                                "Fork"
                            </span>
                            <span class=format!("pl-6 {NOTE}")>{fork_note}</span>
                        </button>
                    </Show>
                </Show>
            }
                .into_any()
        };
        // A text's menu shows the text, as a message's does.
        let text = point
            .text()
            .map(str::to_owned)
            .or_else(|| workspace.text_menu.get())
            .filter(|_| !direct);
        let info = menu.info.clone().filter(|_| !direct);
        view! {
            {info.map(|info| view! { <p class=format!("tabular-nums {NOTE}") data-menu-info>{info}</p> })}
            {text.map(|text| view! {
                <textarea id="message-text" readonly rows="4" class=FIELD>{text}</textarea>
            })}
            {actions}
        }
        .into_any()
    }
}

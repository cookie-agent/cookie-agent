//! The queue box (`docs/site/specs/restart-recovery.md` section 5): the top
//! section of the composer's card, listing everything that waits for the
//! viewed session's model, and the sheet that shows a waiting message
//! whole.

use std::time::Duration;

use cookie_agent_client_state::queue_box::{QueueRow, VISIBLE_QUEUE_ROWS};
use leptos::prelude::*;

use super::NOTE;
use crate::{
    icons::Glyph,
    queue_box::{Controls, controls, delay, key, mark, shown, steered},
    workspace::{QueueItemBody, Workspace},
};

/// A row's buttons: 28 px to see, shown with the pointer over the row (and
/// always on a touch screen).
const ROW_BUTTON: &str = "hit-area inline-flex h-7 shrink-0 items-center gap-1 rounded-md px-2 text-xs text-muted opacity-0 transition-opacity hover:bg-hover hover:text-fg focus-visible:opacity-100 group-hover/waiting:opacity-100 [@media(hover:none)]:opacity-100";

/// Everything that waits for the viewed session's model (`#queue`), in the
/// order the model gets it, each kind the same way: the user's messages
/// go back into the composer by their Edit, another input opens whole, and
/// the restart notice can be dismissed. Past three rows the last becomes
/// `+N more`, which shows them all.
#[component]
pub fn QueueBox(workspace: Workspace) -> impl IntoView {
    let rows = Memo::new(move |_| workspace.queue());
    let expanded = RwSignal::new(false);
    // Another session's queue starts folded.
    Effect::new(move |_| {
        workspace.selected.track();
        expanded.set(false);
    });
    let counts = Memo::new(move |_| shown(rows.with(Vec::len), expanded.get()));
    // More rows than the strip shows folded: an expanded strip can fold
    // them again.
    let folds = Memo::new(move |_| rows.with(Vec::len) > VISIBLE_QUEUE_ROWS);
    let visible = Memo::new(move |_| {
        let (count, _) = counts.get();
        rows.with(|rows| rows.iter().take(count).cloned().collect::<Vec<_>>())
    });
    // A delayed run's "in 2 minutes" moves on while a row shows it.
    let now = RwSignal::new(jiff::Timestamp::now());
    let delayed = Memo::new(move |_| {
        rows.with(|rows| rows.iter().any(|row| row.item.delayed_until.is_some()))
    });
    Effect::new(move |previous: Option<Option<IntervalHandle>>| {
        if let Some(Some(ticker)) = previous {
            ticker.clear();
        }
        delayed.get().then(|| {
            now.set(jiff::Timestamp::now());
            set_interval_with_handle(
                move || now.set(jiff::Timestamp::now()),
                Duration::from_secs(1),
            )
            .ok()
        })?
    });
    view! {
        <Show when=move || !rows.with(Vec::is_empty)>
            <div id="queue" aria-label="Waiting for the agent" data-expanded=move || expanded.get().to_string()>
                <div
                    class="flex flex-col gap-0.5 overflow-y-auto px-2 pt-2 pb-1.5"
                    class=("max-h-36", move || !expanded.get())
                    class=("max-h-[40vh]", move || expanded.get())
                >
                    <For
                        each=move || visible.get()
                        key=key
                        children=move |row| queue_row(workspace, row, now)
                    />
                    {move || {
                        let (_, more) = counts.get();
                        (more > 0)
                            .then(|| {
                                view! {
                                    <button
                                        type="button"
                                        class="flex min-h-8 items-center gap-2 rounded-lg pr-1 pl-2 text-left text-[0.8125rem] text-muted transition-colors hover:bg-hover hover:text-fg"
                                        data-queue-more=more
                                        aria-expanded="false"
                                        on:click=move |_| expanded.set(true)
                                    >
                                        <Glyph icon=icondata::LuChevronDown class="shrink-0" />
                                        {format!("+{more} more")}
                                    </button>
                                }
                            })
                    }}
                    <Show when=move || expanded.get() && folds.get()>
                        <button
                            type="button"
                            class="flex min-h-8 items-center gap-2 rounded-lg pr-1 pl-2 text-left text-[0.8125rem] text-muted transition-colors hover:bg-hover hover:text-fg"
                            data-queue-less
                            aria-expanded="true"
                            on:click=move |_| expanded.set(false)
                        >
                            <Glyph icon=icondata::LuChevronUp class="shrink-0" />
                            "Show fewer"
                        </button>
                    </Show>
                </div>
                <div class="mx-3.5 h-px bg-line" aria-hidden="true"></div>
            </div>
        </Show>
    }
}

/// One waiting input: its mark, its kind, its text, and what it offers.
fn queue_row(workspace: Workspace, row: QueueRow, now: RwSignal<jiff::Timestamp>) -> impl IntoView {
    let Controls {
        take_back,
        open,
        dismiss,
        send_now,
    } = controls(&row);
    let (icon, tag) = mark(&row);
    let (icon_class, tag_class) = if steered(&row) {
        (
            "shrink-0 text-accent",
            "text-accent bg-accent-soft shadow-[inset_0_0_0_1px_color-mix(in_srgb,var(--color-accent)_35%,transparent)]",
        )
    } else {
        (
            "shrink-0 text-muted",
            "text-muted bg-sunken shadow-[inset_0_0_0_1px_var(--color-line-2)]",
        )
    };
    let text = row.text.clone();
    let kind = row.item.kind;
    let text_view = match open {
        Some(message) => {
            let title = text.clone();
            view! {
                <button
                    type="button"
                    class="min-w-0 flex-1 truncate rounded-sm text-left hover:text-fg"
                    title=format!("{text}\nOpen it whole")
                    data-queue-open=message.to_string()
                    on:click=move |_| workspace.open_queue_item(message, kind, title.clone())
                >
                    {text.clone()}
                </button>
            }
            .into_any()
        }
        None => {
            view! { <span class="min-w-0 flex-1 truncate" title=text.clone()>{text.clone()}</span> }
                .into_any()
        }
    };
    let delay_view = {
        let row = row.clone();
        move || {
            let now = now.get();
            delay(&row, now).map(|until| {
                let at = row
                    .item
                    .delayed_until
                    .map(|at| format!("The run that takes it starts at {at}"))
                    .unwrap_or_default();
                view! {
                    <span class="inline-flex shrink-0 items-center gap-1 text-[0.6875rem] text-muted tabular-nums" title=at data-queue-delay>
                        <Glyph icon=icondata::LuTimer />
                        {until}
                    </span>
                }
            })
        }
    };
    let own = row.own;
    let edit = take_back.map(|seq| {
        view! {
            <button
                type="button"
                class=ROW_BUTTON
                title=if own {
                    "Take back into the composer"
                } else {
                    "Take back into your composer (another client sent it)"
                }
                data-recall=seq
                on:click=move |_| workspace.recall(seq)
            >
                <Glyph icon=icondata::LuUndo2 />
                "Edit"
            </button>
        }
    });
    let view_button = open.map(|message| {
        let title = row.text.clone();
        view! {
            <button
                type="button"
                class=ROW_BUTTON
                title="Open it whole"
                tabindex="-1"
                on:click=move |_| workspace.open_queue_item(message, kind, title.clone())
            >
                <Glyph icon=icondata::LuMaximize2 />
                "View"
            </button>
        }
    });
    // A queued message of the user's can go in now, as a steer
    // (UX review #8), which the user did by hand: take it back, send it.
    let send_now_button = send_now.map(|seq| {
        view! {
            <button
                type="button"
                class="hit-area inline-flex h-7 shrink-0 items-center rounded-md px-2 text-xs font-medium text-accent transition-colors hover:bg-accent-soft"
                title="Send it now: it goes in at the agent's next step, interrupting what it does"
                data-send-now=seq
                on:click=move |_| workspace.send_now(seq)
            >
                "Send now"
            </button>
        }
    });
    // What a message of the user's waits behind, when it is not the run.
    let behind = (row.item.kind == cookie_agent_protocol::QueueItemKind::User).then_some(move || {
        workspace.selected_compacting().then(|| {
            view! { <span class="shrink-0 text-xs text-muted" data-queue-behind>"behind compaction"</span> }
        })
    });
    let dismiss_button = dismiss.map(|message| {
        view! {
            <button
                type="button"
                class="hit-area inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-muted transition-colors hover:bg-hover hover:text-fg"
                title="Dismiss: the next run goes without it"
                aria-label="Dismiss"
                data-queue-dismiss=message.to_string()
                on:click=move |_| workspace.dismiss_queue_item(message)
            >
                <Glyph icon=icondata::LuX />
            </button>
        }
    });
    view! {
        <div
            class="group/waiting rise-in flex min-h-8 items-center gap-2 rounded-lg pr-1 pl-2 text-[0.8125rem] text-fg-2 transition-colors hover:bg-hover"
            data-waiting=if steered(&row) { "steer" } else { "queued" }
            data-queue-kind=format!("{kind:?}")
        >
            <Glyph icon=icon class=icon_class />
            <span class=format!("shrink-0 rounded-full px-1.5 text-[0.6875rem] leading-[1.125rem] font-semibold {tag_class}")>{tag}</span>
            {text_view}
            {behind}
            {delay_view}
            {edit}
            {view_button}
            {send_now_button}
            {dismiss_button}
        </div>
    }
}

/// The waiting message the queue box opened, whole: its title, then its
/// text as markdown, once read.
pub fn queue_item_sheet(workspace: Workspace) -> impl IntoView {
    move || {
        workspace.queue_item.with(|open| {
            let Some(open) = open else {
                return ().into_any();
            };
            let (icon, tag) = crate::queue_box::mark_of(open.kind, cookie_agent_protocol::InputDelivery::Queue);
            let body = match &open.body {
                QueueItemBody::Loading => view! { <p class=NOTE>"Reading…"</p> }.into_any(),
                QueueItemBody::Read(text) => view! {
                    <div
                        class="markdown max-h-[70vh] overflow-auto rounded-md bg-surface-2 p-3 text-sm"
                        data-queue-body
                        inner_html=crate::render::markdown::markdown_html(text)
                    ></div>
                }
                .into_any(),
                QueueItemBody::Gone => view! {
                    <p class=NOTE data-queue-gone>"It no longer waits: a run took it, or it was dismissed."</p>
                }
                .into_any(),
                QueueItemBody::Failed(error) => view! { <p class="text-xs text-bad">{error.clone()}</p> }.into_any(),
            };
            let dismiss = workspace
                .queue()
                .iter()
                .find(|row| row.item.message == Some(open.message))
                .and_then(|row| controls(row).dismiss);
            view! {
                <p class="flex items-center gap-2 text-sm font-semibold" data-queue-item-title>
                    <Glyph icon=icon class="shrink-0 text-muted" />
                    <span class="shrink-0 rounded-full bg-sunken px-1.5 text-[0.6875rem] leading-[1.125rem] font-semibold text-muted shadow-[inset_0_0_0_1px_var(--color-line-2)]">{tag}</span>
                    <span class="min-w-0 break-words">{open.title.clone()}</span>
                </p>
                {body}
                {dismiss.map(|message| view! {
                    <div class="flex justify-end">
                        <button
                            type="button"
                            class="inline-flex min-h-9 items-center gap-1.5 rounded-lg px-3 text-sm text-fg hover:bg-hover active:bg-press bg-raised shadow-[0_0_0_1px_var(--color-line-2)]"
                            data-queue-sheet-dismiss
                            on:click=move |_| workspace.dismiss_queue_item(message)
                        >
                            <Glyph icon=icondata::LuX />
                            "Dismiss"
                        </button>
                    </div>
                })}
            }
            .into_any()
        })
    }
}

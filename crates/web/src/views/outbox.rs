//! Pending message bubbles (`docs/site/specs/send-feedback.md`): what the
//! user sent shows at once at the end of the transcript, dimmed, with a
//! line saying where it is, until the session's record replaces it.

use cookie_agent_client_state::outbox::{Outgoing, Phase, stage_label};
use leptos::prelude::*;

use crate::workspace::Workspace;

/// The viewed session's messages on their way, after its last row.
#[component]
pub fn PendingMessages(workspace: Workspace) -> impl IntoView {
    // The state lines count seconds, and the outbox's time limit runs,
    // while a message waits.
    let now = RwSignal::new(jiff::Timestamp::now());
    let ticker = set_interval_with_handle(
        move || {
            let waiting = workspace.with_store_untracked_outbox(|outbox| !outbox.is_empty());
            if waiting {
                workspace.expire_outbox();
                now.set(jiff::Timestamp::now());
            }
        },
        std::time::Duration::from_secs(1),
    )
    .ok();
    on_cleanup(move || {
        if let Some(ticker) = ticker {
            ticker.clear();
        }
    });
    view! {
        <For
            each=move || workspace.outgoing()
            key=|entry| (entry.key.clone(), format!("{:?}", entry.state))
            children=move |entry| view! { <PendingMessage workspace=workspace entry=entry now=now /> }
        />
    }
}

#[component]
fn PendingMessage(
    workspace: Workspace,
    entry: Outgoing,
    now: RwSignal<jiff::Timestamp>,
) -> impl IntoView {
    let key = entry.key.clone();
    let failed = matches!(entry.phase(jiff::Timestamp::now()), Phase::Failed { .. });
    let offline = matches!(entry.phase(jiff::Timestamp::now()), Phase::Offline);
    let stage_entry = entry.clone();
    // The latest stage the daemon named for it, read again as it changes.
    let phase = move || {
        let key = stage_entry.key.clone();
        let current = workspace
            .with_store_outbox(|outbox| outbox.get(&key).cloned())
            .unwrap_or_else(|| stage_entry.clone());
        current.phase(now.get())
    };
    let line = move || match phase() {
        Phase::Creating { elapsed } => format!("Creating the session… · {}", seconds(elapsed)),
        Phase::Sending { .. } => "Sending…".to_owned(),
        Phase::Waiting { elapsed } | Phase::Slow { elapsed } => {
            format!("Waiting for the daemon · {}", seconds(elapsed))
        }
        Phase::Preparing { stage, elapsed } => {
            format!(
                "{}… · {}",
                capitalized(&stage_label(&stage)),
                seconds(elapsed)
            )
        }
        Phase::Offline => "Will send when reconnected".to_owned(),
        Phase::Failed { reason } => format!("Not sent: {reason}"),
    };
    let retry_key = key.clone();
    let edit_key = key.clone();
    let discard_key = key.clone();
    let bubble = if failed {
        "min-w-0 max-w-full whitespace-pre-wrap break-words rounded-2xl rounded-tr-sm border border-bad/30 bg-bad-soft px-3 py-2"
    } else {
        "min-w-0 max-w-full whitespace-pre-wrap break-words rounded-2xl rounded-tr-sm bg-sunken px-3 py-2 opacity-60"
    };
    let line_class = if failed {
        "flex flex-wrap items-center justify-end gap-x-1.5 text-xs text-bad"
    } else {
        "flex flex-wrap items-center justify-end gap-x-1.5 text-xs text-muted tabular-nums"
    };
    view! {
        <div
            class="flex flex-col items-end gap-1"
            data-outgoing=key.as_str().to_owned()
            data-outgoing-state=if failed { "failed" } else if offline { "offline" } else { "sending" }
        >
            <div class="ml-auto flex w-fit max-w-[80%] flex-col items-end">
                <div class=bubble data-bubble>{entry.text()}</div>
            </div>
            <div class=line_class role="status">
                <span>{line}</span>
                <Show when=move || failed>
                    <span class="text-faint" aria-hidden="true">"·"</span>
                    <button
                        type="button"
                        class="rounded px-0.5 font-medium text-accent hover:underline"
                        data-outgoing-retry
                        on:click={
                            let key = retry_key.clone();
                            move |_| workspace.retry_outgoing(key.clone())
                        }
                    >
                        "Retry"
                    </button>
                </Show>
                <Show when=move || failed || offline>
                    <span class="text-faint" aria-hidden="true">"·"</span>
                    <button
                        type="button"
                        class="rounded px-0.5 font-medium text-accent hover:underline"
                        data-outgoing-edit
                        on:click={
                            let key = edit_key.clone();
                            move |_| workspace.edit_outgoing(key.clone())
                        }
                    >
                        "Edit"
                    </button>
                    <span class="text-faint" aria-hidden="true">"·"</span>
                    <button
                        type="button"
                        class="rounded px-0.5 font-medium text-accent hover:underline"
                        data-outgoing-discard
                        on:click={
                            let key = discard_key.clone();
                            move |_| workspace.discard_outgoing(key.clone())
                        }
                    >
                        "Discard"
                    </button>
                </Show>
            </div>
        </div>
    }
}

fn seconds(elapsed: std::time::Duration) -> String {
    format!("{} s", elapsed.as_secs())
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

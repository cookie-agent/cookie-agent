//! The composer's `/` popover (UX review #25): a `/` typed into an empty
//! composer lists the session's commands, the ⋮ menu's, and the model
//! picker, filtered by the word typed after it. Up and Down pick one,
//! Enter or Tab runs it, Escape closes the list, and Ctrl+Enter sends the
//! text as a message after all.

use leptos::{ev, prelude::*};

use crate::{
    commands::{Slash, SlashEntry, offered, offered_to_guest, slash_entries, slash_query},
    icons::Glyph,
    workspace::Workspace,
};

/// The popover's state: which row is picked, and the text it was closed
/// at, which keeps it closed until the text changes.
#[derive(Clone, Copy)]
pub struct SlashState {
    picked: RwSignal<usize>,
    dismissed: RwSignal<Option<String>>,
    entries: Memo<Vec<SlashEntry>>,
}

impl SlashState {
    pub fn new(workspace: Workspace) -> Self {
        let dismissed = RwSignal::new(None::<String>);
        let entries = Memo::new(move |_| {
            workspace.composer.with(|text| {
                let Some(query) = slash_query(text) else {
                    return Vec::new();
                };
                if dismissed.with(|dismissed| dismissed.as_deref() == Some(text.as_str())) {
                    return Vec::new();
                }
                let keeps = workspace.keeps();
                let guest = workspace.is_guest();
                slash_entries(query, |entry| {
                    offered(entry.command, keeps)
                        && (!guest || offered_to_guest(entry.command))
                        && !workspace.agent_replaces(entry.id)
                })
            })
        });
        let picked = RwSignal::new(0);
        // Another word picks its first match again.
        Effect::new(move |_| {
            entries.track();
            picked.set(0);
        });
        Self {
            picked,
            dismissed,
            entries,
        }
    }

    fn open(self) -> bool {
        self.entries.with(|entries| !entries.is_empty())
    }

    /// Handles `event` while the list shows; `true` when it took the key.
    pub fn key(self, workspace: Workspace, event: &ev::KeyboardEvent) -> bool {
        if !self.entries.with_untracked(|entries| !entries.is_empty()) {
            return false;
        }
        let count = self.entries.with_untracked(Vec::len);
        let plain = !event.alt_key() && !event.ctrl_key() && !event.meta_key();
        match event.key().as_str() {
            "ArrowDown" if plain => self.picked.update(|picked| *picked = (*picked + 1) % count),
            "ArrowUp" if plain => self
                .picked
                .update(|picked| *picked = (*picked + count - 1) % count),
            "Enter" if event.ctrl_key() || event.meta_key() => {
                // The text as it is, as a message.
                workspace.submit(cookie_agent_protocol::InputDelivery::Steer);
            }
            "Enter" | "Tab" if plain && !event.shift_key() => {
                let picked = self.picked.get_untracked();
                if let Some(entry) = self
                    .entries
                    .with_untracked(|entries| entries.get(picked).copied())
                {
                    run(workspace, entry);
                }
            }
            "Escape" => self.dismissed.set(Some(workspace.composer.get_untracked())),
            _ => return false,
        }
        true
    }
}

/// Runs `entry`, clearing the `/` word from the composer.
fn run(workspace: Workspace, entry: SlashEntry) {
    workspace.composer.set(String::new());
    match entry.slash {
        Slash::Command(command) => workspace.run_command(command),
        // The model chip's own menu: on a phone, the one sheet for all
        // three chips.
        Slash::Model => workspace
            .panel
            .set(Some(if workspace.narrow.get_untracked() {
                crate::workspace::Panel::Composer
            } else {
                crate::workspace::Panel::Models
            })),
    }
}

/// The list above the composer while the text is a `/` word.
#[component]
pub fn SlashPopover(workspace: Workspace, state: SlashState) -> impl IntoView {
    let row = move |(index, entry): (usize, SlashEntry)| {
        view! {
            <li role="option" aria-selected=move || (state.picked.get() == index).to_string()>
                <button
                    type="button"
                    tabindex="-1"
                    class="flex min-h-9 w-full min-w-0 items-center gap-2.5 rounded-lg px-2.5 text-left text-[0.8125rem] text-muted transition-colors hover:bg-hover"
                    class=("bg-accent-soft", move || state.picked.get() == index)
                    data-slash=entry.name
                    // Picked by the pointer, run by its click; the composer
                    // keeps the focus.
                    on:mousedown=|event| event.prevent_default()
                    on:mouseenter=move |_| state.picked.set(index)
                    on:click=move |_| run(workspace, entry)
                >
                    <Glyph icon=entry.icon class="w-4 shrink-0 justify-center" />
                    <span class="shrink-0 font-mono text-fg">{format!("/{}", entry.name)}</span>
                    <span class="min-w-0 truncate">{entry.label}</span>
                </button>
            </li>
        }
    };
    let kbd = "rounded border border-line-2 bg-surface px-1 font-mono text-[0.6875rem] text-fg-2";
    view! {
        <Show when=move || state.open()>
            <div
                class="absolute bottom-full left-0 z-30 mb-2 flex max-h-72 w-[min(22rem,100%)] flex-col rounded-xl bg-raised p-1.5 shadow-[0_0_0_1px_var(--color-line-2),0_14px_40px_-12px_rgb(0_0_0/0.25)]"
                id="slash-commands"
            >
                <ul class="flex min-h-0 flex-col overflow-y-auto" role="listbox" aria-label="Commands">
                    {move || state.entries.get().into_iter().enumerate().map(row).collect_view()}
                </ul>
                <p class="mt-1 border-t border-line px-2.5 pt-1.5 pb-0.5 text-xs text-muted">
                    <kbd class=kbd>"Enter"</kbd>" runs it · "<kbd class=kbd>"Ctrl Enter"</kbd>" sends the text as is"
                </p>
            </div>
        </Show>
    }
}

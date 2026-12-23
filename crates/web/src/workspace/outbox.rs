//! The page's side of the outbox (`docs/site/specs/send-feedback.md`):
//! a sent message shows at once as a pending bubble, goes out under a key
//! it keeps for every retry, and is kept in the tab's storage so a reload
//! sends it again instead of losing it.

use cookie_agent_client_state::outbox::{Outbox, Outgoing, OutgoingState};
use cookie_agent_protocol::ClientRunId;
use leptos::{prelude::*, task::spawn_local};

use super::{ComposerSlot, Workspace};

/// The tab's storage key of the outbox.
const OUTBOX_KEY: &str = "cookie.outbox";

impl Workspace {
    /// Sends the outbox's message `key`: now, or, with no connection, once
    /// the page reconnects.
    pub(crate) fn deliver(self, key: ClientRunId) {
        let Some(client) = self.client() else {
            self.update_store(|store| store.outbox.offline(&key));
            self.persist_outbox();
            return;
        };
        let Some(params) = self.update_store(|store| store.outbox.resend(&key)) else {
            return;
        };
        self.persist_outbox();
        let session = params.session;
        spawn_local(async move {
            let result = cookie_agent_client_state::send::submit_input(Some(&client), params).await;
            self.note_sent(
                session,
                cookie_agent_client_state::ownership::owned_after_send(&result),
            );
            let handled = self.update_store(|store| {
                cookie_agent_client_state::send::record(
                    &mut store.outbox,
                    &key,
                    result,
                    crate::errors::describe,
                )
            });
            if let Some(reason) = handled {
                self.status.set(reason);
            }
            self.persist_outbox();
        });
    }

    /// Sends a message that was not sent again, under its own key.
    pub fn retry_outgoing(self, key: ClientRunId) {
        self.deliver(key);
    }

    /// Takes a message out of the outbox into its session's draft.
    pub fn edit_outgoing(self, key: ClientRunId) {
        let Some(entry) = self.update_store(|store| store.outbox.remove(&key)) else {
            return;
        };
        self.persist_outbox();
        if let Some(session) = entry.session {
            self.return_to_draft(
                ComposerSlot::Session(session),
                entry.input.text,
                entry.input.files,
            );
        }
    }

    /// Drops a message from the outbox.
    pub fn discard_outgoing(self, key: ClientRunId) {
        self.update_store(|store| store.outbox.remove(&key));
        self.persist_outbox();
    }

    /// Marks what nothing was heard of in time as not sent. Called every
    /// second while the outbox shows.
    pub(crate) fn expire_outbox(self) {
        let now = jiff::Timestamp::now();
        if self.with_store_untracked(|store| store.outbox.due(now))
            && self.update_store(|store| store.outbox.expire(now))
        {
            self.persist_outbox();
        }
    }

    /// Restore once, before a cached session can send while still offline.
    pub(super) fn restore_outbox(self) {
        if let Some(kept) = crate::browser::load_tab(OUTBOX_KEY)
            .and_then(|kept| serde_json::from_str::<Vec<Outgoing>>(&kept).ok())
        {
            self.update_store(|store| store.outbox.restore(kept));
        }
    }

    /// Sends again the messages whose answer a lost connection took with
    /// it, or that waited for one.
    pub(super) fn resend_outbox(self) {
        let keys = self.with_store_untracked(|store| store.outbox.to_resend());
        for key in keys {
            self.deliver(key);
        }
    }

    /// Keeps the outbox in the tab's storage, so a reload sends it again.
    pub(crate) fn persist_outbox(self) {
        let entries = self.with_store_untracked(|store| store.outbox.entries().to_vec());
        if entries.is_empty() {
            crate::browser::forget_tab(OUTBOX_KEY);
        } else if let Ok(kept) = serde_json::to_string(&entries) {
            crate::browser::store_tab(OUTBOX_KEY, &kept);
        }
    }

    /// The messages on their way to the viewed session, oldest first.
    pub fn outgoing(self) -> Vec<Outgoing> {
        let Some(session) = self.selected.get() else {
            return Vec::new();
        };
        self.with_store(|store| store.outbox.for_session(session).cloned().collect())
    }

    /// How many of `session`'s messages wait on the user.
    pub fn unsent(self, session: cookie_agent_protocol::SessionId) -> usize {
        self.with_store(|store| store.outbox.unsent(session))
    }

    /// Whether a message starting a run in the viewed session is on its
    /// way, which shows the turn as working before the run exists.
    pub fn starting(self) -> bool {
        self.selected
            .get()
            .is_some_and(|session| self.with_store(|store| store.outbox.starting(session)))
    }

    fn with_store_untracked<T>(
        self,
        read: impl FnOnce(&cookie_agent_client_state::StateStore) -> T,
    ) -> T {
        self.store.with_value(read)
    }

    /// Whether a message sent on the connection waits for its answer.
    pub(crate) fn sending(self) -> bool {
        self.with_store_untracked_outbox(|outbox| {
            outbox
                .entries()
                .iter()
                .any(|entry| entry.state == OutgoingState::Sending)
        })
    }

    /// Reads the outbox; tracks the store when called reactively.
    pub(crate) fn with_store_outbox<T>(self, read: impl FnOnce(&Outbox) -> T) -> T {
        self.with_store(|store| read(&store.outbox))
    }

    /// Reads the outbox without tracking the store.
    pub(crate) fn with_store_untracked_outbox<T>(self, read: impl FnOnce(&Outbox) -> T) -> T {
        self.with_store_untracked(|store| read(&store.outbox))
    }
}

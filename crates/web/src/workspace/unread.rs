//! Marking root sessions read or unread (`docs/site/specs/unread-sessions.md`):
//! the daemon keeps the state and announces each change, which the session
//! list shows; the page never clears it on its own.

use cookie_agent_client_state::rows::is_unread_finished;
use cookie_agent_protocol::SessionId;
use leptos::{prelude::*, task::spawn_local};

use super::Workspace;

impl Workspace {
    pub(super) fn clear_unread_hold(self) {
        self.held_unread.set(None);
        self.opening_tree.update_value(|open| {
            if let Some(open) = open {
                // The tree is still needed if Chat resumes; the hold is not.
                open.capture_unread = false;
            }
        });
    }

    /// Capture the condition at open, never when a later list change
    /// makes a session already on screen unread or finished. Returns true
    /// when the session is new to this view and we must read its metadata.
    pub(super) fn hold_opened_unread(self, session_id: SessionId) -> bool {
        // Opening the same transcript again is not leaving it.
        if self.showing(crate::layout::View::Chat, None)
            && self.selected.get_untracked() == Some(session_id)
        {
            return false;
        }
        self.opening_tree.set_value(None);
        let eligible = self
            .sessions
            .with_untracked(|sessions| {
                sessions
                    .iter()
                    .find(|session| session.session_id == session_id)
                    .map(is_unread_finished)
            })
            .or_else(|| {
                self.tree.with_untracked(|tree| {
                    let snapshot = tree
                        .as_ref()
                        .and_then(|tree| crate::tree::find(tree, session_id));
                    self.live_metas.with_untracked(|metas| {
                        metas
                            .get(&session_id)
                            .filter(|live| {
                                snapshot
                                    .is_none_or(|meta| live.last_event_seq >= meta.last_event_seq)
                            })
                            .or(snapshot)
                            .map(is_unread_finished)
                    })
                })
            })
            .or_else(|| {
                self.row_trees.with_untracked(|trees| {
                    trees.values().find_map(|tree| {
                        crate::tree::find(tree, session_id).map(is_unread_finished)
                    })
                })
            });
        self.held_unread
            .set(eligible.unwrap_or(false).then_some(session_id));
        eligible.is_none()
    }

    /// Whether any root session is unread: the rail's Chat button says so.
    pub fn any_unread(self) -> bool {
        self.sessions
            .with(|sessions| sessions.iter().any(|session| session.unread))
    }

    /// Marks `sessions` unread or read; the status line says how many
    /// changed.
    pub fn set_unread(self, sessions: Vec<SessionId>, unread: bool) {
        let Some(client) = self.client() else {
            return;
        };
        spawn_local(async move {
            match client.set_session_unread(sessions, unread).await {
                Ok(result) => self
                    .status
                    .set(cookie_agent_client_state::unread::marked_message(
                        result.changed.len(),
                        unread,
                    )),
                Err(error) => self.status.set(crate::errors::describe(&error)),
            }
        });
    }
}

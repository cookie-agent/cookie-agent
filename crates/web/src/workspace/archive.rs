//! Archived sessions (`docs/site/specs/large-sessions.md` section 3): a
//! root's Archive action, the Archived page an archived session opens on,
//! and its Unarchive. An archived session is never subscribed or resumed:
//! the daemon refuses both, so the page asks `session.get` instead, and
//! shows its title, agent, archived time and final result.

use cookie_agent_protocol::{
    SessionArchive, SessionArchiveParams, SessionGetParams, SessionId, SessionMeta,
    SessionUnarchiveParams,
};
use cookie_agent_protocol_transport::ClientError;
use leptos::{prelude::*, task::spawn_local};

use super::Workspace;
use crate::tree::find;

/// The Archived page of the open session.
#[derive(Clone, Debug, PartialEq)]
pub struct ArchivedPage {
    pub session: SessionId,
    /// What the page knows of it before `session.get` answers: its row's.
    pub meta: Option<SessionMeta>,
    /// `session.get`'s answer: `None` while it is read.
    pub archive: Option<Result<Option<SessionArchive>, String>>,
    /// Unarchive is on its way.
    pub unarchiving: bool,
    /// Why Unarchive failed.
    pub error: Option<String>,
}

/// What the page knows of a session's archiving before it opens one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Known {
    Archived,
    Live,
    /// Neither the list nor any tree the page holds has it: ask first.
    Unknown,
}

/// What the page holds of `session_id`: the listed session, else the
/// viewed tree's, else a row tree's.
pub(super) fn known(
    listed: Option<&SessionMeta>,
    viewed: Option<&SessionMeta>,
    row: Option<&SessionMeta>,
) -> Known {
    match listed.or(viewed).or(row) {
        Some(meta) if meta.archived_at.is_some() => Known::Archived,
        Some(_) => Known::Live,
        None => Known::Unknown,
    }
}

/// What a refused Archive says: which session of the tree is still
/// active, and how, when the daemon names them.
fn archive_refusal(error: &ClientError, label: impl Fn(SessionId) -> Option<String>) -> String {
    let fallback = crate::errors::describe(error);
    if error.error_code() != Some("session_tree_active") {
        return fallback;
    }
    let ClientError::Rpc(rpc) = error else {
        return fallback;
    };
    let data = rpc.data.as_ref();
    let state = data
        .and_then(|data| data.get("state"))
        .and_then(serde_json::Value::as_str);
    let active = data
        .and_then(|data| data.get("active_session_id"))
        .and_then(serde_json::Value::as_str)
        .and_then(|id| id.parse::<SessionId>().ok());
    let root = data
        .and_then(|data| data.get("session_id"))
        .and_then(serde_json::Value::as_str)
        .and_then(|id| id.parse::<SessionId>().ok());
    match (state, active) {
        (Some(state), Some(active)) => {
            let who = if Some(active) == root {
                "The session".to_owned()
            } else {
                label(active).map_or_else(
                    || "A subagent".to_owned(),
                    |label| format!("Its subagent {label}"),
                )
            };
            format!(
                "{who} is {state}, so it cannot be archived yet. Wait for it to finish, or stop it, then archive the session."
            )
        }
        _ => fallback,
    }
}

impl Workspace {
    /// Whether the page knows `session_id` to be archived.
    pub(super) fn known_archived(self, session_id: SessionId) -> Known {
        let listed = self.sessions.with_untracked(|sessions| {
            sessions
                .iter()
                .find(|session| session.session_id == session_id)
                .cloned()
        });
        let viewed = self
            .live_metas
            .with_untracked(|metas| metas.get(&session_id).cloned())
            .or_else(|| {
                self.tree.with_untracked(|tree| {
                    tree.as_ref()
                        .and_then(|tree| find(tree, session_id).cloned())
                })
            });
        let row = self.row_trees.with_untracked(|trees| {
            trees
                .values()
                .find_map(|tree| find(tree, session_id).cloned())
        });
        known(listed.as_ref(), viewed.as_ref(), row.as_ref())
    }

    /// The metadata the page holds of `session_id`, for its Archived page
    /// until `session.get` answers.
    fn held_meta(self, session_id: SessionId) -> Option<SessionMeta> {
        self.sessions
            .with_untracked(|sessions| {
                sessions
                    .iter()
                    .find(|session| session.session_id == session_id)
                    .cloned()
            })
            .or_else(|| {
                self.tree.with_untracked(|tree| {
                    tree.as_ref()
                        .and_then(|tree| find(tree, session_id).cloned())
                })
            })
            .or_else(|| {
                self.row_trees.with_untracked(|trees| {
                    trees
                        .values()
                        .find_map(|tree| find(tree, session_id).cloned())
                })
            })
    }

    /// Whether the page shows `session_id`'s Archived page; tracks it.
    pub fn shows_archived(self, session_id: SessionId) -> bool {
        self.archived_page
            .with(|page| page.as_ref().is_some_and(|page| page.session == session_id))
    }

    /// Whether the open session shows its Archived page; tracks it.
    pub fn archived_open(self) -> bool {
        !self.new_session.get()
            && self
                .selected
                .get()
                .is_some_and(|session_id| self.shows_archived(session_id))
    }

    /// Opens `session_id`'s Archived page: selected, with nothing of it
    /// subscribed, and `session.get` read for what the page shows.
    pub(super) fn open_archived(self, session_id: SessionId, answer: Option<SessionArchiveAnswer>) {
        self.draft_publish
            .update_value(super::DraftPublish::release);
        self.new_session.set(false);
        self.selected.set(Some(session_id));
        self.follow_composer_slot();
        self.panel.set(None);
        self.sidebar_open.set(false);
        self.view.set(crate::layout::View::Chat);
        self.usage.set(None);
        self.user_menu.set(None);
        self.text_menu.set(None);
        let meta = answer
            .as_ref()
            .map(|answer| answer.0.clone())
            .or_else(|| self.held_meta(session_id));
        self.archived_page.set(Some(ArchivedPage {
            session: session_id,
            meta,
            archive: answer.map(|answer| Ok(answer.1)),
            unarchiving: false,
            error: None,
        }));
        self.let_go_archived(session_id);
        if self
            .archived_page
            .with_untracked(|page| page.as_ref().is_some_and(|page| page.archive.is_some()))
        {
            return;
        }
        self.read_archived_page(session_id);
    }

    /// Reads what `session_id`'s Archived page shows. One that is no longer
    /// archived (another client unarchived it) opens as usual.
    pub(super) fn read_archived_page(self, session_id: SessionId) {
        let Some(client) = self.client() else {
            return;
        };
        spawn_local(async move {
            let answer = client
                .get_session(SessionGetParams {
                    session: session_id,
                })
                .await;
            if !self.shows_archived(session_id) {
                return;
            }
            match answer {
                Ok(result) if result.archived.is_none() && result.session.archived_at.is_none() => {
                    self.archived_page.set(None);
                    self.open_live(session_id);
                }
                Ok(result) => self.archived_page.update(|page| {
                    if let Some(page) = page.as_mut().filter(|page| page.session == session_id) {
                        page.meta = Some(result.session);
                        page.archive = Some(Ok(result.archived));
                    }
                }),
                Err(error) => {
                    let message = crate::errors::describe(&error);
                    self.archived_page.update(|page| {
                        if let Some(page) = page.as_mut().filter(|page| page.session == session_id)
                        {
                            page.archive = Some(Err(message));
                        }
                    });
                }
            }
        });
    }

    /// Lets go of what the page held of `session_id` as a live session: its
    /// subscription, which the daemon no longer serves, and its events.
    pub(super) fn let_go_archived(self, session_id: SessionId) {
        let subscribed = self
            .subscriptions
            .try_update_value(|subscriptions| subscriptions.release(session_id))
            .unwrap_or(false);
        self.ownership_classifications
            .update_value(|classifications| {
                classifications.remove(&session_id);
            });
        if self
            .opening
            .with_untracked(|opening| opening.contains(&session_id))
        {
            self.opening.update(|opening| {
                opening.remove(&session_id);
            });
        }
        self.update_store(|store| store.forget_session(session_id));
        if subscribed && let Some(client) = self.client() {
            spawn_local(async move {
                let _ = client.unsubscribe_events(session_id).await;
            });
        }
    }

    /// Asks the daemon whether `session_id`, which the page knows nothing
    /// of, is archived; opens it the right way once it answers, unless
    /// another open came meanwhile. `live_first` opens it as live at once
    /// and moves it to its Archived page only if it is.
    pub(super) fn open_unknown(self, session_id: SessionId, live_first: bool) {
        let Some(client) = self.client() else {
            self.open_live(session_id);
            return;
        };
        self.archive_check
            .update_value(|check| *check = check.wrapping_add(1));
        let check = self.archive_check.get_value();
        if live_first {
            self.open_live(session_id);
        }
        spawn_local(async move {
            let answer = client
                .get_session(SessionGetParams {
                    session: session_id,
                })
                .await;
            if self.archive_check.try_get_value() != Some(check) {
                return;
            }
            match answer {
                Ok(result) if result.archived.is_some() || result.session.archived_at.is_some() => {
                    self.open_archived(session_id, Some((result.session, result.archived)));
                }
                _ if !live_first => self.open_live(session_id),
                _ => {}
            }
        });
    }

    /// Archives the root `session_id` with its whole tree; the daemon
    /// announces each session archived, which takes it out of the list. A
    /// refusal shows under its row, saying what is still active.
    pub fn archive_session(self, session_id: SessionId) {
        let Some(client) = self.client() else {
            return;
        };
        self.archive_error.set(None);
        spawn_local(async move {
            match client
                .archive_session(SessionArchiveParams {
                    session: session_id,
                })
                .await
            {
                Ok(result) => {
                    let subagents = result.archived.len().saturating_sub(1);
                    self.status.set(match subagents {
                        0 => "archived the session".to_owned(),
                        1 => "archived the session and its subagent".to_owned(),
                        count => format!("archived the session and its {count} subagents"),
                    });
                }
                Err(error) => {
                    let message = archive_refusal(&error, |active| {
                        self.held_meta(active)
                            .map(|meta| crate::tree::subagent_label(&meta))
                    });
                    self.archive_error.set(Some((session_id, message)));
                }
            }
        });
    }

    /// Unarchives the archive holding `session_id`, then opens it as
    /// usual; the archived list goes back to the other sessions, where it
    /// is now.
    pub fn unarchive_session(self, session_id: SessionId) {
        let Some(client) = self.client() else {
            return;
        };
        self.archived_page.update(|page| {
            if let Some(page) = page.as_mut().filter(|page| page.session == session_id) {
                page.unarchiving = true;
                page.error = None;
            }
        });
        spawn_local(async move {
            let answer = client
                .unarchive_session(SessionUnarchiveParams {
                    session: session_id,
                })
                .await;
            match answer {
                Ok(result) => {
                    let subagents = result.unarchived.len().saturating_sub(1);
                    self.status.set(match subagents {
                        0 => "unarchived the session".to_owned(),
                        1 => "unarchived the session and its subagent".to_owned(),
                        count => format!("unarchived the session and its {count} subagents"),
                    });
                    self.set_archived_filter(false);
                    // Open it, unless the page moved on meanwhile, or its
                    // announcement opened it already.
                    if self.shows_archived(session_id)
                        && self.selected.get_untracked() == Some(session_id)
                    {
                        self.archived_page.set(None);
                        self.open_live(session_id);
                    }
                }
                Err(error) => {
                    let message = crate::errors::describe(&error);
                    self.archived_page.update(|page| {
                        if let Some(page) = page.as_mut().filter(|page| page.session == session_id)
                        {
                            page.unarchiving = false;
                            page.error = Some(message);
                        }
                    });
                }
            }
        });
    }

    /// A `session.changed` upsert of `session`: the open session archived
    /// elsewhere turns into its Archived page, and one unarchived elsewhere
    /// opens as usual; any archived one the page follows is let go.
    pub(super) fn note_archiving(self, session: &SessionMeta) {
        let session_id = session.session_id;
        let open =
            self.selected.get_untracked() == Some(session_id) && !self.new_session.get_untracked();
        if session.archived_at.is_some() {
            if open && !self.shows_archived(session_id) {
                self.open_archived(session_id, None);
            } else if self
                .subscriptions
                .with_value(|subscriptions| subscriptions.contains(session_id))
            {
                self.let_go_archived(session_id);
            }
        } else if open
            && self.archived_page.with_untracked(|page| {
                page.as_ref()
                    .is_some_and(|page| page.session == session_id && !page.unarchiving)
            })
        {
            self.archived_page.set(None);
            self.open_live(session_id);
        }
    }
}

/// `session.get`'s answer for an archived session: its metadata and what
/// its page shows.
pub(super) type SessionArchiveAnswer = (SessionMeta, Option<SessionArchive>);

#[cfg(test)]
mod tests {
    use cookie_agent_protocol::{JsonRpcError, SessionId, SessionStatus};
    use cookie_agent_protocol_transport::ClientError;
    use serde_json::json;

    use super::{Known, archive_refusal, known};
    use crate::tree::tests::meta;

    #[test]
    fn the_list_then_the_trees_tell_whether_a_session_is_archived() {
        let live = meta("worker", SessionStatus::Completed);
        let mut archived = live.clone();
        archived.archived_at = Some(live.last_activity);
        assert_eq!(known(None, None, None), Known::Unknown);
        assert_eq!(known(Some(&live), None, None), Known::Live);
        assert_eq!(known(None, Some(&archived), None), Known::Archived);
        assert_eq!(known(None, None, Some(&archived)), Known::Archived);
        assert_eq!(
            known(Some(&live), Some(&archived), None),
            Known::Live,
            "the list's announcement is the newest"
        );
    }

    #[test]
    fn a_refused_archive_names_what_is_still_active() {
        let root = SessionId::new_v7();
        let child = SessionId::new_v7();
        let refusal = |active: SessionId| {
            ClientError::Rpc(JsonRpcError {
                code: -32000,
                message: "Something in this session is still active.".into(),
                data: Some(json!({
                    "code": "session_tree_active",
                    "session_id": root.to_string(),
                    "active_session_id": active.to_string(),
                    "state": "queued",
                })),
            })
        };
        let named = archive_refusal(&refusal(child), |id| {
            (id == child).then(|| "worker: tests".to_owned())
        });
        assert!(
            named.contains("worker: tests") && named.contains("queued"),
            "{named}"
        );
        let itself = archive_refusal(&refusal(root), |_| None);
        assert!(
            itself.contains("queued") && !itself.contains("subagent"),
            "{itself}"
        );
        let other = ClientError::Rpc(JsonRpcError {
            code: -32000,
            message: "No such session.".into(),
            data: Some(json!({"code": "session_not_found"})),
        });
        assert!(archive_refusal(&other, |_| None).contains("No such session"));
    }
}

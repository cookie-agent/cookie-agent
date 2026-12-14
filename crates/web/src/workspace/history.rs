//! History edits: copy, revert, and fork of a user message and of a
//! reply's end, from the icons under them or (on a touch screen) their
//! menu, and a compaction's revert; and `/compact` with its cancel.

use cookie_agent_client_state::{TranscriptItem, cut_points::CutPoint};
use cookie_agent_protocol::{
    ClientForkId, SafeDisplayText, SessionCompactCancelParams, SessionCompactParams,
    SessionForkParams, SessionId, SessionRevertParams,
};
use leptos::{prelude::*, task::spawn_local};

use super::{Panel, Workspace, client_run_id};

/// The point of history a menu was opened on. A user message's text is
/// captured on opening: a rebuild (a concurrent revert) can change the
/// transcript before the action runs.
#[derive(Clone, Debug, PartialEq)]
pub struct UserMenu {
    pub session_id: SessionId,
    pub point: CutPoint,
    /// The revert or fork waiting for its confirmation.
    pub confirming: Option<Confirm>,
    /// Where the icon the confirmation was opened from is: the sheet opens
    /// at it, as a popover, and backing out closes it. `None` for the
    /// menu, and for a phone.
    pub anchor: Option<MenuAnchor>,
    /// When the message was sent, and a reply's speed, context, and cost,
    /// which a touch screen's menu shows in place of the hover's.
    pub info: Option<String>,
}

/// What a menu asks to confirm before it runs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Confirm {
    Revert,
    Fork,
}

/// An icon's box, in the window's coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MenuAnchor {
    pub left: f64,
    pub right: f64,
    pub top: f64,
    pub bottom: f64,
}

impl MenuAnchor {
    /// The box of `element`.
    pub fn of(element: &web_sys::Element) -> Self {
        let frame = element.get_bounding_client_rect();
        Self {
            left: frame.left(),
            right: frame.right(),
            top: frame.top(),
            bottom: frame.bottom(),
        }
    }
}

/// What an icon under a message or reply does.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PointAction {
    Copy,
    Revert,
    Fork,
}

impl PointAction {
    /// The action an icon's `data-action` names after its `message-` or
    /// `reply-`.
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "copy" => Self::Copy,
            "revert" => Self::Revert,
            "fork" => Self::Fork,
            _ => return None,
        })
    }
}

impl Workspace {
    /// Opens the menu of the viewed session's user message `seq`.
    pub fn open_user_menu(self, seq: u64) {
        let Some(session_id) = self.selected.get_untracked() else {
            return;
        };
        let text = self.store.with_value(|store| {
            store
                .sessions
                .get(&session_id)
                .and_then(|state| state.user_message_text(seq))
        });
        let Some(text) = text else {
            self.status
                .set("message is no longer in the visible branch".into());
            return;
        };
        let info = self.store.with_value(|store| {
            let state = store.sessions.get(&session_id)?;
            let id = state.transcript.iter().find_map(|item| match item {
                TranscriptItem::User { id, seq: at, .. } if *at == seq => Some(*id),
                _ => None,
            })?;
            state
                .item_time(id)
                .map(|at| crate::render::transcript::sent_text(at, jiff::Timestamp::now()))
        });
        self.open_point_menu(session_id, CutPoint::UserMessage { seq, text }, None, None);
        self.set_menu_info(info);
    }

    /// Puts `info` on the menu just opened.
    fn set_menu_info(self, info: Option<String>) {
        self.user_menu.update(|menu| {
            if let Some(menu) = menu {
                menu.info = info;
            }
        });
    }

    /// The text `text` of the viewed session's assistant block `item_id`,
    /// as the model wrote it.
    fn assistant_text(self, item_id: u64, text: u64) -> Option<String> {
        let session_id = self.selected.get_untracked()?;
        self.store.with_value(|store| {
            store.sessions.get(&session_id).and_then(|state| {
                state.transcript.iter().find_map(|item| match item {
                    TranscriptItem::Assistant { id, children, .. } if *id == item_id => {
                        children.iter().find_map(|child| match child {
                            cookie_agent_client_state::AssistantChild::Text {
                                id,
                                markdown,
                                ..
                            } if *id == text => Some(markdown.as_str().to_owned()),
                            _ => None,
                        })
                    }
                    _ => None,
                })
            })
        })
    }

    /// The text of the viewed session's assistant block `item_id` whose
    /// part is `part` ([`crate::render::transcript::text_part_id`]), when
    /// it is not the block's reply: a text before the last of a block that
    /// ends a finished round, or any text of another block. `None` for a
    /// reply's text, an empty one, or a silent reply.
    pub fn other_text(self, item_id: u64, part: u64) -> Option<u64> {
        let session_id = self.selected.get_untracked()?;
        self.store.with_value(|store| {
            let state = store.sessions.get(&session_id)?;
            let children = state.transcript.iter().find_map(|item| match item {
                TranscriptItem::Assistant { id, children, .. } if *id == item_id => Some(children),
                _ => None,
            })?;
            let last = children.iter().rposition(|child| {
                matches!(
                    child,
                    cookie_agent_client_state::AssistantChild::Text { .. }
                )
            });
            children
                .iter()
                .enumerate()
                .find_map(|(index, child)| match child {
                    cookie_agent_client_state::AssistantChild::Text { id, markdown, .. }
                        if crate::render::transcript::text_part_id(*id) == part
                            && !(last == Some(index) && state.reply_point(item_id).is_some())
                            && !markdown.as_str().trim().is_empty()
                            && cookie_agent_client_state::transcript_mode::no_reply_note(
                                state,
                                item_id,
                                *id,
                                markdown.as_str(),
                            )
                            .is_none() =>
                    {
                        Some(*id)
                    }
                    _ => None,
                })
        })
    }

    /// Opens the menu that copies the text `text` of the viewed session's
    /// assistant block `item_id`, which a touch screen's long press on it
    /// opens.
    pub fn open_text_menu(self, item_id: u64, text: u64) {
        let Some(markdown) = self.assistant_text(item_id, text) else {
            self.status.set("the text is no longer shown".into());
            return;
        };
        // A text of a finished run is also a point to revert or fork at.
        match self.text_point(item_id, text) {
            Some((session_id, point)) => self.open_point_menu(session_id, point, None, None),
            None => {
                self.user_menu.set(None);
                self.panel.set(Some(Panel::Message));
            }
        }
        self.text_menu.set(Some(markdown));
    }

    /// The point of the text `text` of the viewed session's assistant block
    /// `item_id`, once its run finished.
    fn text_point(self, item_id: u64, text: u64) -> Option<(SessionId, CutPoint)> {
        let session_id = self.selected.get_untracked()?;
        let point = self.store.with_value(|store| {
            store
                .sessions
                .get(&session_id)
                .and_then(|state| state.text_point(item_id, text))
        })?;
        Some((session_id, point))
    }

    /// Runs a revert or fork icon under the text `text` of the viewed
    /// session's assistant block `item_id`, asking at the icon (`anchor`).
    pub fn text_action(self, item_id: u64, text: u64, action: PointAction, anchor: MenuAnchor) {
        let Some((session_id, point)) = self.text_point(item_id, text) else {
            self.status
                .set("message is no longer in the visible branch".into());
            return;
        };
        self.point_action(session_id, point, action, anchor);
    }

    /// Opens the menu that copies the message another agent sent the viewed
    /// session as its row `item_id`, which a touch screen's long press on it
    /// opens.
    pub fn open_agent_message_menu(self, item_id: u64) {
        let Some(session_id) = self.selected.get_untracked() else {
            return;
        };
        let text = self.store.with_value(|store| {
            let session = store.sessions.get(&session_id)?;
            session.transcript.iter().find_map(|item| match item {
                TranscriptItem::ProducerMessage { id, body, .. } if *id == item_id => {
                    Some(cookie_agent_client_state::rows::agent_message_body(body).to_owned())
                }
                TranscriptItem::AgentSessionMessage { id, message, .. } if *id == item_id => {
                    Some(message.text.clone())
                }
                // The task an agent delegated the session with.
                TranscriptItem::User { id, seq, .. } if *id == item_id => {
                    session.delegated_tasks.get(seq).map(|(_, text)| {
                        cookie_agent_client_state::rows::agent_message_body(text).to_owned()
                    })
                }
                _ => None,
            })
        });
        let Some(text) = text else {
            self.status.set("the message is no longer shown".into());
            return;
        };
        self.user_menu.set(None);
        self.text_menu.set(Some(text));
        self.panel.set(Some(Panel::Message));
    }

    /// Copies the text of the open text menu.
    pub fn copy_menu_text(self) {
        if let Some(text) = self.text_menu.get_untracked() {
            self.copy_text(text, "text copied");
        }
    }

    /// The point of the viewed session's user message `seq`, with its
    /// text.
    fn user_point(self, seq: u64) -> Option<(SessionId, CutPoint)> {
        let session_id = self.selected.get_untracked()?;
        let text = self.store.with_value(|store| {
            store
                .sessions
                .get(&session_id)
                .and_then(|state| state.user_message_text(seq))
        })?;
        Some((session_id, CutPoint::UserMessage { seq, text }))
    }

    /// Runs an icon under the viewed session's user message `seq`: copies
    /// it, asks at the icon (`anchor`) before reverting to before it, or
    /// edits it in a fork.
    pub fn message_action(self, seq: u64, action: PointAction, anchor: MenuAnchor) {
        let Some((session_id, point)) = self.user_point(seq) else {
            self.status
                .set("message is no longer in the visible branch".into());
            return;
        };
        self.point_action(session_id, point, action, anchor);
    }

    /// Runs an icon under the reply that ends with the viewed session's
    /// assistant block `item_id`: copies the reply, asks at the icon
    /// (`anchor`) before reverting to its end, or forks there.
    pub fn reply_action(self, item_id: u64, action: PointAction, anchor: MenuAnchor) {
        let Some(session_id) = self.selected.get_untracked() else {
            return;
        };
        if action == PointAction::Copy {
            let text = self.store.with_value(|store| {
                store
                    .sessions
                    .get(&session_id)
                    .and_then(|state| state.reply_text(item_id))
            });
            match text {
                Some(text) => self.copy_text(text, "reply copied"),
                None => self.status.set("the reply has no text to copy".into()),
            }
            return;
        }
        let point = self.store.with_value(|store| {
            store
                .sessions
                .get(&session_id)
                .and_then(|state| state.reply_point(item_id))
        });
        let Some(point) = point else {
            self.status
                .set("reply is no longer in the visible branch".into());
            return;
        };
        self.point_action(session_id, point, action, anchor);
    }

    /// Copies the text `text` of the viewed session's assistant block
    /// `item_id`, as the model wrote it.
    pub fn copy_assistant_text(self, item_id: u64, text: u64) {
        match self.assistant_text(item_id, text) {
            Some(markdown) => self.copy_text(markdown, "text copied"),
            None => self.status.set("the text is no longer shown".into()),
        }
    }

    fn point_action(
        self,
        session_id: SessionId,
        point: CutPoint,
        action: PointAction,
        anchor: MenuAnchor,
    ) {
        match action {
            PointAction::Copy => {
                if let Some(text) = point.text() {
                    self.copy_text(text.to_owned(), "message copied");
                }
            }
            PointAction::Revert if point.revertible() => {
                self.open_point_menu(session_id, point, Some(Confirm::Revert), Some(anchor));
            }
            PointAction::Revert => {}
            PointAction::Fork if point.forkable() => {
                self.open_point_menu(session_id, point, Some(Confirm::Fork), Some(anchor));
            }
            PointAction::Fork => {}
        }
    }

    /// The last block of the finished reply the viewed session's assistant
    /// block `item_id` is part of, whose menu a long press on its text
    /// opens. `None` while its run goes on.
    pub fn reply_end(self, item_id: u64) -> Option<u64> {
        let session_id = self.selected.get_untracked()?;
        self.store.with_value(|store| {
            store
                .sessions
                .get(&session_id)
                .and_then(|state| state.reply_end(item_id))
        })
    }

    /// Opens the menu of the reply that ends with the viewed session's
    /// assistant block `item_id`.
    pub fn open_reply_menu(self, item_id: u64) {
        let Some(session_id) = self.selected.get_untracked() else {
            return;
        };
        let point = self.store.with_value(|store| {
            store
                .sessions
                .get(&session_id)
                .and_then(|state| state.reply_point(item_id))
        });
        let Some(point) = point else {
            self.status
                .set("reply is no longer in the visible branch".into());
            return;
        };
        let info = self.store.with_value(|store| {
            let state = store.sessions.get(&session_id)?;
            let parts = [
                state
                    .item_time(item_id)
                    .map(|at| crate::render::transcript::sent_text(at, jiff::Timestamp::now())),
                cookie_agent_client_state::reply::assistant_footer(state, item_id),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
            (!parts.is_empty()).then(|| parts.join(" · "))
        });
        self.open_point_menu(session_id, point, None, None);
        self.set_menu_info(info);
    }

    /// Asks, at its button (`anchor`), before reverting the viewed session
    /// to before its compaction committed at `seq`.
    pub fn open_compaction_revert(self, seq: u64, anchor: MenuAnchor) {
        let Some(session_id) = self.selected.get_untracked() else {
            return;
        };
        let point = self.store.with_value(|store| {
            store
                .sessions
                .get(&session_id)
                .and_then(|state| state.compaction_point(seq))
        });
        let Some(point) = point else {
            self.status
                .set("compaction is no longer in the visible branch".into());
            return;
        };
        self.open_point_menu(session_id, point, Some(Confirm::Revert), Some(anchor));
    }

    fn open_point_menu(
        self,
        session_id: SessionId,
        point: CutPoint,
        confirming: Option<Confirm>,
        anchor: Option<MenuAnchor>,
    ) {
        self.user_menu.set(Some(UserMenu {
            session_id,
            point,
            confirming,
            anchor,
            info: None,
        }));
        self.text_menu.set(None);
        self.panel.set(Some(Panel::Message));
    }

    /// Asks before a revert, which removes every later turn, or a fork;
    /// `None` backs out of the question.
    pub fn confirm(self, confirming: Option<Confirm>) {
        // A confirmation opened from an icon or a compaction's button has
        // no menu behind it: backing out closes it.
        if confirming.is_none()
            && self.user_menu.with_untracked(|menu| {
                menu.as_ref().is_some_and(|menu| {
                    menu.anchor.is_some() || matches!(menu.point, CutPoint::Compaction { .. })
                })
            })
        {
            self.panel.set(None);
            self.user_menu.set(None);
            return;
        }
        self.user_menu.update(|menu| {
            if let Some(menu) = menu {
                menu.confirming = confirming;
            }
        });
    }

    /// Reverts the session to the menu's point
    /// ([`CutPoint::through_seq`]), naming the tip this view shows so the
    /// daemon refuses instead of deleting turns another client added. The
    /// `rewound` notification rebuilds the transcript; a reverted
    /// message's text comes back into the composer.
    pub fn revert(self) {
        let (Some(client), Some(menu)) = (self.client(), self.user_menu.get_untracked()) else {
            return;
        };
        self.panel.set(None);
        self.user_menu.set(None);
        let Some(expected_last_seq) = self.store.with_value(|store| {
            store
                .sessions
                .get(&menu.session_id)
                .map(|state| state.last_seq)
        }) else {
            self.status.set("session is not loaded".into());
            return;
        };
        let through_seq = menu.point.through_seq();
        let text = menu.point.text().map(str::to_owned);
        spawn_local(async move {
            match client
                .revert_session(SessionRevertParams {
                    session: menu.session_id,
                    through_seq,
                    expected_last_seq,
                })
                .await
            {
                Ok(result) => {
                    let text = text.map(|text| result.instructions_override.unwrap_or(text));
                    if self.selected.get_untracked() == Some(menu.session_id) {
                        if let Some(text) = text {
                            self.put_in_composer(&text);
                            self.status
                                .set("reverted; the message text is back in the composer".into());
                        } else {
                            self.status.set("reverted".into());
                        }
                    }
                    self.refresh_tree();
                }
                Err(error) if error.is(&cookie_agent_protocol::errors::STALE_REVERT) => {
                    self.status.set(
                        "revert refused: the session changed since you opened this menu; \
                         review the new turns and revert again"
                            .into(),
                    );
                }
                Err(error) => self.status.set(format!(
                    "revert failed: {}",
                    crate::errors::describe(&error)
                )),
            }
        });
    }

    /// Adds `text` to the composer, after what it holds.
    fn put_in_composer(self, text: &str) {
        self.composer.update(|composer| {
            if composer.is_empty() {
                *composer = text.to_owned();
            } else {
                composer.push('\n');
                composer.push_str(text);
            }
        });
    }

    /// Forks the session at the menu's point ([`CutPoint::through_seq`]),
    /// then opens the fork. A fork at a user message leaves the message
    /// out and puts its text in the fork's composer, for editing there.
    pub fn fork(self) {
        let Some(menu) = self.user_menu.get_untracked() else {
            return;
        };
        self.panel.set(None);
        self.user_menu.set(None);
        self.fork_point(menu.session_id, menu.point);
    }

    /// Forks `session_id` whole, as far as the page has read it, and opens
    /// the fork: how to go on with a session another process owns.
    pub fn fork_to_continue(self, session_id: SessionId) {
        let through_seq = self.with_store(|store| {
            store
                .sessions
                .get(&session_id)
                .map_or(0, |state| state.last_seq)
        });
        if through_seq == 0 {
            self.status.set("nothing to fork yet".into());
            return;
        }
        self.fork_point(session_id, CutPoint::Text { through_seq });
    }

    /// Forks `session_id` at `point`, then opens the fork, with a user
    /// message's text in its composer.
    fn fork_point(self, session_id: SessionId, point: CutPoint) {
        let Some(client) = self.client() else {
            return;
        };
        self.status.set("forking the session…".into());
        let through_seq = point.through_seq();
        let text = point.text().map(str::to_owned);
        spawn_local(async move {
            match client
                .fork_session(SessionForkParams {
                    session: session_id,
                    through_seq,
                    client_fork_id: ClientForkId::new(client_run_id().as_str())
                        .expect("a client run id is a valid fork id"),
                })
                .await
            {
                Ok(result) => {
                    let forked = result.session;
                    self.owned.update_value(|owned| {
                        owned.insert(forked);
                    });
                    self.read_only.update(|read_only| {
                        read_only.remove(&forked);
                    });
                    self.refresh_lists().await;
                    self.reroot_tree(forked);
                    self.open_session(forked);
                    if let Some(text) = text
                        && self.selected.get_untracked() == Some(forked)
                    {
                        self.put_in_composer(&text);
                        self.status
                            .set("forked the session; the message text is in its composer".into());
                    } else {
                        self.status.set("forked the session; switched to it".into());
                    }
                }
                Err(error) => self
                    .status
                    .set(format!("fork failed: {}", crate::errors::describe(&error))),
            }
        });
    }

    /// Copies the menu's message with `navigator.clipboard`; elsewhere the
    /// sheet's text is selected for the user to copy.
    pub fn copy_message(self) {
        let Some(text) = self
            .user_menu
            .get_untracked()
            .and_then(|menu| menu.point.text().map(str::to_owned))
        else {
            return;
        };
        self.copy_text(text, "message copied");
    }

    /// Copies the viewed session's diagnostic row `id`, an ACP agent's
    /// notice when `notice`: its whole text, the details its row folds
    /// included.
    pub fn copy_event(self, id: u64, notice: bool) {
        let Some(session_id) = self.selected.get_untracked() else {
            return;
        };
        let text = self.store.with_value(|store| {
            store.sessions.get(&session_id).and_then(|state| {
                state.transcript.iter().find_map(|item| match item {
                    TranscriptItem::Event {
                        id: event, text, ..
                    } if !notice && *event == id => Some(text.clone()),
                    TranscriptItem::AcpNotice {
                        id: event,
                        notice: body,
                        ..
                    } if notice && *event == id => Some(match &body.description {
                        Some(description) => format!("{}\n{description}", body.title),
                        None => body.title.clone(),
                    }),
                    _ => None,
                })
            })
        });
        if let Some(text) = text {
            self.copy_text(text, "copied");
        }
    }

    /// Copies a reply's code block, `code` being its text.
    pub fn copy_code(self, code: String) {
        self.copy_text(code, "code copied");
    }

    /// Copies `text`, saying `copied` once it is. Elsewhere than a secure
    /// page the message sheet's text is selected for the user to copy, or
    /// from an icon, with no sheet open, the user is told to select it.
    fn copy_text(self, text: String, copied: &'static str) {
        spawn_local(async move {
            let done = crate::browser::copy_text(&text).await;
            self.status.set(if done {
                copied.into()
            } else if self.panel.get_untracked() == Some(Panel::Message) {
                crate::browser::select_text("message-text");
                "copying needs a secure page; the text is selected, copy it with the keyboard"
                    .into()
            } else {
                "copying needs a secure page (https or localhost); select the text to copy it"
                    .into()
            });
        });
    }

    /// Whether the viewed session compacts outside any run, which the
    /// gestures that cancel a run cancel.
    pub(super) fn compacting(self) -> bool {
        let Some(session_id) = self.selected.get_untracked() else {
            return false;
        };
        self.store.with_value(|store| {
            store
                .sessions
                .get(&session_id)
                .is_some_and(|state| state.active_run.is_none() && state.is_compacting())
        })
    }

    /// Whether the viewed session compacts its context now, tracked.
    pub fn compacting_now(self) -> bool {
        let Some(session_id) = self.selected.get() else {
            return false;
        };
        self.with_store(|store| {
            store
                .sessions
                .get(&session_id)
                .is_some_and(|state| state.active_run.is_none() && state.is_compacting())
        })
    }

    /// Compacts the viewed session's context, with an optional focus
    /// (`session.compact`).
    pub fn compact(self, focus: String) {
        let (Some(client), Some(session_id)) = (self.client(), self.selected.get_untracked())
        else {
            self.status
                .set("select a session before compacting context".into());
            return;
        };
        if !self.writable() {
            self.status.set("cannot compact a read-only session".into());
            return;
        }
        let focus = match (!focus.trim().is_empty())
            .then(|| SafeDisplayText::new(focus.trim()))
            .transpose()
        {
            Ok(focus) => focus,
            Err(_) => {
                self.status
                    .set("compaction focus must be control-free and at most 1024 bytes".into());
                return;
            }
        };
        self.status.set("compacting context…".into());
        spawn_local(async move {
            let status = match client
                .compact_session(SessionCompactParams {
                    session: session_id,
                    focus,
                })
                .await
            {
                Ok(result) if result.compacted => "context compacted".into(),
                Ok(result) => result.cancellation_reason.unwrap_or_else(|| {
                    "context did not require or could not produce a smaller checkpoint".into()
                }),
                Err(error) => format!(
                    "context compaction failed: {}",
                    crate::errors::describe(&error)
                ),
            };
            if self.selected.get_untracked() == Some(session_id) {
                self.status.set(status);
            }
        });
    }

    /// Cancels the viewed session's compaction.
    pub fn cancel_compaction(self) {
        let (Some(client), Some(session_id)) = (self.client(), self.selected.get_untracked())
        else {
            return;
        };
        spawn_local(async move {
            let status = match client
                .cancel_compaction(SessionCompactCancelParams {
                    session: session_id,
                })
                .await
            {
                Ok(result) if result.cancelled => return,
                Ok(_) => "no compaction to cancel".into(),
                Err(error) => crate::errors::describe(&error),
            };
            self.status.set(status);
        });
    }
}

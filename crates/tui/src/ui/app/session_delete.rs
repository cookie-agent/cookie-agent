//! The `/sessions` picker's session deletion, its action row (rename,
//! delete, mark read or unread, pin or unpin), and its choice between this
//! directory's sessions and every directory's.

use cookie_agent_client_state::session_delete::{self, SessionDeleteOutcome};

use super::*;

/// A button on the session picker's action row.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::ui) enum SessionPickerAction {
    /// Opens a title field for the highlighted session (Ctrl+R).
    Rename,
    /// Asks to delete the highlighted session (Ctrl+D).
    Delete,
    /// Marks the highlighted session read, or unread when it is read
    /// (Ctrl+K; `docs/site/specs/unread-sessions.md`).
    ToggleRead,
    /// Pins the highlighted session, or unpins it when pinned (Ctrl+T;
    /// `docs/site/specs/session-pins-and-filters.md`).
    TogglePin,
    /// Switches between this directory's sessions and every directory's
    /// (Ctrl+A).
    ToggleScope,
    /// Cycles the project filter: all, each project, no project (Ctrl+P).
    CycleProject,
    /// Adds the next older month of sessions, while the daemon has any
    /// (Ctrl+O; `docs/site/specs/session-storage-v3.md` section 4.3).
    ShowOlder,
    /// Archives the highlighted root with its tree, or in the Archived
    /// list unarchives it (Ctrl+X; `docs/site/specs/large-sessions.md`
    /// section 3.2).
    ToggleArchive,
    /// Lists the archived roots instead of the others, or the others
    /// again (Ctrl+G).
    ToggleArchived,
}

impl SessionPickerAction {
    fn label(
        self,
        all_directories: bool,
        project: &str,
        (unread, pinned): (bool, bool),
        archived: bool,
    ) -> String {
        match self {
            Self::Rename => " Rename (ctrl+r) ".to_owned(),
            Self::Delete => " Delete (ctrl+d) ".to_owned(),
            Self::ToggleRead if unread => " Mark read (ctrl+k) ".to_owned(),
            Self::ToggleRead => " Mark unread (ctrl+k) ".to_owned(),
            Self::TogglePin if pinned => " Unpin (ctrl+t) ".to_owned(),
            Self::TogglePin => " Pin (ctrl+t) ".to_owned(),
            Self::ToggleScope if all_directories => " This directory (ctrl+a) ".to_owned(),
            Self::ToggleScope => " All directories (ctrl+a) ".to_owned(),
            Self::CycleProject => format!(" {project} (ctrl+p) "),
            Self::ShowOlder => " Older (ctrl+o) ".to_owned(),
            Self::ToggleArchive if archived => " Unarchive (ctrl+x) ".to_owned(),
            Self::ToggleArchive => " Archive (ctrl+x) ".to_owned(),
            Self::ToggleArchived if archived => " Active (ctrl+g) ".to_owned(),
            Self::ToggleArchived => " Archived (ctrl+g) ".to_owned(),
        }
    }
}

/// A session delete waiting for the user to confirm it.
#[derive(Clone, Debug)]
pub(in crate::ui) struct SessionDeletePrompt {
    /// The root session as the picker showed it; its last event seq guards
    /// the delete.
    pub(in crate::ui) session: SessionMeta,
    /// How many subagent sessions go with it, once `session.tree` answered.
    pub(in crate::ui) subagents: Option<usize>,
}

impl App {
    /// The session picker's title for the directories and the project it
    /// lists.
    pub(super) fn session_scope_title(&self) -> String {
        let scope = match (self.archive.listing, self.session_scope_all) {
            (false, true) => "Sessions — all directories",
            (false, false) => "Sessions — this directory",
            (true, true) => "Archived sessions — all directories",
            (true, false) => "Archived sessions — this directory",
        };
        if self.session_project_filter.is_some() {
            format!("{scope} · {}", self.session_project_filter_label())
        } else {
            scope.to_owned()
        }
    }

    /// Ctrl+A in the picker: lists every directory's sessions, or this
    /// directory's again.
    pub(in crate::ui) fn toggle_session_scope(&mut self) {
        self.session_scope_all = !self.session_scope_all;
        self.note_sessions_changed();
        let params = self
            .session_window
            .read_params(self.session_list_filter(), jiff::Timestamp::now());
        self.spawn_session_list(params, false);
        if self.archive.listing {
            self.spawn_archived_list();
        }
        self.session_search_changed();
    }

    /// Ctrl+D, Delete, or the Delete button: asks to delete the highlighted
    /// session. Nothing is sent before the user confirms, and nothing at all
    /// to a daemon older than client protocol 1.5.
    /// The session the picker highlights.
    pub(super) fn highlighted_session(&mut self) -> Option<SessionMeta> {
        let index = self.picker_state.selected().unwrap_or(0);
        let session_id = self.session_search_ids().get(index).copied()?;
        self.sessions
            .iter()
            .find(|session| session.session_id == session_id)
            .cloned()
    }

    /// Ctrl+K or the button: marks the highlighted session read, or unread
    /// when it is read. The daemon announces the change to every client.
    pub(in crate::ui) fn toggle_session_read(&mut self) {
        let Some(session) = self.highlighted_session() else {
            self.status = "There is no session to mark.".into();
            return;
        };
        let (session_id, unread) = (session.session_id, !session.unread);
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let update = match client.set_session_unread(vec![session_id], unread).await {
                Ok(result) => RpcUpdate::Notice(cookie_agent_client_state::unread::marked_message(
                    result.changed.len(),
                    unread,
                )),
                Err(error) => RpcUpdate::failure(&error),
            };
            let _ = updates.send(update);
        });
    }

    /// Ctrl+T or the button: pins the highlighted session, or unpins it
    /// when pinned. The daemon announces the change to every client.
    pub(in crate::ui) fn toggle_session_pin(&mut self) {
        let Some(session) = self.highlighted_session() else {
            self.status = "There is no session to pin.".into();
            return;
        };
        let (session_id, pinned) = (session.session_id, !session.pinned);
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let update = match client.set_session_pinned(vec![session_id], pinned).await {
                Ok(result) => RpcUpdate::Notice(cookie_agent_client_state::pins::pinned_message(
                    result.changed.len(),
                    pinned,
                )),
                Err(error) => RpcUpdate::failure(&error),
            };
            let _ = updates.send(update);
        });
    }

    pub(in crate::ui) fn begin_session_delete(&mut self) {
        let index = self.picker_state.selected().unwrap_or(0);
        let Some(session_id) = self.session_search_ids().get(index).copied() else {
            self.status = "There is no session to delete.".into();
            return;
        };
        let Some(session) = self
            .sessions
            .iter()
            .find(|session| session.session_id == session_id)
            .cloned()
        else {
            return;
        };
        self.session_delete = Some(SessionDeletePrompt {
            session,
            subagents: None,
        });
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            if let Ok(result) = client
                .session_tree(cookie_agent_protocol::SessionTreeParams {
                    session: session_id,
                })
                .await
            {
                let _ = updates.send(RpcUpdate::SessionDeleteSubagents {
                    session_id,
                    subagents: subagent_count(&result.tree),
                });
            }
        });
    }

    /// Records how many subagents the waiting delete takes with it.
    pub(super) fn note_session_delete_subagents(&mut self, session_id: SessionId, count: usize) {
        if let Some(prompt) = self.session_delete.as_mut()
            && prompt.session.session_id == session_id
        {
            prompt.subagents = Some(count);
        }
    }

    /// Answers the waiting delete from its keys or its buttons.
    pub(in crate::ui) fn answer_session_delete(&mut self, button: ConfirmButton) {
        let Some(prompt) = self.session_delete.take() else {
            return;
        };
        let title = session_title(&prompt.session);
        if button == ConfirmButton::Cancel {
            self.status = format!("Kept {title}.");
            return;
        }
        self.status = format!("Deleting {title}…");
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let outcome = session_delete::delete_session(&client, &prompt.session).await;
            let _ = updates.send(RpcUpdate::SessionDeleted { title, outcome });
        });
    }

    /// Shows how a delete ended. The sessions themselves leave every view
    /// through the `session.changed` removals the daemon sends.
    pub(super) fn finish_session_delete(&mut self, title: String, outcome: SessionDeleteOutcome) {
        match outcome {
            SessionDeleteOutcome::Deleted(deleted) => {
                for session_id in deleted {
                    self.forget_removed_session(session_id);
                }
                self.status = format!("Deleted {title}.");
            }
            SessionDeleteOutcome::Failed(error) => {
                self.handle_rpc_update(RpcUpdate::failure(&error));
            }
        }
    }

    /// Forgets a session the daemon removed. When it is the viewed one, or
    /// the root of the viewed tree, the TUI leaves it for a new session's
    /// draft, as it starts without one.
    pub(super) fn forget_removed_session(&mut self, session_id: SessionId) {
        let before = self.sessions.len();
        self.sessions
            .retain(|session| session.session_id != session_id);
        if self.sessions.len() != before {
            self.note_sessions_changed();
        }
        self.subscriptions.release(session_id);
        self.store.forget_session(session_id);
        if self
            .session_delete
            .as_ref()
            .is_some_and(|prompt| prompt.session.session_id == session_id)
        {
            self.session_delete = None;
        }
        if self.tree_root == Some(session_id) {
            self.leave_deleted_session();
        } else if self.selected == Some(session_id) {
            match self.tree_root {
                Some(root) => self.watch_session(root),
                None => self.leave_deleted_session(),
            }
        }
        self.follow_composer_slot();
        self.forget_composer_draft(session_id);
    }

    fn leave_deleted_session(&mut self) {
        self.selected = None;
        self.tree_root = None;
        self.tree = None;
        self.clear_unread_sort_hold();
        self.tree_cursor = None;
        self.tree_refresh_in_flight = None;
        self.tree_refresh_pending = false;
        self.selection_generation = self.selection_generation.wrapping_add(1);
        self.conversation_scroll = ConversationScroll::default();
        self.scrollbar_geometry = None;
        self.scrollbar_drag = None;
        if matches!(self.selection, Some(TextSelection::Conversation { .. })) {
            self.selection = None;
        }
        self.new_session_draft = self.default_draft_selection();
        self.status = "The session was deleted.".into();
    }

    /// The picker's action buttons with their labels for a row `width`
    /// wide, and the key hint that ends them: the full labels when they fit
    /// on one row, else the key labels.
    fn session_picker_action_labels(
        &mut self,
        width: u16,
    ) -> (Vec<(SessionPickerAction, String)>, &'static str) {
        let project = self.session_project_filter_label();
        let marks = self
            .highlighted_session()
            .map_or((false, false), |session| (session.unread, session.pinned));
        // Older sessions lead while there are any: they are what the list
        // is missing. The Archived list lists every archived root at once,
        // and its sessions take only Unarchive and Delete.
        let archived = self.archive.listing;
        let shown = [
            SessionPickerAction::ShowOlder,
            SessionPickerAction::Rename,
            SessionPickerAction::ToggleArchive,
            SessionPickerAction::Delete,
            SessionPickerAction::ToggleRead,
            SessionPickerAction::TogglePin,
            SessionPickerAction::ToggleArchived,
            SessionPickerAction::ToggleScope,
            SessionPickerAction::CycleProject,
        ]
        .into_iter()
        .filter(|action| match action {
            SessionPickerAction::ShowOlder => !archived && self.session_window.has_older(),
            SessionPickerAction::Rename
            | SessionPickerAction::ToggleRead
            | SessionPickerAction::TogglePin => !archived,
            _ => true,
        })
        .collect::<Vec<_>>();
        let full = shown
            .iter()
            .map(|action| {
                (
                    *action,
                    action.label(self.session_scope_all, &project, marks, archived),
                )
            })
            .collect::<Vec<_>>();
        const FULL_HINT: &str = "enter open · esc close";
        if !self.ux.compact && strip_rows(&full, FULL_HINT, width) == 1 {
            return (full, FULL_HINT);
        }
        let compact = shown
            .into_iter()
            .map(|action| {
                (
                    action,
                    action.compact_label(self.session_scope_all, marks, archived),
                )
            })
            .collect();
        (compact, "⏎ open · esc")
    }

    /// How many rows the picker's actions take in a row `width` wide: two
    /// when even the key labels do not fit on one.
    pub(super) fn session_picker_action_rows(&mut self, width: u16) -> u16 {
        if self.session_delete.is_some() {
            return 1;
        }
        let (labels, hint) = self.session_picker_action_labels(width);
        strip_rows(&labels, hint, width).min(2)
    }

    /// The picker's action buttons along its bottom edge, in `area`'s rows,
    /// or the waiting delete's confirmation over the picker.
    pub(super) fn render_session_picker_actions(
        &mut self,
        frame: &mut ratatui::Frame,
        area: Rect,
        screen: Rect,
    ) {
        self.hit_map.session_picker_actions.clear();
        if let Some(prompt) = self.session_delete.clone() {
            self.render_session_delete_confirm(frame, &prompt, screen);
            return;
        }
        let (labels, hint) = self.session_picker_action_labels(area.width);
        let mut lines = vec![Vec::new()];
        let (mut x, mut y) = (area.x, area.y);
        for (action, label) in labels {
            let width = u16::try_from(UnicodeWidthStr::width(label.as_str())).unwrap_or(u16::MAX);
            // A button that would cross the edge starts the next row,
            // while there is one.
            if x > area.x && x.saturating_add(width) > area.right() && y + 1 < area.bottom() {
                (x, y) = (area.x, y + 1);
                lines.push(Vec::new());
            }
            if x.saturating_add(width) <= area.right() {
                self.hit_map
                    .session_picker_actions
                    .push((Rect::new(x, y, width, 1), action));
            }
            let line = lines.last_mut().expect("a row");
            line.push(Span::styled(label, self.theme.link()));
            line.push(Span::raw(" "));
            x = x.saturating_add(width + 1);
        }
        let hint_width = u16::try_from(UnicodeWidthStr::width(hint)).unwrap_or(u16::MAX);
        if x > area.x && x.saturating_add(hint_width) > area.right() && y + 1 < area.bottom() {
            lines.push(Vec::new());
        }
        lines
            .last_mut()
            .expect("a row")
            .push(Span::styled(hint, self.theme.internal()));
        frame.render_widget(
            Paragraph::new(lines.into_iter().map(Line::from).collect::<Vec<_>>()),
            area,
        );
    }

    fn render_session_delete_confirm(
        &mut self,
        frame: &mut ratatui::Frame,
        prompt: &SessionDeletePrompt,
        screen: Rect,
    ) {
        let theme = &self.theme;
        let title = session_title(&prompt.session);
        let subagents = match prompt.subagents {
            Some(0) => "It has no subagents.".to_owned(),
            Some(1) => "Its 1 subagent session goes with it.".to_owned(),
            Some(count) => format!("Its {count} subagent sessions go with it."),
            None => "Every subagent session of it goes with it.".to_owned(),
        };
        let body = |width: u16| {
            let mut lines = vec![
                Line::styled(format!("Delete {title}?"), theme.heading()),
                Line::default(),
            ];
            lines.extend(wrapped_line(
                Line::styled(
                    format!(
                        "{subagents} Its messages, tool output, and attachments are removed \
                         from disk, and this cannot be undone. To keep a copy, fork it first."
                    ),
                    theme.muted_text(),
                ),
                width,
            ));
            lines
        };
        self.hit_map.confirm_buttons =
            render_confirm_panel(frame, screen, "Delete session", body, theme);
    }

    /// Keys while a delete waits for its answer: y or Enter deletes, n or
    /// Esc keeps the session. Returns whether a prompt took the key.
    pub(super) fn handle_session_delete_key(&mut self, key: KeyEvent) -> bool {
        if self.session_delete.is_none() {
            return false;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('n' | 'N') => {
                self.answer_session_delete(ConfirmButton::Cancel);
            }
            KeyCode::Enter | KeyCode::Char('y' | 'Y') => {
                self.answer_session_delete(ConfirmButton::Confirm);
            }
            _ => {}
        }
        true
    }

    /// Acts on a picker action from its button.
    pub(in crate::ui) async fn activate_session_picker_action(
        &mut self,
        action: SessionPickerAction,
    ) {
        match action {
            SessionPickerAction::Rename => self.begin_session_rename(),
            SessionPickerAction::Delete => self.begin_session_delete(),
            SessionPickerAction::ToggleRead => self.toggle_session_read(),
            SessionPickerAction::TogglePin => self.toggle_session_pin(),
            SessionPickerAction::ToggleScope => self.toggle_session_scope(),
            SessionPickerAction::CycleProject => self.cycle_session_project_filter(),
            SessionPickerAction::ShowOlder => self.show_older_sessions(),
            SessionPickerAction::ToggleArchive => self.toggle_session_archived(),
            SessionPickerAction::ToggleArchived => self.toggle_archived_listing(),
        }
    }
}

/// A session's title as the picker names it.
pub(super) fn session_title(session: &SessionMeta) -> String {
    session.title.as_ref().map_or_else(
        || {
            format!(
                "the untitled session {}",
                crate::ui::pickers::short_id(session)
            )
        },
        |title| format!("“{title}”"),
    )
}

/// How many sessions `tree` holds below its root.
fn subagent_count(tree: &cookie_agent_protocol::SessionTree) -> usize {
    tree.children
        .iter()
        .map(|child| 1 + subagent_count(child))
        .sum()
}

/// How many rows `labels` and then `hint` take, each button whole, in a
/// row `width` wide.
fn strip_rows(labels: &[(SessionPickerAction, String)], hint: &str, width: u16) -> u16 {
    let width = usize::from(width);
    let mut rows = 1;
    let mut x = 0;
    let widths = labels
        .iter()
        .map(|(_, label)| UnicodeWidthStr::width(label.as_str()) + 1)
        .chain([UnicodeWidthStr::width(hint)]);
    for item in widths {
        if x > 0 && x + item > width + 1 {
            rows += 1;
            x = 0;
        }
        x += item;
    }
    rows
}

//! Archiving (`docs/site/specs/large-sessions.md` section 3): the session
//! picker's Archived filter (Ctrl+G) and its Archive or Unarchive action
//! (Ctrl+X), and the Archived page an archived session opens on in place of
//! its conversation. The page offers one action, Unarchive; nothing
//! subscribes to an archived session or resumes it, which the daemon
//! refuses (`session_archived`).

use cookie_agent_protocol::{
    SessionArchive, SessionArchiveParams, SessionArchiveResult, SessionGetParams, SessionGetResult,
    SessionOrigin, SessionUnarchiveParams, SessionUnarchiveResult,
};

use super::*;

/// What archiving keeps on [`App`], which boxes it.
#[derive(Default)]
pub(in crate::ui) struct ArchiveState {
    /// Whether the session picker lists the archived roots instead of the
    /// others.
    pub(in crate::ui) listing: bool,
    /// The reads of the archived roots; only the latest one's answer counts.
    pub(in crate::ui) reads: cookie_agent_client_state::refresh::Latest,
    /// The Archived page of the session it was opened for.
    pub(in crate::ui) page: Option<ArchivedPage>,
    /// The Agents panel's parents whose idle and archived subagents the
    /// user opened.
    pub(in crate::ui) open_groups: std::collections::HashSet<SessionId>,
}

/// The Archived page of one session.
pub(in crate::ui) struct ArchivedPage {
    pub(in crate::ui) session_id: SessionId,
    /// `session.get`'s answer, once it came.
    pub(in crate::ui) read: Option<Result<ArchivedRead, String>>,
    /// Whether an unarchive was sent and has not answered yet.
    pub(in crate::ui) unarchiving: bool,
    /// How far the final result is scrolled, in rows.
    pub(in crate::ui) scroll: u16,
}

/// What `session.get` says of an archived session.
pub(in crate::ui) struct ArchivedRead {
    pub(in crate::ui) session: SessionMeta,
    pub(in crate::ui) archive: Option<SessionArchive>,
}

impl App {
    /// The metadata this view has of `session_id`: the session list's, else
    /// the viewed tree's.
    pub(in crate::ui) fn known_meta(&self, session_id: SessionId) -> Option<&SessionMeta> {
        self.sessions
            .iter()
            .find(|session| session.session_id == session_id)
            .or_else(|| {
                self.tree
                    .as_ref()
                    .and_then(|tree| find_session(tree, session_id))
            })
    }

    /// Whether this view knows `session_id` to be archived.
    pub(in crate::ui) fn known_archived(&self, session_id: SessionId) -> bool {
        self.known_meta(session_id)
            .is_some_and(|session| session.archived_at.is_some())
    }

    /// The Archived page on screen: the viewed session's.
    pub(in crate::ui) fn archived_page(&self) -> Option<&ArchivedPage> {
        self.archive.page.as_ref().filter(|page| {
            self.selected == Some(page.session_id) && self.new_session_draft.is_none()
        })
    }

    /// Shows `session_id`'s Archived page in place of its conversation,
    /// from wherever it was opened. Its tree stays in the Agents panel when
    /// it is one of the viewed tree's subagents; nothing subscribes to it.
    pub(in crate::ui) fn show_archived_page(&mut self, session_id: SessionId) {
        self.ownership_classifications.remove(&session_id);
        self.release_subscription(session_id);
        let in_tree = self
            .tree
            .as_ref()
            .is_some_and(|tree| find_session(tree, session_id).is_some());
        if in_tree {
            self.set_selected_session(session_id);
            self.tree_cursor = Some(session_id);
        } else {
            self.reroot_tree(session_id);
        }
        self.follow_composer_slot();
        if self
            .archive
            .page
            .as_ref()
            .is_some_and(|page| page.session_id == session_id)
        {
            return;
        }
        self.archive.page = Some(ArchivedPage {
            session_id,
            read: None,
            unarchiving: false,
            scroll: 0,
        });
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let result = client
                .get_session(SessionGetParams {
                    session: session_id,
                })
                .await
                .map_err(|error| error.to_string());
            let _ = updates.send(RpcUpdate::ArchivedPageRead {
                session_id,
                result: Box::new(result),
            });
        });
    }

    /// The daemon refused to open `session_id` because it is archived (a
    /// session this view had no metadata of): its Archived page shows.
    pub(super) fn note_session_archived_refusal(&mut self, session_id: SessionId) {
        if self.set_cached_archived_at(session_id, Some(jiff::Timestamp::now())) {
            self.note_sessions_changed();
        }
        if self.selected == Some(session_id) {
            self.show_archived_page(session_id);
        } else {
            self.release_subscription(session_id);
        }
    }

    /// Takes in `session.get`'s answer for the page.
    pub(super) fn finish_archived_page_read(
        &mut self,
        session_id: SessionId,
        result: Result<SessionGetResult, String>,
    ) {
        if !self
            .archive
            .page
            .as_ref()
            .is_some_and(|page| page.session_id == session_id)
        {
            return;
        }
        let read = match result {
            Ok(result) => {
                let session = self.merge_session_meta(result.session);
                self.replace_cached_meta(&session);
                if result.archived.is_none() && session.archived_at.is_none() {
                    // Unarchived since it was opened: it opens as any other.
                    self.open_unarchived(session_id);
                    return;
                }
                Ok(ArchivedRead {
                    session,
                    archive: result.archived,
                })
            }
            Err(error) => Err(error),
        };
        if let Some(page) = self.archive.page.as_mut() {
            page.read = Some(read);
        }
    }

    /// Enter, `u`, or the page's button: unarchives the viewed archived
    /// session and then opens it.
    pub(in crate::ui) fn unarchive_viewed(&mut self) {
        let Some(session_id) = self.archived_page().map(|page| page.session_id) else {
            return;
        };
        let Some(page) = self.archive.page.as_mut() else {
            return;
        };
        if page.unarchiving {
            return;
        }
        page.unarchiving = true;
        self.status = "Unarchiving…".into();
        self.spawn_unarchive(session_id, true);
    }

    fn spawn_unarchive(&self, session_id: SessionId, open: bool) {
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let result = client
                .unarchive_session(SessionUnarchiveParams {
                    session: session_id,
                })
                .await;
            let _ = updates.send(RpcUpdate::SessionUnarchived {
                session_id,
                open,
                result: Box::new(result),
            });
        });
    }

    /// Shows how an unarchive ended; with `open`, the page's session opens
    /// as any other once it is back.
    pub(super) fn finish_unarchive(
        &mut self,
        session_id: SessionId,
        open: bool,
        result: Result<SessionUnarchiveResult, ClientError>,
    ) {
        match result {
            Ok(result) => {
                for unarchived in result.unarchived.iter().chain([&session_id]) {
                    self.set_cached_archived_at(*unarchived, None);
                }
                self.note_sessions_changed();
                self.status = match result.unarchived.len() {
                    0 | 1 => "Unarchived the session.".to_owned(),
                    count => format!("Unarchived the session and {} below it.", count - 1),
                };
                if open
                    && self
                        .archive
                        .page
                        .as_ref()
                        .is_some_and(|page| page.session_id == session_id)
                {
                    self.open_unarchived(session_id);
                }
            }
            Err(error) => {
                if let Some(page) = self.archive.page.as_mut() {
                    page.unarchiving = false;
                }
                self.handle_rpc_update(RpcUpdate::failure(&error));
            }
        }
    }

    /// Leaves the Archived page of `session_id`, which is no longer
    /// archived: while it is still the viewed one, it opens as any other.
    fn open_unarchived(&mut self, session_id: SessionId) {
        self.archive.page = None;
        if self.selected != Some(session_id) {
            return;
        }
        let below_root = self.tree_root != Some(session_id)
            && self
                .tree
                .as_ref()
                .is_some_and(|tree| find_session(tree, session_id).is_some());
        if below_root {
            self.watch_session(session_id);
        } else {
            self.open_session(session_id);
        }
    }

    /// Follows a session that was archived or unarchived, by any client,
    /// once the caches hold its new metadata: the viewed session's
    /// conversation gives way to its Archived page, and the page to the
    /// conversation. Returns whether the view changed.
    pub(super) fn follow_archive_change(&mut self, session_id: SessionId, archived: bool) -> bool {
        let on_page = self
            .archive
            .page
            .as_ref()
            .is_some_and(|page| page.session_id == session_id);
        if archived {
            if self.selected == Some(session_id) && !on_page {
                self.show_archived_page(session_id);
                return true;
            }
            // Its events can no longer be followed.
            if !on_page {
                self.release_subscription(session_id);
            }
            false
        } else if on_page
            && !self
                .archive
                .page
                .as_ref()
                .is_some_and(|page| page.unarchiving)
        {
            self.open_unarchived(session_id);
            true
        } else {
            false
        }
    }

    /// Marks sessions archived in the caches, as their upserts will, and
    /// follows the viewed one to its page.
    fn note_archived(&mut self, archived: &[SessionId]) {
        let now = jiff::Timestamp::now();
        for session_id in archived {
            self.set_cached_archived_at(*session_id, Some(now));
        }
        self.note_sessions_changed();
        for session_id in archived {
            self.follow_archive_change(*session_id, true);
        }
    }

    /// Sets `session_id`'s archived mark in its cached copies, the session
    /// list's and the viewed tree's, keeping an earlier mark it
    /// already has.
    /// Returns whether a copy was found.
    fn set_cached_archived_at(
        &mut self,
        session_id: SessionId,
        archived_at: Option<jiff::Timestamp>,
    ) -> bool {
        let mut found = false;
        let copies = self
            .sessions
            .iter_mut()
            .filter(|session| session.session_id == session_id)
            .chain(
                self.tree
                    .as_mut()
                    .and_then(|tree| find_node_mut(tree, session_id))
                    .map(|node| &mut node.session),
            );
        for session in copies {
            found = true;
            if archived_at.is_none() || session.archived_at.is_none() {
                session.archived_at = archived_at;
            }
        }
        found
    }

    /// Puts `session` in place of its cached copies.
    fn replace_cached_meta(&mut self, session: &SessionMeta) {
        if let Some(existing) = self
            .sessions
            .iter_mut()
            .find(|existing| existing.session_id == session.session_id)
        {
            *existing = session.clone();
            self.note_sessions_changed();
        }
        if let Some(node) = self
            .tree
            .as_mut()
            .and_then(|tree| find_node_mut(tree, session.session_id))
        {
            node.session = session.clone();
        }
    }

    /// Ctrl+G or the picker's button: lists the archived roots, or the
    /// others again.
    pub(in crate::ui) fn toggle_archived_listing(&mut self) {
        self.archive.listing = !self.archive.listing;
        self.note_sessions_changed();
        self.picker_state.select(Some(0));
        if self.archive.listing {
            self.spawn_archived_list();
        }
        self.session_search_changed();
    }

    /// What `session.list` asks for the archived roots of the picker's
    /// scope: all of them, however old. Roots archive themselves after a
    /// week idle, so a window would show almost none.
    pub(super) fn archived_list_params(&self) -> SessionListParams {
        SessionListParams {
            archived: true,
            ..self.session_list_filter()
        }
    }

    /// Reads the archived roots in the background.
    pub(in crate::ui) fn spawn_archived_list(&mut self) {
        let read = self.archive.reads.begin();
        let params = self.archived_list_params();
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let result = client
                .list_sessions(params)
                .await
                .map_err(|error| error.to_string());
            let _ = updates.send(RpcUpdate::ArchivedListed { read, result });
        });
    }

    /// Takes in the archived roots in place of the ones listed before.
    pub(super) fn finish_archived_list(
        &mut self,
        read: cookie_agent_client_state::refresh::Ticket,
        result: Result<cookie_agent_protocol::SessionListResult, String>,
    ) {
        if !self.archive.reads.is_current(read) {
            return;
        }
        let listed = match result {
            Ok(result) => result.sessions,
            Err(error) => return self.show_error(error),
        };
        self.sessions.retain(|session| !is_archived_root(session));
        let listed = listed
            .into_iter()
            .map(|session| self.merge_session_meta(session))
            .filter(|session| session.archived_at.is_some())
            .collect::<Vec<_>>();
        self.sessions.extend(listed);
        self.note_sessions_changed();
        self.session_search_changed();
    }

    /// Ctrl+X or the picker's button: archives the highlighted root, or
    /// unarchives it in the Archived list.
    pub(in crate::ui) fn toggle_session_archived(&mut self) {
        let Some(session) = self.highlighted_session() else {
            self.status = if self.archive.listing {
                "There is no session to unarchive.".into()
            } else {
                "There is no session to archive.".into()
            };
            return;
        };
        let session_id = session.session_id;
        if session.archived_at.is_some() {
            self.status = "Unarchiving…".into();
            self.spawn_unarchive(session_id, false);
            return;
        }
        let title = super::session_delete::session_title(&session);
        self.status = format!("Archiving {title}…");
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let result = client
                .archive_session(SessionArchiveParams {
                    session: session_id,
                })
                .await;
            let _ = updates.send(RpcUpdate::SessionArchived {
                title,
                result: Box::new(result),
            });
        });
    }

    /// Shows how an archive ended. The daemon's refusal says what is still
    /// active in the tree.
    pub(super) fn finish_session_archive(
        &mut self,
        title: String,
        result: Result<SessionArchiveResult, ClientError>,
    ) {
        match result {
            Ok(result) if result.archived.is_empty() => {
                self.status = format!("{title} was already archived.");
            }
            Ok(result) => {
                self.note_archived(&result.archived);
                self.status = format!("Archived {title}.");
            }
            Err(error) => self.handle_rpc_update(RpcUpdate::failure(&error)),
        }
    }

    /// Keys on the Archived page: Enter or `u` unarchives; the arrows and
    /// Page Up/Down scroll the result. The page has no composer, so other
    /// keys type nothing. Returns whether the page took the key.
    pub(super) fn handle_archived_page_key(&mut self, key: KeyEvent) -> bool {
        if self.archived_page().is_none() {
            return false;
        }
        let page = self
            .hit_map
            .ux
            .archived_result
            .map_or(1, |rect| rect.height.max(1));
        match key.code {
            KeyCode::Enter => self.unarchive_viewed(),
            KeyCode::Char('u' | 'U') if is_printable_key(key) => self.unarchive_viewed(),
            KeyCode::Up => self.scroll_archived_page(-1),
            KeyCode::Down => self.scroll_archived_page(1),
            KeyCode::PageUp => self.scroll_archived_page(-i32::from(page)),
            KeyCode::PageDown => self.scroll_archived_page(i32::from(page)),
            _ => {
                self.status = "This session is archived; Enter unarchives it.".into();
            }
        }
        true
    }

    /// Scrolls the page's result by `rows`, down when positive.
    pub(super) fn scroll_archived_page(&mut self, rows: i32) {
        if let Some(page) = self.archive.page.as_mut() {
            page.scroll = u16::try_from((i32::from(page.scroll) + rows).max(0)).unwrap_or(0);
        }
    }

    /// Draws the Archived page into `area`, the conversation's and the
    /// composer's place: title, agent, when it was archived, its one
    /// button, and its final result.
    pub(super) fn render_archived_page(&mut self, frame: &mut ratatui::Frame, area: Rect) {
        let Some(page) = self.archived_page() else {
            return;
        };
        let session_id = page.session_id;
        let unarchiving = page.unarchiving;
        let theme = &self.theme;
        frame.render_widget(Block::default().style(theme.surface()), area);
        let width = area.width.saturating_sub(4).min(100);
        // A blank row above, and the status line on the last row: the
        // composer that shows it elsewhere is not drawn here.
        let inner = Rect::new(
            area.x + (area.width - width) / 2,
            area.y.saturating_add(1),
            width,
            area.height.saturating_sub(3),
        );
        if !self.status.is_empty() && area.height >= 3 {
            let style = if self.status_is_error() {
                theme.error()
            } else {
                theme.muted()
            };
            frame.render_widget(
                Paragraph::new(truncate_with_ellipsis(&self.status, usize::from(width)))
                    .style(style),
                Rect::new(inner.x, area.bottom() - 1, width, 1),
            );
        }
        let (session, archive) = match &page.read {
            Some(Ok(read)) => (Some(&read.session), read.archive.as_ref()),
            _ => (self.known_meta(session_id), None),
        };
        let title = session
            .and_then(|session| session.title.as_ref())
            .map_or_else(|| "untitled".to_owned(), ToString::to_string);
        let mut details = vec!["Archived".to_owned()];
        if let Some(session) = session {
            details.push(session.creation_selection.agent.to_string());
            if let Some(at) = session.archived_at {
                details.push(format!(
                    "archived {}",
                    cookie_agent_client_state::format::relative_time(jiff::Timestamp::now(), at)
                ));
            }
        }
        if archive.is_some_and(|archive| archive.archived_with != session_id) {
            details.push("with the session above it".to_owned());
        }
        let mut header = Vec::new();
        header.extend(wrapped_line(
            Line::styled(title, theme.heading().add_modifier(Modifier::BOLD)),
            inner.width,
        ));
        header.extend(wrapped_line(
            Line::styled(details.join(" · "), theme.muted()),
            inner.width,
        ));
        header.push(Line::default());
        let button_row = u16::try_from(header.len()).unwrap_or(u16::MAX);
        let button = if unarchiving {
            " Unarchiving… ".to_owned()
        } else {
            " Unarchive (enter) ".to_owned()
        };
        let button_width = u16::try_from(UnicodeWidthStr::width(button.as_str()))
            .unwrap_or(u16::MAX)
            .min(inner.width);
        header.push(Line::from(Span::styled(button, theme.link())));
        header.extend(wrapped_line(
            Line::styled(
                "Its conversation is packed away; unarchiving brings it back as it was.",
                theme.muted_text(),
            ),
            inner.width,
        ));
        header.push(Line::default());
        header.push(Line::styled("Final result", theme.heading()));
        let header_height = u16::try_from(header.len())
            .unwrap_or(u16::MAX)
            .min(inner.height);
        frame.render_widget(
            Paragraph::new(header),
            Rect::new(inner.x, inner.y, inner.width, header_height),
        );
        let unarchive_hit = (button_row < header_height && !unarchiving)
            .then(|| Rect::new(inner.x, inner.y + button_row, button_width, 1));
        let result_area = Rect::new(
            inner.x,
            inner.y + header_height,
            inner.width,
            inner.height - header_height,
        );
        let body = match &page.read {
            None => vec![Line::styled("Reading…", theme.muted())],
            Some(Err(error)) => {
                wrapped_line(Line::styled(error.clone(), theme.warning()), inner.width)
            }
            Some(Ok(ArchivedRead { archive, .. })) => {
                match archive
                    .as_ref()
                    .and_then(|archive| archive.result.as_deref())
                {
                    Some(result) if !result.trim().is_empty() => {
                        let document =
                            crate::markdown::MarkdownDocument::new(result.to_owned()).finished();
                        crate::markdown::render_markdown_width(
                            &document,
                            theme,
                            self.highlighter.as_ref(),
                            inner.width,
                        )
                        .into_iter()
                        .flat_map(|line| wrapped_line(line, inner.width))
                        .collect()
                    }
                    _ => vec![Line::styled(
                        "It ended without a final result.",
                        theme.muted(),
                    )],
                }
            }
        };
        let rows = u16::try_from(body.len()).unwrap_or(u16::MAX);
        let scroll = page.scroll.min(rows.saturating_sub(result_area.height));
        frame.render_widget(Paragraph::new(body).scroll((scroll, 0)), result_area);
        if let Some(page) = self.archive.page.as_mut() {
            page.scroll = scroll;
        }
        self.hit_map.ux.archived_result = Some(result_area);
        self.hit_map.ux.archived_unarchive = unarchive_hit;
    }
}

impl App {
    /// A click on a parent's fold line: shows its idle and archived
    /// subagents, or folds them again.
    pub(in crate::ui) fn toggle_tree_groups(&mut self, parent: SessionId) {
        if !self.archive.open_groups.insert(parent) {
            self.archive.open_groups.remove(&parent);
        }
        self.clamp_tree_view();
    }
}

/// Whether `session` is an archived root, which only the Archived list
/// holds.
pub(super) fn is_archived_root(session: &SessionMeta) -> bool {
    session.archived_at.is_some() && matches!(session.origin, SessionOrigin::Root)
}

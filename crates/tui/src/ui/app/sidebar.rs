//! The session sidebar: on a screen at least [`SIDEBAR_MIN_WIDTH`] columns
//! wide, a column at the left lists the root sessions (pinned, waiting for
//! the user, then recent) with their marks: `✋` waits for you, `⏳` runs,
//! `●` is unread. A click or Alt+↑/↓ switches; Ctrl+B hides it and shows
//! it again.

use cookie_agent_protocol::SessionOrigin;

use super::*;
use crate::ui::pickers::{SessionSearchRow, group_heading, session_search_rows};

/// The narrowest screen that shows the sidebar.
pub(in crate::ui) const SIDEBAR_MIN_WIDTH: u16 = 140;
/// The sidebar's width, its border included.
const SIDEBAR_WIDTH: u16 = 30;
/// The sidebar's key hint, on its last row.
const SIDEBAR_HINT: &str = "alt+↑↓ switch · ctrl+b hide";

impl App {
    /// The sidebar's column on a screen of `screen`, while it shows.
    pub(super) fn sidebar_area(&self, screen: Rect) -> Option<Rect> {
        (screen.width >= SIDEBAR_MIN_WIDTH && !self.ux.sidebar_hidden && screen.height > 4).then(
            || {
                Rect::new(
                    screen.x,
                    screen.y,
                    SIDEBAR_WIDTH,
                    screen.height.saturating_sub(1),
                )
            },
        )
    }

    /// Ctrl+B: hides the sidebar, or shows it again.
    pub(super) fn toggle_sidebar(&mut self) {
        self.ux.sidebar_hidden = !self.ux.sidebar_hidden;
        self.status = if self.ux.sidebar_hidden {
            "Sidebar hidden; ctrl+b shows it.".into()
        } else if self.ux.sidebar_order.is_empty() && !self.ux.sidebar_shown {
            format!("The sidebar shows at {SIDEBAR_MIN_WIDTH} columns or more.")
        } else {
            String::new()
        };
    }

    /// Alt+↑/↓: opens the session above or below the viewed one in the
    /// sidebar.
    pub(super) fn switch_sidebar_session(&mut self, down: bool) {
        let order = &self.ux.sidebar_order;
        if order.is_empty() {
            return;
        }
        let viewed = self
            .selected
            .map(|session_id| self.permission_mode_root(session_id));
        let next = match viewed.and_then(|root| order.iter().position(|id| *id == root)) {
            Some(index) if down => (index + 1) % order.len(),
            Some(index) => index.checked_sub(1).unwrap_or(order.len() - 1),
            None => 0,
        };
        let session_id = order[next];
        self.open_session(session_id);
    }

    /// Draws the sidebar into `area`.
    pub(super) fn render_sidebar(&mut self, frame: &mut ratatui::Frame, area: Option<Rect>) {
        self.hit_map.ux.sidebar_rows.clear();
        self.ux.sidebar_shown = area.is_some();
        let Some(area) = area else {
            self.ux.sidebar_order.clear();
            return;
        };
        let theme = &self.theme;
        frame.render_widget(Block::default().style(theme.panel()), area);
        // The border at its right edge.
        let border = Rect::new(area.right().saturating_sub(1), area.y, 1, area.height);
        frame.render_widget(
            Paragraph::new((0..area.height).map(|_| Line::raw("│")).collect::<Vec<_>>())
                .style(theme.panel_border()),
            border,
        );
        let inner = Rect::new(
            area.x.saturating_add(1),
            area.y,
            area.width.saturating_sub(3),
            area.height,
        );
        let width = usize::from(inner.width);
        let now = jiff::Timestamp::now();
        let time_zone = jiff::tz::TimeZone::system();
        let roots = self.sessions.iter().filter(|session| {
            matches!(session.origin, SessionOrigin::Root) && session.archived_at.is_none()
        });
        let rows = session_search_rows(
            roots,
            self.held_unread(),
            "",
            now,
            &time_zone,
            None,
            &self.projects,
        );
        let viewed = self
            .selected
            .map(|session_id| self.permission_mode_root(session_id));
        let mut lines = vec![(
            None,
            Line::styled("Sessions", theme.heading().add_modifier(Modifier::BOLD)),
        )];
        let mut group = None;
        let mut order = Vec::new();
        for row in &rows {
            match row {
                SessionSearchRow::Header { group: next, .. } => {
                    if group.replace(*next) != Some(*next) {
                        lines.push((None, Line::default()));
                        let heading = match next {
                            cookie_agent_client_state::rows::SessionSortGroup::History => "Recent",
                            other => group_heading(*other),
                        };
                        lines.push((None, Line::styled(heading, theme.muted())));
                    }
                }
                SessionSearchRow::Session { session_id, .. } => {
                    let Some(session) = self
                        .sessions
                        .iter()
                        .find(|session| session.session_id == *session_id)
                    else {
                        continue;
                    };
                    order.push(*session_id);
                    lines.push((
                        Some(*session_id),
                        self.sidebar_row(session, Some(*session_id) == viewed, width, now),
                    ));
                }
            }
        }
        self.ux.sidebar_order = order;
        // The last row keeps the key hint.
        let room = usize::from(inner.height.saturating_sub(1));
        for (index, (session_id, line)) in lines.into_iter().take(room).enumerate() {
            let row = Rect::new(
                inner.x,
                inner.y + u16::try_from(index).unwrap_or(u16::MAX),
                inner.width,
                1,
            );
            frame.render_widget(Paragraph::new(line), row);
            if let Some(session_id) = session_id {
                self.hit_map.ux.sidebar_rows.push((row, session_id));
            }
        }
        frame.render_widget(
            Paragraph::new(truncate_with_ellipsis(SIDEBAR_HINT, width))
                .style(self.theme.internal()),
            Rect::new(inner.x, inner.bottom().saturating_sub(1), inner.width, 1),
        );
    }

    /// One session's row: its mark, title, and when it was last active.
    fn sidebar_row(
        &self,
        session: &SessionMeta,
        viewed: bool,
        width: usize,
        now: jiff::Timestamp,
    ) -> Line<'static> {
        use cookie_agent_client_state::activity::{SessionActivity, session_activity};
        let theme = &self.theme;
        let (mark, mark_style) = match session_activity(session) {
            SessionActivity::NeedsYou(_) => ("✋", theme.warning()),
            SessionActivity::Running => ("⏳", theme.muted()),
            _ if session.unread => ("● ", theme.accent()),
            _ => ("  ", theme.muted()),
        };
        let when =
            cookie_agent_client_state::format::short_relative_time(now, session.last_activity);
        let title_width = width.saturating_sub(2 + 1 + UnicodeWidthStr::width(when.as_str()));
        let title = session
            .title
            .as_ref()
            .map_or_else(|| "untitled".to_owned(), ToString::to_string);
        let title = truncate_with_ellipsis(&title, title_width);
        let pad = title_width.saturating_sub(UnicodeWidthStr::width(title.as_str()));
        let title_style = if viewed {
            theme.selected().add_modifier(Modifier::BOLD)
        } else {
            theme.body()
        };
        let line = Line::from(vec![
            Span::styled(mark, mark_style),
            Span::styled(format!("{title}{} ", " ".repeat(pad)), title_style),
            Span::styled(when, theme.muted()),
        ]);
        if viewed {
            line.style(theme.selected())
        } else {
            line
        }
    }
}

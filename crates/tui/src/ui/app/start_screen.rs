//! The start screen: with no session open, under the pane's empty-state
//! hint, the sessions that wait for the user, then the ones used last.
//! Each row opens its session on a click, or, while the composer is empty,
//! Up/Down and Enter.

use cookie_agent_client_state::activity::{SessionActivity, needs_you_label, session_activity};
use cookie_agent_protocol::{SessionMeta, SessionOrigin};

use super::*;
use crate::ui::transcript::{EmptyConversation, empty_conversation_lines};

/// How many sessions the start screen lists at most.
const START_ROWS: usize = 8;

impl App {
    /// The start screen's sessions, in their rows' order: those waiting for
    /// the user, newest first, then the rest by their last activity. Each
    /// with whether it waits for the user.
    fn start_sessions(&self) -> Vec<(&SessionMeta, bool)> {
        let mut roots = self
            .sessions
            .iter()
            .filter(|session| matches!(session.origin, SessionOrigin::Root))
            .collect::<Vec<_>>();
        roots.sort_by_key(|session| std::cmp::Reverse(session.last_activity));
        let waiting = roots
            .iter()
            .filter(|session| !session.needs_you.is_empty())
            .map(|session| (*session, true));
        let recent = roots
            .iter()
            .filter(|session| session.needs_you.is_empty())
            .map(|session| (*session, false));
        waiting.chain(recent).take(START_ROWS).collect()
    }

    /// Whether the start screen shows: nothing open, nothing over it.
    fn start_screen_shown(&self) -> bool {
        self.modal == Modal::None
            && self.palette.is_none()
            && self.empty_conversation() == EmptyConversation::NoSession
    }

    /// Up/Down/Enter on the start screen while the composer is empty;
    /// whether the key was its.
    pub(super) fn handle_start_screen_key(&mut self, key: KeyEvent) -> bool {
        if !key.modifiers.is_empty()
            || !self.input.as_str().is_empty()
            || !self.attachments.is_empty()
            || !self.start_screen_shown()
        {
            return false;
        }
        let count = self.start_sessions().len();
        if count == 0 {
            return false;
        }
        let selected = &mut self.ux.start_selected;
        match key.code {
            KeyCode::Up => *selected = selected.checked_sub(1).unwrap_or(count - 1),
            KeyCode::Down => *selected = (*selected + 1) % count,
            KeyCode::Enter => {
                let index = (*selected).min(count - 1);
                let session_id = self.start_sessions()[index].0.session_id;
                self.open_session(session_id);
            }
            _ => return false,
        }
        true
    }

    /// Draws the start screen's rows into the conversation viewport, under
    /// the empty-state lines.
    pub(super) fn render_start_screen(&mut self, frame: &mut ratatui::Frame) {
        self.hit_map.ux.start_rows.clear();
        if !self.start_screen_shown() {
            return;
        }
        let Some(viewport) = self.hit_map.conversation else {
            return;
        };
        let sessions = self.start_sessions();
        if sessions.is_empty() {
            return;
        }
        let selected = self.ux.start_selected.min(sessions.len() - 1);
        let width = usize::from(viewport.width);
        let above =
            empty_conversation_lines(EmptyConversation::NoSession, viewport.width, &self.theme)
                .len();
        let mut y = viewport.y + u16::try_from(above + 1).unwrap_or(u16::MAX);
        let now = jiff::Timestamp::now();
        let mut rows = Vec::new();
        let mut heading = None;
        for (index, (session, waits)) in sessions.iter().enumerate() {
            let section = if *waits { "Needs you" } else { "Recent" };
            if heading != Some(section) {
                heading = Some(section);
                rows.push((
                    None,
                    Line::styled(section, self.theme.muted().add_modifier(Modifier::BOLD)),
                ));
            }
            rows.push((
                Some((index, session.session_id)),
                self.start_row(session, index == selected, width, now),
            ));
        }
        rows.push((None, Line::default()));
        rows.push((
            None,
            Line::styled(
                truncate_with_ellipsis(
                    "↑↓ choose · enter opens · click a row · /sessions for every session",
                    width,
                ),
                self.theme.internal(),
            ),
        ));
        for (target, line) in rows {
            if y >= viewport.bottom() {
                break;
            }
            let row = Rect::new(viewport.x, y, viewport.width, 1);
            let style = match target {
                Some((index, _)) if index == selected => self.theme.selected(),
                _ => Style::default(),
            };
            frame.render_widget(Paragraph::new(line).style(style), row);
            if let Some((_, session_id)) = target {
                self.hit_map.ux.start_rows.push((row, session_id));
            }
            y += 1;
        }
    }

    /// One start-screen row, `width` cells: its mark, its title, what it
    /// does, and on the right its agent, its directory, and when it was
    /// last active.
    fn start_row(
        &self,
        session: &SessionMeta,
        selected: bool,
        width: usize,
        now: jiff::Timestamp,
    ) -> Line<'static> {
        let activity = session_activity(session);
        let (mark, state, state_style) = match &activity {
            SessionActivity::NeedsYou(kinds) => {
                ("✋", needs_you_label(kinds), self.theme.warning())
            }
            SessionActivity::Running => ("⏳", "running".to_owned(), self.theme.muted()),
            _ if cookie_agent_client_state::rows::is_unread_finished(session) => {
                ("●", "unread".to_owned(), self.theme.link())
            }
            _ => (" ", String::new(), self.theme.muted()),
        };
        let directory = session
            .cwd_identity
            .as_str()
            .rsplit(['/', '\\'])
            .find(|part| !part.is_empty())
            .map(str::to_owned)
            .unwrap_or_default();
        let right = format!(
            "{} · {directory}  {:>9}",
            session.creation_selection.agent,
            cookie_agent_client_state::format::short_relative_time(now, session.last_activity)
        );
        let title = cookie_agent_client_state::session_rename::current_title(session);
        let title = if title.is_empty() {
            crate::ui::pickers::short_id(session)
        } else {
            title
        };
        let right_width = UnicodeWidthStr::width(right.as_str());
        let state_width = if state.is_empty() {
            0
        } else {
            UnicodeWidthStr::width(state.as_str()) + 2
        };
        // The mark, a space, the title; then what it does and the right
        // part where they fit.
        let room = width.saturating_sub(3);
        let (state, state_width) = if room > state_width + right_width + 12 {
            (state, state_width)
        } else {
            (String::new(), 0)
        };
        let right = if room > state_width + right_width + 12 {
            right
        } else {
            String::new()
        };
        let title_room = room.saturating_sub(state_width).saturating_sub(
            UnicodeWidthStr::width(right.as_str()) + usize::from(!right.is_empty()),
        );
        let title = truncate_with_ellipsis(&title, title_room);
        let used = 3 + UnicodeWidthStr::width(title.as_str()) + state_width;
        let gap = width.saturating_sub(used + UnicodeWidthStr::width(right.as_str()));
        let title_style = if selected {
            Style::default().add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        // Marks take two cells, wide or not, so the titles line up.
        let pad = " ".repeat(2usize.saturating_sub(UnicodeWidthStr::width(mark)));
        let mut spans = vec![
            Span::styled(format!("{mark}{pad} "), state_style),
            Span::styled(title, title_style),
        ];
        if !state.is_empty() {
            spans.push(Span::styled(format!("  {state}"), state_style));
        }
        spans.push(Span::raw(" ".repeat(gap)));
        spans.push(Span::styled(right, self.theme.muted()));
        Line::from(spans)
    }
}
